//! Text-to-speech playback of assistant replies.
//!
//! When an assistant turn finishes, POST `{text}` to the voice transport
//! resolved by [`crate::voice::transport`] — the same-origin proxy adapter
//! (`/api/tts`) on web, or the daemon's `/v1/voice/tts` directly on Tauri and
//! the extension — receive mp3 bytes, wrap them in a Blob, `URL.createObjectURL`
//! it, and play through a **persistent** `<audio>` element mounted in the DOM.
//! A reactive `muted` signal gates the whole thing. The response is validated
//! (2xx + audio content type) before any bytes reach the element, so a
//! missing-credential JSON error or an HTML fallback is never decoded as audio.
//!
//! If the cloud request fails (no key, network, non-audio reply), the same text
//! is spoken by the device's own `speechSynthesis` engine instead, behind the
//! "on-device voice fallback" setting (default on). Where the API is missing,
//! the failure stays silent and is only logged, as before.
//!
//! Mobile autoplay: iOS Safari blocks `audio.play()` from async callbacks.
//! We get around this by calling `prime()` from a user-gesture handler
//! (VoiceOrb pointer-down) — the browser remembers the element is trusted
//! and subsequent plays work even though they're async.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Serialize;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Blob, BlobPropertyBag, HtmlAudioElement, Url};

#[derive(Serialize)]
struct TtsRequest<'a> {
    text: &'a str,
}

// A single persistent audio element shared across all TTS calls. Created and
// primed from a user-gesture handler so mobile browsers trust its .play()
// calls even from async contexts.
thread_local! {
    static TTS_AUDIO: std::cell::OnceCell<HtmlAudioElement> = const { std::cell::OnceCell::new() };
    // The previous blob URL, revoked when the next one is set.
    static PREV_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Which spoken reply is the wanted one. Audio takes a while to arrive, and by
/// then the person may have said stop or a newer reply may have taken over.
#[derive(Default)]
struct Wanted(std::cell::Cell<u64>);

impl Wanted {
    /// Start a new reply; every earlier one is no longer wanted.
    fn begin(&self) -> u64 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }

    fn is(&self, reply: u64) -> bool {
        self.0.get() == reply
    }
}

thread_local! {
    static WANTED: Wanted = Wanted::default();
}

/// localStorage key for the "on-device voice fallback" setting.
const DEVICE_FALLBACK_KEY: &str = "ocean-tts-device-fallback";

/// Decode the stored on-device fallback setting. Defaults ON: only an explicit
/// "off" disables it.
fn device_fallback_enabled_from(stored: Option<&str>) -> bool {
    stored != Some("off")
}

/// Is the on-device voice fallback enabled on this device?
pub fn device_fallback_enabled() -> bool {
    let stored = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(DEVICE_FALLBACK_KEY).ok().flatten());
    device_fallback_enabled_from(stored.as_deref())
}

/// Persist the on-device voice fallback setting.
pub fn set_device_fallback_enabled(enabled: bool) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(DEVICE_FALLBACK_KEY, if enabled { "on" } else { "off" });
    }
}

/// What to do after cloud TTS failed for a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudTtsFailure {
    /// Speak the same text with the device's own speech engine.
    SpeakOnDevice,
    /// Stay silent (the failure is only logged), as before.
    StaySilent,
}

/// Decide the fallback after a cloud TTS failure. Without the setting, or on a
/// WebView with no `speechSynthesis`, behaviour is unchanged: silence + a log.
fn on_cloud_tts_failure(fallback_enabled: bool, device_speech_available: bool) -> CloudTtsFailure {
    if fallback_enabled && device_speech_available {
        CloudTtsFailure::SpeakOnDevice
    } else {
        CloudTtsFailure::StaySilent
    }
}

/// How handing the cloud audio to the `<audio>` element went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayOutcome {
    /// Playback was started (the `play()` promise may still reject later).
    Started,
    /// The mp3 bytes could not be wrapped in a Blob.
    BlobFailed,
    /// The Blob could not be given an object URL.
    UrlFailed,
    /// The persistent element was never primed by a user gesture.
    NotPrimed,
}

/// Did playback fail before it started, so the reply would be lost?
fn playback_needs_fallback(outcome: PlayOutcome) -> bool {
    outcome != PlayOutcome::Started
}

/// The `play()` promise rejected with this DOMException name: should the reply
/// be read on-device instead? Not for an `AbortError`: that is what a barge-in
/// `stop()` (pause) causes, and the user asked for silence.
fn play_rejection_needs_fallback(error_name: &str) -> bool {
    error_name != "AbortError"
}

/// The device's own speech engine (Web Speech `speechSynthesis`), if this
/// browser or WebView exposes one. Checked by property, not by `instanceof`,
/// so a WebView that lacks the API entirely yields `None` instead of throwing.
fn device_speech() -> Option<web_sys::SpeechSynthesis> {
    let window = web_sys::window()?;
    let synth =
        js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("speechSynthesis")).ok()?;
    if synth.is_undefined() || synth.is_null() {
        return None;
    }
    Some(synth.unchecked_into())
}

/// Cloud TTS failed for `text`: speak it on-device when the setting and the
/// platform allow, otherwise keep today's silence. Re-checks `muted`, since the
/// user may have muted while the cloud request was in flight.
fn fall_back(text: &str, muted: RwSignal<bool>) {
    if muted.get_untracked() {
        return;
    }
    let synth = device_speech();
    match on_cloud_tts_failure(device_fallback_enabled(), synth.is_some()) {
        CloudTtsFailure::SpeakOnDevice => {
            let Some(synth) = synth else { return };
            match web_sys::SpeechSynthesisUtterance::new_with_text(text) {
                Ok(utterance) => {
                    // Drop anything still queued so replies never pile up.
                    synth.cancel();
                    synth.speak(&utterance);
                }
                Err(_) => log::warn!("tts: on-device speech unavailable"),
            }
        }
        CloudTtsFailure::StaySilent => {}
    }
}

/// Say a short failure line in the device's own voice. It never calls the cloud
/// voice, which may be the very thing that just failed, and it obeys `muted` and
/// the on-device voice setting.
pub fn say_on_device(line: &str, muted: RwSignal<bool>) {
    fall_back(line, muted);
}

/// Must be called from a user-gesture handler (e.g., VoiceOrb pointer-down).
/// Creates the persistent audio element, mounts it in the document body, and
/// plays/pauses it so the browser marks it as user-trusted. Without this,
/// iOS Safari will silently reject every async `.play()` call.
pub fn prime() {
    TTS_AUDIO.with(|cell| {
        let audio = cell.get_or_init(|| {
            let el = HtmlAudioElement::new().expect("failed to create audio element");
            el.set_preload("none");
            // Mount in the DOM so the browser treats it as a real element,
            // not a detached node (important for iOS autoplay rules).
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                if let Some(body) = doc.body() {
                    let _ = body.append_child(&el);
                }
            }
            el
        });
        // Calling .play() from a gesture handler primes the element for iOS.
        // We pause as soon as playback starts so there's no audible artifact.
        let _ = audio.play();
        let audio2 = audio.clone();
        let on_playing = Closure::once_into_js(move || {
            let _ = audio2.pause();
        });
        audio.set_onplaying(Some(on_playing.unchecked_ref()));
    });
}

/// Speak `text` unless muted. No-ops on empty text.
pub fn speak(text: String, muted: RwSignal<bool>) {
    if muted.get_untracked() || text.trim().is_empty() {
        return;
    }
    let reply = WANTED.with(Wanted::begin);
    let fall_back = move |text: &str, muted| {
        if WANTED.with(|wanted| wanted.is(reply)) {
            fall_back(text, muted);
        }
    };
    spawn_local(async move {
        use crate::voice::transport;
        let url =
            transport::voice_transport_url(&transport::daemon_base(), transport::VoiceRoute::Tts);
        let body = TtsRequest { text: &text };
        let req = Request::post(&url)
            .header("content-type", "application/json")
            .json(&body);
        let resp = match req {
            Ok(r) => r.send().await,
            Err(err) => {
                log::warn!("tts encode error: {err}");
                fall_back(&text, muted);
                return;
            }
        };
        let resp = match resp {
            Ok(r) => r,
            Err(err) => {
                log::warn!("tts request failed: {err}");
                fall_back(&text, muted);
                return;
            }
        };
        // Validate status AND content type BEFORE reading the body: a missing
        // credential (JSON error) or an HTML/SPA fallback from the shell or
        // extension origin must never be decoded as mp3 and handed to <audio>.
        let content_type = resp.headers().get("content-type");
        if !transport::should_play_tts(resp.ok(), content_type.as_deref()) {
            log::warn!(
                "tts: non-audio response (status {}, type {:?})",
                resp.status(),
                content_type
            );
            fall_back(&text, muted);
            return;
        }
        let bytes = match resp.binary().await {
            Ok(b) => b,
            Err(err) => {
                log::warn!("tts body read failed: {err}");
                fall_back(&text, muted);
                return;
            }
        };
        // Too late: the person said stop, or a newer reply took over.
        if !WANTED.with(|wanted| wanted.is(reply)) {
            return;
        }
        if playback_needs_fallback(play_mp3(bytes, &text, muted)) {
            fall_back(&text, muted);
        }
    });
}

/// Build a Blob from mp3 bytes, object-URL it, and play through the persistent
/// audio element. Revokes the URL when playback ends. Returns how far it got,
/// so the caller can read the reply on-device if it never started. A later
/// rejection of the `play()` promise (autoplay blocked, undecodable audio)
/// falls back here, unless it was a barge-in `stop()`.
fn play_mp3(bytes: Vec<u8>, text: &str, muted: RwSignal<bool>) -> PlayOutcome {
    // Uint8Array → Blob([..], {type:"audio/mpeg"}).
    let array = js_sys::Uint8Array::from(bytes.as_slice());
    let parts = js_sys::Array::new();
    parts.push(&array.buffer());
    let bag = BlobPropertyBag::new();
    bag.set_type("audio/mpeg");
    let blob = match Blob::new_with_buffer_source_sequence_and_options(&parts, &bag) {
        Ok(b) => b,
        Err(_) => {
            log::warn!("tts: failed to build blob");
            return PlayOutcome::BlobFailed;
        }
    };
    let url = match Url::create_object_url_with_blob(&blob) {
        Ok(u) => u,
        Err(_) => {
            log::warn!("tts: failed to create object url");
            return PlayOutcome::UrlFailed;
        }
    };

    // Reuse the persistent element instead of creating a new one each time.
    // Mobile browsers remember that THIS element was primed by a user gesture,
    // so .play() from an async context will be allowed.
    TTS_AUDIO.with(|cell| {
        let audio = match cell.get() {
            Some(a) => a,
            None => {
                log::warn!("tts: not primed — call tts::prime() from a gesture handler");
                let _ = Url::revoke_object_url(&url);
                return PlayOutcome::NotPrimed;
            }
        };

        audio.set_src(&url);

        // Revoke the previous blob URL to avoid leaking object URLs when
        // successive TTS responses reuse the persistent element.
        PREV_URL.with(|prev| {
            if let Some(old) = prev.borrow_mut().replace(url.clone()) {
                let _ = Url::revoke_object_url(&old);
            }
        });

        // Revoke the object URL once playback finishes (one-shot).
        let cleanup_url = url.clone();
        let on_ended = Closure::once_into_js(move |_e: wasm_bindgen::JsValue| {
            let _ = Url::revoke_object_url(&cleanup_url);
        });
        audio.set_onended(Some(on_ended.unchecked_ref()));

        // play() returns a promise that rejects if autoplay is blocked. With a
        // primed element this should succeed even on mobile. If it still fails,
        // read the reply on-device instead (no crash) — except for the
        // AbortError a barge-in pause causes.
        if let Ok(promise) = audio.play() {
            let text = text.to_string();
            spawn_local(async move {
                if let Err(err) = wasm_bindgen_futures::JsFuture::from(promise).await {
                    let name = js_sys::Reflect::get(&err, &wasm_bindgen::JsValue::from_str("name"))
                        .ok()
                        .and_then(|n| n.as_string())
                        .unwrap_or_default();
                    log::warn!("tts: play() rejected ({name})");
                    if play_rejection_needs_fallback(&name) {
                        fall_back(&text, muted);
                    }
                }
            });
        }
        PlayOutcome::Started
    })
}

/// Is Ocean currently speaking? True only while the persistent audio element is
/// actively playing (primed, not paused, not finished). Used by the hands-free
/// modes to decide whether an incoming utterance should barge in.
pub fn is_playing() -> bool {
    let cloud = TTS_AUDIO.with(|cell| {
        cell.get()
            .map(|audio| !audio.paused() && !audio.ended() && audio.current_time() > 0.0)
            .unwrap_or(false)
    });
    cloud || device_speech().is_some_and(|synth| synth.speaking())
}

/// Stop playback immediately (barge-in). Pauses the persistent element, rewinds
/// it, revokes the in-flight blob URL, and drops audio that has not arrived yet.
/// Safe to call when nothing is playing.
pub fn stop() {
    WANTED.with(Wanted::begin);
    // Barge-in also silences the on-device fallback voice.
    if let Some(synth) = device_speech() {
        synth.cancel();
    }
    TTS_AUDIO.with(|cell| {
        if let Some(audio) = cell.get() {
            let _ = audio.pause();
            audio.set_current_time(0.0);
        }
    });
    PREV_URL.with(|prev| {
        if let Some(old) = prev.borrow_mut().take() {
            let _ = Url::revoke_object_url(&old);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tts_request_body_carries_only_text_no_provider_secret() {
        // The daemon owns the xAI credential; the surface must never send (or be
        // handed) a provider secret. The outbound TTS body is exactly the user
        // text — nothing else can ride along.
        let body = TtsRequest { text: "hello" };
        let json = serde_json::to_value(&body).expect("serialize tts body");
        assert_eq!(json, serde_json::json!({ "text": "hello" }));
        let obj = json.as_object().expect("tts body is an object");
        assert_eq!(obj.len(), 1);
        assert!(obj.contains_key("text"));
    }

    #[test]
    fn late_audio_is_dropped_after_a_stop_or_a_newer_reply() {
        let wanted = Wanted::default();
        let first = wanted.begin();
        assert!(wanted.is(first));
        // `stop()` begins again without a reply of its own.
        wanted.begin();
        assert!(!wanted.is(first));
        let second = wanted.begin();
        assert!(wanted.is(second) && !wanted.is(first));
    }

    #[test]
    fn on_device_fallback_setting_defaults_on() {
        // Never set, or any value other than an explicit "off": on.
        assert!(device_fallback_enabled_from(None));
        assert!(device_fallback_enabled_from(Some("on")));
        assert!(device_fallback_enabled_from(Some("garbage")));
        assert!(!device_fallback_enabled_from(Some("off")));
        assert_eq!(DEVICE_FALLBACK_KEY, "ocean-tts-device-fallback");
    }

    #[test]
    fn cloud_tts_failure_falls_back_to_device_speech_when_enabled_and_available() {
        assert_eq!(
            on_cloud_tts_failure(true, true),
            CloudTtsFailure::SpeakOnDevice
        );
    }

    #[test]
    fn cloud_tts_failure_keeps_todays_silence_when_fallback_is_off_or_unavailable() {
        assert_eq!(
            on_cloud_tts_failure(false, true),
            CloudTtsFailure::StaySilent
        );
        assert_eq!(
            on_cloud_tts_failure(true, false),
            CloudTtsFailure::StaySilent
        );
        assert_eq!(
            on_cloud_tts_failure(false, false),
            CloudTtsFailure::StaySilent
        );
    }

    #[test]
    fn a_play_time_failure_falls_back_but_started_playback_does_not() {
        for failed in [
            PlayOutcome::BlobFailed,
            PlayOutcome::UrlFailed,
            PlayOutcome::NotPrimed,
        ] {
            assert!(playback_needs_fallback(failed), "{failed:?}");
        }
        // Never read a reply twice.
        assert!(!playback_needs_fallback(PlayOutcome::Started));
    }

    #[test]
    fn a_rejected_play_falls_back_unless_the_user_barged_in() {
        // Autoplay blocked, or audio the element cannot decode.
        assert!(play_rejection_needs_fallback("NotAllowedError"));
        assert!(play_rejection_needs_fallback("NotSupportedError"));
        // `stop()` pauses mid-load: the promise rejects with AbortError. The
        // user just talked over Ocean, so it must stay quiet.
        assert!(!play_rejection_needs_fallback("AbortError"));
    }
}
