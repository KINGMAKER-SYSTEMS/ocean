//! Native microphone capture for composer dictation.
//!
//! The TUI owns capture and metering only. Provider credentials and speech
//! recognition stay in the daemon behind `POST /v1/voice/stt`.

use std::sync::mpsc;

use tokio::sync::mpsc::UnboundedSender;

use super::action::Action;

/// Default maximum voice dictation capture duration (5 minutes).
pub const DEFAULT_MAX_CAPTURE_SECS: u64 = 300;
/// Hard upper bound for `OCEAN_DICTATION_MAX_SECS` (1 hour) to keep
/// sample buffers and WAV headers bounded.
const MAX_CAPTURE_SECS_LIMIT: u64 = 3_600;

#[cfg(any(target_os = "macos", test))]
const OUTPUT_SAMPLE_RATE: u32 = 16_000;
#[cfg(any(target_os = "macos", test))]
const MIN_CAPTURE_MS: u64 = 120;
#[cfg(any(target_os = "macos", test))]
const SILENCE_RMS_FLOOR: f32 = 0.002;
#[cfg(any(target_os = "macos", test))]
const DIDNT_CATCH_THAT: &str = "didn't catch that";

fn max_capture_secs_from(raw: Option<&str>) -> u64 {
    match raw.and_then(|value| value.trim().parse::<u64>().ok()) {
        Some(secs) if secs > 0 => secs.min(MAX_CAPTURE_SECS_LIMIT),
        _ => DEFAULT_MAX_CAPTURE_SECS,
    }
}

/// Effective maximum voice dictation capture duration in seconds, reading
/// `OCEAN_DICTATION_MAX_SECS` and falling back to [`DEFAULT_MAX_CAPTURE_SECS`]
/// on unset, invalid, or zero values (and clamping excessive values).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn max_capture_secs() -> u64 {
    let raw = std::env::var("OCEAN_DICTATION_MAX_SECS").ok();
    max_capture_secs_from(raw.as_deref())
}

/// When a finished transcript should submit through the same path as Enter.
///
/// `Hold` (the default) sends only hold-to-talk captures. `Always` sends every
/// finished transcript. `Never` leaves the text in the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceSend {
    #[default]
    Hold,
    Always,
    Never,
}

impl VoiceSend {
    /// Parse `OCEAN_VOICE_SEND`. Trimmed and case-insensitive.
    /// `always`/`on`/`1`/`true` → [`Always`](Self::Always);
    /// `never`/`off`/`0`/`false` → [`Never`](Self::Never);
    /// unset or unknown → [`Hold`](Self::Hold).
    pub fn from_raw(raw: Option<&str>) -> Self {
        let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::Hold;
        };
        match value.to_ascii_lowercase().as_str() {
            "always" | "on" | "1" | "true" => Self::Always,
            "never" | "off" | "0" | "false" => Self::Never,
            _ => Self::Hold,
        }
    }

    /// Read [`from_raw`](Self::from_raw) from `OCEAN_VOICE_SEND`.
    pub fn from_env() -> Self {
        let raw = std::env::var("OCEAN_VOICE_SEND").ok();
        Self::from_raw(raw.as_deref())
    }

    /// `Hold` sends only hold-to-talk (`!toggle`). `Always` sends. `Never` does not.
    pub fn sends(self, toggle: bool) -> bool {
        match self {
            Self::Hold => !toggle,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

#[derive(Clone, Copy)]
enum CaptureCommand {
    Finish,
    Cancel,
}

/// An owned capture lifetime. Dropping it always asks the capture thread to
/// discard the microphone stream, so leaving the TUI cannot strand a hot mic.
pub struct CaptureHandle {
    commands: mpsc::Sender<CaptureCommand>,
    closed: bool,
}

impl CaptureHandle {
    pub fn finish(&mut self) {
        if !self.closed {
            let _ = self.commands.send(CaptureCommand::Finish);
            self.closed = true;
        }
    }

    pub fn cancel(&mut self) {
        if !self.closed {
            let _ = self.commands.send(CaptureCommand::Cancel);
            self.closed = true;
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start one bounded capture. Device setup happens on a dedicated thread; all
/// results return through Elm actions and never mutate the app from callbacks.
pub fn start(id: u64, actions: UnboundedSender<Action>) -> Result<CaptureHandle, String> {
    let (commands, rx) = mpsc::channel();
    let commands_on_error = commands.clone();
    std::thread::Builder::new()
        .name("ocean-dictation".into())
        .spawn(move || capture(id, actions, rx, commands_on_error))
        .map_err(|error| format!("could not start microphone capture: {error}"))?;
    Ok(CaptureHandle {
        commands,
        closed: false,
    })
}

#[cfg(not(target_os = "macos"))]
fn capture(
    id: u64,
    actions: UnboundedSender<Action>,
    _commands: mpsc::Receiver<CaptureCommand>,
    _commands_on_error: mpsc::Sender<CaptureCommand>,
) {
    let _ = actions.send(Action::DictationCaptured {
        id,
        audio: Err("dictation capture is currently supported on macOS".into()),
    });
}

#[cfg(target_os = "macos")]
fn capture(
    id: u64,
    actions: UnboundedSender<Action>,
    commands: mpsc::Receiver<CaptureCommand>,
    commands_on_error: mpsc::Sender<CaptureCommand>,
) {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let result = (|| -> Result<(), String> {
        let host = cpal::default_host();
        let terminal_app = terminal_app_name_from(std::env::var("TERM_PROGRAM").ok().as_deref());
        let terminal_app = terminal_app.as_deref();
        let device = host.default_input_device().ok_or_else(|| {
            format_microphone_error("no microphone input found", None, terminal_app, None)
        })?;
        let device_name = device.name().ok();
        let device_label = device_name.as_deref();
        let supported = device.default_input_config().map_err(|error| {
            microphone_error("microphone unavailable", device_label, terminal_app, error)
        })?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0;
        let channels = usize::from(config.channels.max(1));
        let max_secs = max_capture_secs();
        let max_samples = (sample_rate as usize).saturating_mul(max_secs as usize);
        let initial_capacity = (sample_rate as usize).saturating_mul(4).min(max_samples);
        let samples = Arc::new(Mutex::new(Vec::<i16>::with_capacity(initial_capacity)));
        let stream_error = Arc::new(Mutex::new(None::<String>));
        let error_slot = Arc::clone(&stream_error);
        let callback_device = device_name.clone();
        let callback_app = terminal_app.map(str::to_string);
        let error_callback = move |error| {
            if let Ok(mut slot) = error_slot.lock() {
                *slot = Some(microphone_error(
                    "microphone stream failed",
                    callback_device.as_deref(),
                    callback_app.as_deref(),
                    error,
                ));
            }
            let _ = commands_on_error.send(CaptureCommand::Finish);
        };

        let sink = CaptureSink {
            id,
            samples: Arc::clone(&samples),
            actions: actions.clone(),
            meter_at: Arc::new(Mutex::new(Instant::now())),
            max_samples,
        };
        let stream = build_stream(
            &device,
            &config,
            sample_format,
            channels,
            sink,
            error_callback,
            device_label,
            terminal_app,
        )?;
        // Device discovery/build may outlive a short hold. Honor the queued
        // release/cancel before `play()` so a late-open task never turns on the
        // microphone after the operator has already let go.
        match commands.try_recv() {
            Ok(CaptureCommand::Cancel) | Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Ok(CaptureCommand::Finish) => {
                return Err("recording ended before the microphone opened — try again".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        stream.play().map_err(|error| {
            microphone_error(
                "microphone permission denied",
                device_label,
                terminal_app,
                error,
            )
        })?;
        let _ = actions.send(Action::DictationCaptureStarted { id });

        let max_duration = Duration::from_secs(max_secs);
        let started = Instant::now();
        let finish = loop {
            match commands.recv_timeout(Duration::from_millis(25)) {
                Ok(CaptureCommand::Finish) => break true,
                Ok(CaptureCommand::Cancel) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break false;
                }
                Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() >= max_duration => {
                    break true;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        drop(stream);
        if !finish {
            return Ok(());
        }
        if let Some(error) = stream_error.lock().ok().and_then(|mut slot| slot.take()) {
            return Err(error);
        }
        let elapsed = started.elapsed();
        let input = samples
            .lock()
            .map_err(|_| "microphone sample buffer failed".to_string())?;
        let wav = finalize_capture(&input, sample_rate, elapsed, max_secs)?;
        let _ = actions.send(Action::DictationCaptured { id, audio: Ok(wav) });
        Ok(())
    })();

    if let Err(error) = result {
        let _ = actions.send(Action::DictationCaptured {
            id,
            audio: Err(error),
        });
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct CaptureSink {
    id: u64,
    samples: std::sync::Arc<std::sync::Mutex<Vec<i16>>>,
    actions: UnboundedSender<Action>,
    meter_at: std::sync::Arc<std::sync::Mutex<std::time::Instant>>,
    max_samples: usize,
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)] // the stream's settings, one call
fn build_stream<E>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    channels: usize,
    sink: CaptureSink,
    error: E,
    device_name: Option<&str>,
    terminal_app: Option<&str>,
) -> Result<cpal::Stream, String>
where
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    use cpal::traits::DeviceTrait;
    let stream = match format {
        cpal::SampleFormat::F32 => {
            let sink = sink.clone();
            device.build_input_stream(
                config,
                move |data: &[f32], _| {
                    ingest(
                        data.chunks(channels).map(|frame| {
                            frame.iter().copied().sum::<f32>() / frame.len().max(1) as f32
                        }),
                        &sink,
                    );
                },
                error,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let sink = sink.clone();
            device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    ingest(
                        data.chunks(channels).map(|frame| {
                            frame.iter().map(|sample| f32::from(*sample)).sum::<f32>()
                                / frame.len().max(1) as f32
                                / f32::from(i16::MAX)
                        }),
                        &sink,
                    );
                },
                error,
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let sink = sink.clone();
            device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    ingest(
                        data.chunks(channels).map(|frame| {
                            let average =
                                frame.iter().map(|sample| f32::from(*sample)).sum::<f32>()
                                    / frame.len().max(1) as f32;
                            (average - 32_768.0) / 32_768.0
                        }),
                        &sink,
                    );
                },
                error,
                None,
            )
        }
        other => return Err(format!("unsupported microphone sample format: {other:?}")),
    };
    stream.map_err(|error| {
        microphone_error(
            "could not open microphone",
            device_name,
            terminal_app,
            error,
        )
    })
}

#[cfg(target_os = "macos")]
fn ingest<I>(frames: I, sink: &CaptureSink)
where
    I: Iterator<Item = f32>,
{
    use std::time::{Duration, Instant};

    let mut sum_sq = 0.0f32;
    let mut count = 0usize;
    if let Ok(mut output) = sink.samples.lock() {
        for sample in frames {
            if output.len() >= sink.max_samples {
                break;
            }
            let sample = sample.clamp(-1.0, 1.0);
            output.push((sample * f32::from(i16::MAX)) as i16);
            sum_sq += sample * sample;
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    if let Ok(mut last) = sink.meter_at.lock() {
        if last.elapsed() >= Duration::from_millis(33) {
            *last = Instant::now();
            let rms = (sum_sq / count as f32).sqrt();
            let _ = sink.actions.send(Action::DictationLevel {
                id: sink.id,
                level: normalized_level(rms),
            });
        }
    }
}

/// Friendly terminal app name for a `TERM_PROGRAM` value. Takes the value as a
/// parameter so tests never mutate the process environment. Multiplexers are
/// not the app macOS grants microphone access to, so they yield `None`.
#[cfg(any(target_os = "macos", test))]
fn terminal_app_name_from(term_program: Option<&str>) -> Option<String> {
    let raw = term_program?.trim();
    let name = match raw {
        "" | "tmux" | "screen" => return None,
        "Apple_Terminal" => "Terminal",
        "iTerm.app" => "iTerm",
        "vscode" => "Visual Studio Code",
        "ghostty" => "Ghostty",
        other => other,
    };
    Some(name.to_string())
}

/// One status line for a microphone failure: names the input device when
/// known and points at the macOS Microphone permission for the terminal app.
#[cfg(any(target_os = "macos", test))]
fn format_microphone_error(
    context: &str,
    device_name: Option<&str>,
    terminal_app: Option<&str>,
    error: Option<&dyn std::fmt::Display>,
) -> String {
    let mut line = match device_name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("{context} (input device \"{name}\")"),
        None => format!("{context} (no input device found)"),
    };
    if let Some(error) = error {
        line.push_str(&format!(": {error}"));
    }
    let app = terminal_app
        .map(str::trim)
        .filter(|app| !app.is_empty())
        .unwrap_or("your terminal app");
    line.push_str(&format!(
        "; grant Microphone access to {app} in System Settings → Privacy & Security → Microphone"
    ));
    line
}

#[cfg(target_os = "macos")]
fn microphone_error(
    context: &str,
    device_name: Option<&str>,
    terminal_app: Option<&str>,
    error: impl std::fmt::Display,
) -> String {
    format_microphone_error(context, device_name, terminal_app, Some(&error))
}

#[cfg(any(target_os = "macos", test))]
fn normalized_level(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    // Map -50dB..0dB to 0..1. Speech commonly falls around -35dB..-12dB.
    ((20.0 * rms.log10() + 50.0) / 50.0).clamp(0.0, 1.0)
}

#[cfg(any(target_os = "macos", test))]
fn resample_mono(samples: &[i16], input_rate: u32, output_rate: u32) -> Vec<i16> {
    if samples.is_empty() || input_rate == 0 || output_rate == 0 {
        return Vec::new();
    }
    if input_rate == output_rate {
        return samples.to_vec();
    }
    let output_len = samples.len().saturating_mul(output_rate as usize) / input_rate as usize;
    (0..output_len)
        .map(|index| {
            let position = index as f64 * input_rate as f64 / output_rate as f64;
            let left = position.floor() as usize;
            let right = (left + 1).min(samples.len() - 1);
            let fraction = position - left as f64;
            (f64::from(samples[left])
                + (f64::from(samples[right]) - f64::from(samples[left])) * fraction)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
fn pcm_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&sample| {
            let norm = f64::from(sample) / f64::from(i16::MAX);
            norm * norm
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

#[cfg(any(target_os = "macos", test))]
fn finalize_capture(
    samples: &[i16],
    input_rate: u32,
    elapsed: std::time::Duration,
    max_secs: u64,
) -> Result<Vec<u8>, String> {
    if elapsed < std::time::Duration::from_millis(MIN_CAPTURE_MS) {
        return Err(DIDNT_CATCH_THAT.into());
    }
    let max_samples = (input_rate as usize).saturating_mul(max_secs as usize);
    let bounded = if samples.len() > max_samples {
        &samples[..max_samples]
    } else {
        samples
    };
    let pcm = resample_mono(bounded, input_rate, OUTPUT_SAMPLE_RATE);
    let rms = pcm_rms(&pcm);
    if pcm.is_empty() || !rms.is_finite() || rms < SILENCE_RMS_FLOOR {
        return Err(DIDNT_CATCH_THAT.into());
    }
    pcm16_wav(&pcm, OUTPUT_SAMPLE_RATE)
}

#[cfg(any(target_os = "macos", test))]
fn pcm16_wav(samples: &[i16], sample_rate: u32) -> Result<Vec<u8>, String> {
    let data_len = samples
        .len()
        .checked_mul(2)
        .and_then(|len| u32::try_from(len).ok())
        .ok_or_else(|| "dictation recording is too large".to_string())?;
    let riff_len = 36u32
        .checked_add(data_len)
        .ok_or_else(|| "dictation recording is too large".to_string())?;
    let byte_rate = sample_rate
        .checked_mul(2)
        .ok_or_else(|| "invalid dictation sample rate".to_string())?;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(wav)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_normalization_is_bounded_and_monotonic() {
        assert_eq!(normalized_level(0.0), 0.0);
        let quiet = normalized_level(0.01);
        let speech = normalized_level(0.1);
        assert!(quiet < speech);
        assert!((0.0..=1.0).contains(&quiet));
        assert_eq!(normalized_level(1.0), 1.0);
    }

    #[test]
    fn resampler_reduces_48k_to_16k() {
        let input: Vec<i16> = (0..48_000).map(|index| (index % 100) as i16).collect();
        let output = resample_mono(&input, 48_000, 16_000);
        assert_eq!(output.len(), 16_000);
        assert_eq!(output[0], input[0]);
    }

    #[test]
    fn wav_header_describes_mono_pcm_payload() {
        let wav = pcm16_wav(&[1, -2, 3], 16_000).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(wav.len(), 50);
    }

    #[test]
    fn max_capture_secs_defaults_overrides_and_clamps() {
        assert_eq!(DEFAULT_MAX_CAPTURE_SECS, 300);
        assert_eq!(max_capture_secs_from(None), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(max_capture_secs_from(Some("")), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(max_capture_secs_from(Some("   ")), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(max_capture_secs_from(Some("0")), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(max_capture_secs_from(Some("-10")), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(max_capture_secs_from(Some("abc")), DEFAULT_MAX_CAPTURE_SECS);
        assert_eq!(
            max_capture_secs_from(Some("99999999999999999999999999")),
            DEFAULT_MAX_CAPTURE_SECS
        );
        assert_eq!(max_capture_secs_from(Some("1")), 1);
        assert_eq!(max_capture_secs_from(Some("60")), 60);
        assert_eq!(max_capture_secs_from(Some(" 450 ")), 450);
        assert_eq!(
            max_capture_secs_from(Some("100000")),
            MAX_CAPTURE_SECS_LIMIT
        );
    }

    #[test]
    fn finalize_capture_retains_60s_and_300s_cap_hits_as_16k_wav() {
        use std::time::Duration;

        // 60s capture at 48 kHz resamples to a full 60s 16 kHz mono WAV.
        let speech_60s_48k: Vec<i16> = (0..(48_000 * 60))
            .map(|i| if i % 64 < 32 { 3_000 } else { -3_000 })
            .collect();
        let wav_60s = finalize_capture(
            &speech_60s_48k,
            48_000,
            Duration::from_secs(60),
            DEFAULT_MAX_CAPTURE_SECS,
        )
        .expect("60s capture should encode into a WAV");
        let expected_60s_data = 60u32 * OUTPUT_SAMPLE_RATE * 2;
        assert_eq!(&wav_60s[0..4], b"RIFF");
        assert_eq!(&wav_60s[8..12], b"WAVE");
        assert_eq!(
            u32::from_le_bytes(wav_60s[24..28].try_into().unwrap()),
            OUTPUT_SAMPLE_RATE
        );
        assert_eq!(
            u32::from_le_bytes(wav_60s[40..44].try_into().unwrap()),
            expected_60s_data
        );
        assert_eq!(wav_60s.len(), 44 + expected_60s_data as usize);

        // Full 300s cap hit preserves the full 5-minute capture.
        let speech_300s_16k: Vec<i16> = (0..(16_000 * 300))
            .map(|i| if i % 32 < 16 { 2_500 } else { -2_500 })
            .collect();
        let wav_300s = finalize_capture(
            &speech_300s_16k,
            16_000,
            Duration::from_secs(300),
            DEFAULT_MAX_CAPTURE_SECS,
        )
        .expect("300s cap hit should retain audio");
        let expected_300s_data = 300u32 * OUTPUT_SAMPLE_RATE * 2;
        assert_eq!(
            u32::from_le_bytes(wav_300s[40..44].try_into().unwrap()),
            expected_300s_data
        );
        assert_eq!(wav_300s.len(), 44 + expected_300s_data as usize);
    }

    #[test]
    fn finalize_capture_truncates_oversized_buffer_to_cap_without_discarding() {
        use std::time::Duration;

        // 5 seconds of audible samples with a 3-second cap keeps the first 3 seconds.
        let speech_5s: Vec<i16> = (0..(16_000 * 5))
            .map(|i| if i % 32 < 16 { 4_000 } else { -4_000 })
            .collect();
        let wav = finalize_capture(&speech_5s, 16_000, Duration::from_secs(5), 3)
            .expect("cap truncation should preserve capped audio");
        let expected_data = 3u32 * OUTPUT_SAMPLE_RATE * 2;
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            expected_data
        );
        assert_eq!(wav.len(), 44 + expected_data as usize);
    }

    #[test]
    fn finalize_capture_rejects_too_short_empty_and_silent_audio() {
        use std::time::Duration;

        let audible = vec![4_000i16; 16_000];
        assert_eq!(
            finalize_capture(&audible, 16_000, Duration::from_millis(0), 300),
            Err("didn't catch that".into())
        );
        assert_eq!(
            finalize_capture(
                &audible,
                16_000,
                Duration::from_millis(MIN_CAPTURE_MS - 1),
                300,
            ),
            Err("didn't catch that".into())
        );

        assert_eq!(
            finalize_capture(&[], 16_000, Duration::from_secs(1), 300),
            Err("didn't catch that".into())
        );

        let zeros = vec![0i16; 16_000];
        assert_eq!(
            finalize_capture(&zeros, 16_000, Duration::from_secs(1), 300),
            Err("didn't catch that".into())
        );

        // Near-silent noise floor (~-70 dB) is rejected as silence.
        let near_silent: Vec<i16> = (0..16_000)
            .map(|i| if i & 1 == 0 { 10 } else { -10 })
            .collect();
        assert_eq!(
            finalize_capture(&near_silent, 16_000, Duration::from_secs(1), 300),
            Err("didn't catch that".into())
        );
    }

    #[test]
    fn microphone_error_names_device_and_points_at_settings() {
        let fix = "System Settings → Privacy & Security → Microphone";
        let busy: &dyn std::fmt::Display = &"device busy";
        assert_eq!(
            format_microphone_error("open input stream", Some("MacBook Pro Microphone"), None, Some(busy)),
            format!(
                "open input stream (input device \"MacBook Pro Microphone\"): device busy; grant Microphone access to your terminal app in {fix}"
            )
        );
        assert_eq!(
            format_microphone_error("start capture", Some("USB Mic"), Some("iTerm"), Some(&std::io::Error::other("denied"))),
            format!(
                "start capture (input device \"USB Mic\"): denied; grant Microphone access to iTerm in {fix}"
            )
        );
    }

    #[test]
    fn microphone_error_without_device_or_cause_uses_missing_device_phrasing() {
        let line =
            format_microphone_error("no microphone input found", None, Some("Ghostty"), None);
        assert_eq!(
            line,
            "no microphone input found (no input device found); grant Microphone access to Ghostty in System Settings → Privacy & Security → Microphone"
        );
        assert!(!line.contains(": ;"));
        // A blank device name is treated as unknown.
        assert!(format_microphone_error("x", Some("  "), Some(" "), None)
            .contains("(no input device found); grant Microphone access to your terminal app"));
    }

    #[test]
    fn terminal_app_name_maps_known_programs_and_skips_multiplexers() {
        assert_eq!(
            terminal_app_name_from(Some("Apple_Terminal")).as_deref(),
            Some("Terminal")
        );
        assert_eq!(
            terminal_app_name_from(Some("iTerm.app")).as_deref(),
            Some("iTerm")
        );
        assert_eq!(
            terminal_app_name_from(Some("vscode")).as_deref(),
            Some("Visual Studio Code")
        );
        assert_eq!(
            terminal_app_name_from(Some("WezTerm")).as_deref(),
            Some("WezTerm")
        );
        assert_eq!(terminal_app_name_from(Some("tmux")), None);
        assert_eq!(terminal_app_name_from(Some("  ")), None);
        assert_eq!(terminal_app_name_from(None), None);
    }

    #[test]
    fn voice_send_from_raw_parses_known_values_and_defaults_unknown() {
        assert_eq!(VoiceSend::from_raw(None), VoiceSend::Hold);
        assert_eq!(VoiceSend::from_raw(Some("")), VoiceSend::Hold);
        assert_eq!(VoiceSend::from_raw(Some("   ")), VoiceSend::Hold);
        assert_eq!(VoiceSend::from_raw(Some("hold")), VoiceSend::Hold);
        assert_eq!(VoiceSend::from_raw(Some("maybe")), VoiceSend::Hold);
        for raw in ["always", "ALWAYS", " on ", "1", "True"] {
            assert_eq!(VoiceSend::from_raw(Some(raw)), VoiceSend::Always, "{raw}");
        }
        for raw in ["never", "NEVER", " off ", "0", "False"] {
            assert_eq!(VoiceSend::from_raw(Some(raw)), VoiceSend::Never, "{raw}");
        }
        assert_eq!(VoiceSend::default(), VoiceSend::Hold);
    }

    #[test]
    fn voice_send_sends_hold_only_for_hold_to_talk() {
        assert!(VoiceSend::Hold.sends(false));
        assert!(!VoiceSend::Hold.sends(true));
        assert!(VoiceSend::Always.sends(false));
        assert!(VoiceSend::Always.sends(true));
        assert!(!VoiceSend::Never.sends(false));
        assert!(!VoiceSend::Never.sends(true));
    }
}
