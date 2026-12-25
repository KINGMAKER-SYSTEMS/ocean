//! This app on a connected device: what it may do there, and how it loses and
//! finds the computer that Ocean runs on.
//!
//! A phone or laptop gets the app from Ocean's door for connected devices
//! (`devices/door.rs` in the daemon). Everywhere else [`Device::mode`] is None and
//! nothing in this file applies.

use std::time::Duration;

use futures_util::future::{select, Either};
use gloo_net::http::{Request, RequestBuilder, Response};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::AbortController;

use crate::{
    alerts,
    daemon::{local_storage, percent_encode_query_component, tab_storage},
};

/// This device, as the owner put it on the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMode {
    pub name: String,
    /// It may write to agents, not only read and answer approvals.
    pub send: bool,
    /// The computer that Ocean runs on.
    pub computer: String,
}

/// The parts of the app that a connected device may have to do without.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// Writing to an agent: messages, files, cards, new chats and speech.
    Sending,
    /// The files, the changes and the browser beside a chat.
    Workspace,
    Computers,
    Floor,
    Council,
    /// Phone calls, room calls and live voice.
    Calls,
    Maps,
    ProviderSignIn,
    ManageProjects,
    /// Everything in a room but reading, writing and approving.
    ManageRooms,
    /// The list of installed extensions.
    Extensions,
    /// The commands that go on in the background.
    Jobs,
    /// Taking back what a turn changed.
    Rewind,
    /// What is wrong with Ocean itself.
    Upkeep,
}

/// The one list of what the door for connected devices lets through.
fn available_on_device(feature: Feature, send: bool) -> bool {
    match feature {
        Feature::Sending => send,
        Feature::Workspace
        | Feature::Computers
        | Feature::Floor
        | Feature::Council
        | Feature::Calls
        | Feature::Maps
        | Feature::ProviderSignIn
        | Feature::ManageProjects
        | Feature::ManageRooms
        | Feature::Extensions
        | Feature::Jobs
        | Feature::Rewind
        | Feature::Upkeep => false,
    }
}

const MODE_KEY: &str = "ocean.device";
pub(crate) const ANSWER_TIMEOUT_MS: u32 = 8_000;
const FIRST_PAUSE_MS: u32 = 2_000;
const LONGEST_PAUSE_MS: u32 = 30_000;

#[derive(Clone, Copy)]
pub struct Device {
    mode: RwSignal<Option<DeviceMode>>,
    /// Why Ocean cannot be reached, while it cannot.
    lost: RwSignal<Option<String>>,
    looking: RwSignal<bool>,
    /// Counts how often the person or the network came back.
    pub(crate) returns: RwSignal<u32>,
    /// Nobody sees this page now.
    hidden: RwSignal<bool>,
}

impl Device {
    pub(crate) fn new() -> Self {
        Self {
            mode: RwSignal::new(None),
            lost: RwSignal::new(None),
            looking: RwSignal::new(false),
            returns: RwSignal::new(0),
            hidden: RwSignal::new(false),
        }
    }

    pub fn is_on(self) -> bool {
        self.mode.with(Option::is_some)
    }

    pub fn mode(self) -> Option<DeviceMode> {
        self.mode.get()
    }

    /// The mode for code that runs once and follows no change.
    pub(crate) fn now(self) -> Option<DeviceMode> {
        self.mode.get_untracked()
    }

    pub fn offers(self, feature: Feature) -> bool {
        self.mode.with(|mode| {
            mode.as_ref()
                .is_none_or(|mode| available_on_device(feature, mode.send))
        })
    }

    /// Whether this page itself shows a notification when a turn ends. A browser has
    /// one permission for them all, and on a connected device it is for `alerts.rs`.
    pub(crate) fn tells_of_ended_turns(self) -> bool {
        self.now().is_none()
    }

    pub fn is_lost(self) -> bool {
        self.lost.with(Option::is_some)
    }

    pub(crate) fn set_mode(self, mode: Option<DeviceMode>) {
        #[cfg(target_arch = "wasm32")]
        if let (Some(mode), Some(storage)) = (&mode, local_storage()) {
            let mode = serde_json::to_string(mode).expect("two texts and a flag are JSON");
            let _ = storage.set_item(MODE_KEY, &mode);
        }
        self.mode.set(mode);
    }

    /// At the start of a page that has run on a connected device before: wait
    /// until Ocean answers. The browser opens the page without Ocean too.
    pub(crate) async fn resume(self) {
        self.mode.set(saved_mode());
        self.find_computer().await;
    }

    /// Something went wrong on the way to Ocean. Ask it how this device stands,
    /// and return once it has answered. One asks at a time, and the others wait
    /// for the same answer. A device that was removed leaves for the Connect page.
    pub(crate) async fn find_computer(self) {
        if self.now().is_none() {
            return;
        }
        if self.looking.get_untracked() {
            while self.looking.get_untracked() {
                TimeoutFuture::new(250).await;
            }
            return;
        }
        self.looking.set(true);
        let mut pause = FIRST_PAUSE_MS;
        loop {
            let standing = ask_standing().await;
            if standing == Standing::Gone {
                alerts::unsubscribe().await;
                go_to(&connect_page(&here(), true));
                // Nothing here can go on.
                std::future::pending::<()>().await;
            }
            if self.heard(standing) {
                break;
            }
            self.wait(pause).await;
            pause = longer(pause);
        }
        self.looking.set(false);
    }

    /// As [`find_computer`](Self::find_computer), for a caller that goes on.
    pub(crate) fn look_for_computer(self) {
        spawn_local(self.find_computer());
    }

    /// Nothing waits for its next try any longer.
    pub(crate) fn wake(self) {
        self.returns.update(|returns| *returns += 1);
    }

    pub(crate) fn person_is_back(self) {
        self.wake();
        self.look_for_computer();
    }

    /// Whether nobody sees this page now.
    pub(crate) fn is_hidden(self) -> bool {
        self.hidden.get()
    }

    pub(crate) fn set_hidden(self, hidden: bool) {
        self.hidden.set(hidden);
    }

    /// Whether to ask for news now. A phone's battery and network are too good for
    /// a page that nobody sees.
    pub(crate) fn may_ask(self) -> bool {
        self.now().is_none() || !self.hidden.get_untracked()
    }

    /// `pause` on a connected device, for a timer that starts anew when somebody
    /// comes back to it.
    pub(crate) fn news_every(self, pause: Duration) -> Option<Duration> {
        self.is_on().then(|| {
            self.returns.track();
            pause
        })
    }

    /// Take in how this device stands. False if Ocean did not say.
    fn heard(self, standing: Standing) -> bool {
        let computer = self.now().map(|mode| mode.computer).unwrap_or_default();
        let lost = match standing {
            Standing::Connected { name, send } => {
                let mode = Some(DeviceMode {
                    name,
                    send,
                    computer,
                });
                if self.now() != mode {
                    self.set_mode(mode);
                }
                None
            }
            Standing::Silent(why) => Some(why.unwrap_or_else(|| cannot_reach(&computer))),
            Standing::Gone => return true,
        };
        if self.lost.with_untracked(|now| *now != lost) {
            self.lost.set(lost.clone());
        }
        lost.is_none()
    }

    /// Until the time is over or somebody comes back.
    pub(crate) async fn wait(self, ms: u32) {
        let returns = self.returns.get_untracked();
        for _ in 0..ms / 250 {
            TimeoutFuture::new(250).await;
            if self.returns.get_untracked() != returns {
                return;
            }
        }
    }
}

fn longer(pause: u32) -> u32 {
    (pause * 2).min(LONGEST_PAUSE_MS)
}

fn cannot_reach(computer: &str) -> String {
    format!(
        "Can't reach Ocean on {computer}. Check that the computer is on, that Ocean runs \
         there, and that Tailscale is on here."
    )
}

/// What `GET /v1/devices/self` says.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Connected {
        name: String,
        send: bool,
    },
    Gone,
    /// No answer, or none from Ocean, with its reason if there is one.
    Silent(Option<String>),
}

fn standing(answer: Option<Value>) -> Standing {
    let Some(answer) = answer else {
        return Standing::Silent(None);
    };
    match (answer["state"].as_str(), answer["name"].as_str()) {
        (Some("connected"), Some(name)) => Standing::Connected {
            name: name.into(),
            send: answer["send"] == true,
        },
        (Some(_), _) => Standing::Gone,
        (None, _) => Standing::Silent(answer["message"].as_str().map(String::from)),
    }
}

async fn ask_standing() -> Standing {
    let answer = in_time(Request::get("/v1/devices/self")).await;
    standing(match answer {
        Some(response) => response.json().await.ok(),
        None => None,
    })
}

/// The answer to a request without a body, if it comes [`within`] a short time.
pub(crate) async fn in_time(request: RequestBuilder) -> Option<Response> {
    let answer = within(ANSWER_TIMEOUT_MS, request, RequestBuilder::build);
    answer.await.ok()
}

/// A phone without its network can wait for minutes before a request fails. After
/// the limit the browser drops the request, so that it does not go out once the
/// network is back and nobody expects it any more.
pub(crate) async fn within(
    limit_ms: u32,
    request: RequestBuilder,
    finish: impl FnOnce(RequestBuilder) -> Result<Request, gloo_net::Error>,
) -> Result<Response, gloo_net::Error> {
    let abort = AbortController::new().expect("every browser with WebAssembly has it");
    let request = finish(request.abort_signal(Some(&abort.signal())))?;
    let timeout = TimeoutFuture::new(limit_ms);
    match select(std::pin::pin!(request.send()), timeout).await {
        Either::Left((response, _)) => response,
        Either::Right(_) => {
            abort.abort();
            Err(gloo_net::Error::GlooError("no answer".into()))
        }
    }
}

fn saved_mode() -> Option<DeviceMode> {
    let mode = local_storage()?.get_item(MODE_KEY).ok()??;
    serde_json::from_str(&mode).ok()
}

/// Leave for the Connect page if `/api/config` was refused because this device is
/// not connected. Other servers refuse with another error.
pub(crate) async fn leave_if_not_connected(refusal: &Value) -> bool {
    let refused = refusal["error"] == "device_not_connected";
    if refused {
        alerts::unsubscribe().await;
        go_to(&connect_page(&here(), false));
    }
    refused
}

/// The Connect page, which leads back to `here`. It says so if the device `was`
/// connected.
fn connect_page(here: &str, was: bool) -> String {
    let next = percent_encode_query_component(here);
    format!("/connect?next={next}{}", if was { "&gone=1" } else { "" })
}

fn here() -> String {
    let location = window().location();
    [location.pathname(), location.search(), location.hash()]
        .into_iter()
        .map(Result::unwrap_or_default)
        .collect()
}

fn go_to(page: &str) {
    let _ = window().location().replace(page);
}

/// Take this device off the list and forget what this page saved.
async fn disconnect() -> Result<(), String> {
    let answer = in_time(Request::delete("/v1/devices/self")).await;
    let left = answer.is_some_and(|answer| answer.ok() || answer.status() == 401);
    if !left {
        return Err(
            "Ocean did not answer, so this device is still connected. Try again, or \
                    remove it on your computer with /devices."
                .into(),
        );
    }
    alerts::unsubscribe().await;
    for storage in [local_storage(), tab_storage()].into_iter().flatten() {
        let _ = storage.clear();
    }
    if let Ok(caches) = window().caches() {
        if let Ok(names) = JsFuture::from(caches.keys()).await {
            for name in js_sys::Array::from(&names) {
                let _ = JsFuture::from(caches.delete(&name.as_string().unwrap_or_default())).await;
            }
        }
    }
    go_to("/connect");
    Ok(())
}

/// Says that Ocean cannot be reached, for as long as that is so.
#[component]
pub fn LostNotice(device: Device) -> impl IntoView {
    view! {
        <Show when=move || device.is_lost()>
            <div class="ocean-device-notice ocean-device-notice--lost" role="status">
                {move || device.lost.get()}
            </div>
        </Show>
    }
}

/// Takes the place of a message box on a device that may not send.
#[component]
pub fn ReadOnlyNote() -> impl IntoView {
    view! {
        <p class="ocean-read-only">
            "This device can read and approve. Change it on your computer with /devices."
        </p>
    }
}

/// Asks once whether this device shall leave Ocean.
#[component]
pub fn DisconnectDialog(device: Device, on_close: Callback<()>) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        if let Some(dialog) = dialog.get() {
            let _ = dialog.show_modal();
        }
    });
    let leave = move |_| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            error.set(disconnect().await.err());
            busy.set(false);
        });
    };
    view! {
        <dialog
            node_ref=dialog
            class="ocean-accounts"
            aria-labelledby="ocean-disconnect-title"
            on:keydown=move |event| if event.key() == "Escape" { event.stop_propagation() }
            on:cancel=move |event: web_sys::Event| {
                event.prevent_default();
                on_close.run(());
            }
        >
            <h2 id="ocean-disconnect-title">
                {move || device.mode().map(|mode| {
                    format!("Disconnect {} from Ocean on {}?", mode.name, mode.computer)
                })}
            </h2>
            <p>"To use it again you need a new code from your computer."</p>
            {move || error.get().map(|error| view! {
                <p class="ocean-accounts__error" role="alert">{error}</p>
            })}
            <div class="ocean-disconnect__actions">
                <button type="button" on:click=move |_| on_close.run(())>"Cancel"</button>
                <button
                    class="ocean-disconnect__leave"
                    type="button"
                    disabled=move || busy.get()
                    on:click=leave
                >
                    "Disconnect"
                </button>
            </div>
        </dialog>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn daemon_source(file: &str) -> String {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../platform/ocean-os/crates/ocean-daemon/src/"
        );
        std::fs::read_to_string(format!("{folder}{file}")).unwrap()
    }

    /// The routes in one of the door's two lists.
    fn routes<'a>(door: &'a str, list: &str) -> Vec<&'a str> {
        let (_, rest) = door
            .split_once(&format!("const {list}: &[&str] = &["))
            .unwrap();
        let (routes, _) = rest.split_once("];").unwrap();
        routes.split('"').skip(1).step_by(2).collect()
    }

    fn device(send: bool) -> Device {
        let device = Device::new();
        device.mode.set(Some(DeviceMode {
            name: "Ana's phone".into(),
            send,
            computer: "studio".into(),
        }));
        device
    }

    /// A control is drawn exactly when the door lets through what it asks for.
    #[test]
    fn a_device_is_offered_what_the_door_lets_through() {
        let (daemon, door) = (daemon_source("main.rs"), daemon_source("devices/door.rs"));
        let (always, sending) = (routes(&door, "RULES"), routes(&door, "SEND"));
        assert!(always.contains(&"POST /v1/permissions/{id}/decision"));
        for (feature, needs) in [
            (
                Feature::Sending,
                &[
                    "POST /v1/agent/turns",
                    "POST /v1/agent/sessions",
                    "POST /v1/agent/sessions/{id}/steer",
                    "POST /v1/requests/{id}/start",
                    "POST /v1/component/event",
                    "POST /v1/rooms/persistent/{key}/messages",
                    "POST /v1/rooms/persistent/{key}/attachments",
                    "POST /api/stt",
                    "POST /api/tts",
                ][..],
            ),
            (
                Feature::Workspace,
                &[
                    "GET /v1/fs/dirs",
                    "GET /v1/fs/file",
                    "GET /v1/repo/github/{project_id}/pulls",
                    "GET /v1/browser/screencast",
                ],
            ),
            (Feature::Computers, &["GET /v1/browser/boxes"]),
            (Feature::Floor, &["GET /v1/observatory/snapshot"]),
            (Feature::Council, &["GET /v1/longhouse/topics"]),
            (
                Feature::Calls,
                &[
                    "POST /v1/calls/place",
                    "POST /v1/rooms/{room_id}/livekit-token",
                    "POST /v1/voice/realtime/client-secret",
                ],
            ),
            (Feature::ProviderSignIn, &["GET /v1/auth/providers"]),
            (Feature::ManageProjects, &["POST /v1/projects"]),
            (Feature::Extensions, &["GET /v1/extensions"]),
            (Feature::Jobs, &["GET /v1/jobs", "POST /v1/jobs/{n}/stop"]),
            (
                Feature::Rewind,
                &[
                    "GET /v1/sessions/{id}/changes",
                    "POST /v1/sessions/{id}/undo",
                ],
            ),
            (Feature::Upkeep, &["GET /v1/status"]),
            (
                Feature::ManageRooms,
                &[
                    "POST /v1/rooms/persistent",
                    "PATCH /v1/rooms/persistent/{key}",
                    "POST /v1/rooms/persistent/{key}/close",
                    "POST /v1/rooms/persistent/{key}/invites",
                    "POST /v1/rooms/persistent/{key}/participants",
                    "POST /v1/rooms/persistent/{key}/outbox/retry",
                    "POST /v1/rooms/persistent/{key}/outbox/discard",
                    "POST /v1/rooms/persistent/{key}/summarize",
                    "POST /v1/rooms/persistent/{key}/artifacts",
                    "POST /v1/rooms/persistent/{key}/artifacts/{artifact_id}/amend",
                    "POST /v1/rooms/persistent/{key}/agents/{agent_member_id}/invoke",
                    "PUT /v1/rooms/persistent/{key}/agents/{agent_id}/settings",
                    "PUT /v1/rooms/persistent/{key}/prefs",
                ],
            ),
        ] {
            for route in needs {
                let named = format!("\"{route}\"");
                assert!(daemon.contains(&named) || door.contains(&named), "{route}");
                for send in [false, true] {
                    let open = always.contains(route) || send && sending.contains(route);
                    assert_eq!(device(send).offers(feature), open, "{feature:?}: {route}");
                }
            }
            assert!(Device::new().offers(feature), "{feature:?} off a device");
        }
        // The door sends no key for maps.
        assert!(!device(true).offers(Feature::Maps));
    }

    #[test]
    fn a_turn_that_ends_asks_for_no_permission_on_a_device() {
        assert!(Device::new().tells_of_ended_turns());
        assert!(!device(true).tells_of_ended_turns());
        assert!(!device(false).tells_of_ended_turns());
    }

    #[test]
    fn only_the_word_of_ocean_ends_a_connection() {
        assert_eq!(standing(None), Standing::Silent(None));
        let other = json!({ "error": "other_sign_in", "message": "Use the same account." });
        assert_eq!(
            standing(Some(other)),
            Standing::Silent(Some("Use the same account.".into()))
        );
        assert_eq!(standing(Some(json!("Bad gateway"))), Standing::Silent(None));
        for state in ["unknown", "waiting", "refused"] {
            let answer = json!({ "ok": true, "state": state });
            assert_eq!(standing(Some(answer)), Standing::Gone);
        }
        assert_eq!(
            connect_page("/?session=a1&x=b#c", true),
            "/connect?next=%2F%3Fsession%3Da1%26x%3Db%23c&gone=1"
        );
        assert_eq!(connect_page("/", false), "/connect?next=%2F");
    }

    #[test]
    fn a_silent_ocean_is_told_and_the_right_to_send_follows_its_answer() {
        let device = device(false);
        assert!(!device.heard(Standing::Silent(None)));
        let lost = device.lost.get_untracked().unwrap();
        assert!(lost.starts_with("Can't reach Ocean on studio."), "{lost}");
        assert!(device.is_on() && !device.offers(Feature::Sending));

        let connected = json!({ "state": "connected", "name": "Phone", "send": true });
        assert!(device.heard(standing(Some(connected))));
        assert!(!device.is_lost());
        assert!(device.offers(Feature::Sending));
        assert_eq!(device.mode().unwrap().computer, "studio");
    }

    #[test]
    fn a_device_asks_for_news_only_while_its_page_shows() {
        let pause = Duration::from_secs(10);
        for (device, asks_hidden) in [(device(true), false), (Device::new(), true)] {
            assert!(device.may_ask());
            device.set_hidden(true);
            assert_eq!(device.may_ask(), asks_hidden);
            device.set_hidden(false);
            assert!(device.may_ask());
            assert_eq!(device.news_every(pause), device.is_on().then_some(pause));
        }
    }

    #[test]
    fn the_pauses_grow_to_half_a_minute() {
        let pauses: Vec<u32> = std::iter::successors(Some(FIRST_PAUSE_MS), |ms| Some(longer(*ms)))
            .take(6)
            .collect();
        assert_eq!(pauses, [2_000, 4_000, 8_000, 16_000, 30_000, 30_000]);
    }
}
