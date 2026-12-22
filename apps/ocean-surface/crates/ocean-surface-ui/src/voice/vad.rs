//! Voice-activity detection core.
//!
//! The browser-coupled part (an `AnalyserNode` sampling the live mic) is thin;
//! the part worth testing is the silence/speech **state machine**. Given a
//! stream of per-frame RMS energy values plus a speak threshold and a hangover
//! count, it decides when speech starts and when it has truly ended — the
//! hangover prevents a brief mid-sentence pause from being treated as the end
//! of an utterance.
//!
//! `VadCore` is pure: no `web-sys`, no allocation, fully unit-testable off the
//! browser. The capture layer feeds it `push(rms)` once per audio frame and
//! reacts to the returned [`VadEvent`].

/// What the VAD decided for the frame just pushed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadEvent {
    /// No state change this frame.
    None,
    /// Speech just began (silence → speech).
    SpeechStart,
    /// Speech just ended: a run of silence long enough to clear the hangover.
    SpeechEnd,
}

/// Pure speech/silence state machine driven by per-frame RMS energy.
#[derive(Debug, Clone)]
pub struct VadCore {
    /// RMS above this counts as speech for the frame.
    speak_threshold: f32,
    /// How many consecutive silent frames end an utterance (the "hangover").
    hangover_frames: u32,
    /// Are we currently inside an utterance?
    in_speech: bool,
    /// Consecutive silent frames seen while `in_speech`.
    silent_run: u32,
}

impl VadCore {
    /// Create a VAD core.
    ///
    /// - `speak_threshold`: RMS energy (0.0–1.0-ish) above which a frame is
    ///   "speech". Typical mic speech sits around 0.02–0.1.
    /// - `hangover_frames`: number of consecutive silent frames required to
    ///   declare the utterance over. At 100ms/frame, `3` ≈ 300ms of silence.
    pub fn new(speak_threshold: f32, hangover_frames: u32) -> Self {
        Self {
            speak_threshold,
            hangover_frames,
            in_speech: false,
            silent_run: 0,
        }
    }

    /// Are we currently mid-utterance?
    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    /// Feed one frame of RMS energy; returns any state transition.
    pub fn push(&mut self, rms: f32) -> VadEvent {
        let loud = rms >= self.speak_threshold;

        if self.in_speech {
            if loud {
                // Still talking — reset the silence counter.
                self.silent_run = 0;
                VadEvent::None
            } else {
                self.silent_run += 1;
                if self.silent_run >= self.hangover_frames {
                    // Enough trailing silence: the utterance is over.
                    self.in_speech = false;
                    self.silent_run = 0;
                    VadEvent::SpeechEnd
                } else {
                    VadEvent::None
                }
            }
        } else if loud {
            // Silence → speech onset.
            self.in_speech = true;
            self.silent_run = 0;
            VadEvent::SpeechStart
        } else {
            VadEvent::None
        }
    }

    /// Force the state machine back to idle (e.g. on mode switch or stop).
    /// Exercised by tests; retained as part of the VAD's public surface.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.in_speech = false;
        self.silent_run = 0;
    }
}

/// How much louder than the normal threshold a sound must be to count as the
/// person while Ocean is talking. Speaker sound that echo cancellation misses
/// usually stays below this. A first value, not a measured one.
const PLAYBACK_THRESHOLD_FACTOR: f32 = 3.0;
/// How many such frames in a row it takes, about 130 ms at 60 frames a second:
/// longer than a click or a loud syllable of Ocean's own voice.
const BARGE_IN_FRAMES: u32 = 8;
/// How long the higher bar stays after playback ends, about 300 ms: the echo.
const PLAYBACK_TAIL_FRAMES: u32 = 18;

/// What to do with one frame of microphone sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardVerdict {
    /// Ocean is quiet: listen as usual.
    Open,
    /// Ocean is talking and this may be its own voice: do not listen.
    Hold,
    /// The person is talking over Ocean: stop playback and listen.
    BargeIn,
}

/// Keeps hands-free mode from hearing Ocean's own voice as the person's. Pure,
/// like [`VadCore`]; it sits in front of it, so speech that is only Ocean's
/// never starts a recording at all.
#[derive(Debug, Clone, Default)]
pub struct SelfSpeechGuard {
    /// Loud frames in a row while guarding.
    loud_run: u32,
    /// Frames of echo still to wait out after playback.
    tail_left: u32,
    /// The person already spoke over this playback, so the guard is off until
    /// it has ended.
    barged_in: bool,
}

impl SelfSpeechGuard {
    /// Judge one frame. `playing` is whether Ocean is talking right now.
    pub fn frame(&mut self, rms: f32, threshold: f32, playing: bool) -> GuardVerdict {
        if playing {
            self.tail_left = PLAYBACK_TAIL_FRAMES;
        } else if self.barged_in || self.tail_left == 0 {
            *self = Self::default();
            return GuardVerdict::Open;
        } else {
            self.tail_left -= 1;
        }
        if self.barged_in {
            return GuardVerdict::Open;
        }
        if rms >= threshold * PLAYBACK_THRESHOLD_FACTOR {
            self.loud_run += 1;
        } else {
            self.loud_run = 0;
        }
        if self.loud_run < BARGE_IN_FRAMES {
            return GuardVerdict::Hold;
        }
        self.barged_in = true;
        GuardVerdict::BargeIn
    }
}

/// Root-mean-square energy of a frame of normalized audio samples.
///
/// The `AnalyserNode` hands us time-domain samples (roughly -1.0..=1.0). RMS is
/// the standard cheap loudness estimate the VAD thresholds against. Returns 0.0
/// for an empty frame rather than NaN so callers never have to special-case it.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_speech_then_endpoints_after_hangover() {
        // 100ms frames; speak threshold 0.02, hangover 300ms (3 frames).
        let mut vad = VadCore::new(0.02, 3);
        assert_eq!(vad.push(0.001), VadEvent::None); // silence
        assert_eq!(vad.push(0.05), VadEvent::SpeechStart); // onset
        assert_eq!(vad.push(0.04), VadEvent::None); // still talking
        assert_eq!(vad.push(0.001), VadEvent::None); // pause frame 1
        assert_eq!(vad.push(0.001), VadEvent::None); // pause frame 2
        assert_eq!(vad.push(0.001), VadEvent::SpeechEnd); // hangover elapsed
    }

    #[test]
    fn brief_pause_does_not_end_speech() {
        let mut vad = VadCore::new(0.02, 3);
        assert_eq!(vad.push(0.05), VadEvent::SpeechStart);
        // One silent frame, then speech resumes — should NOT end.
        assert_eq!(vad.push(0.001), VadEvent::None);
        assert_eq!(vad.push(0.05), VadEvent::None);
        assert!(vad.in_speech());
    }

    #[test]
    fn threshold_is_inclusive() {
        let mut vad = VadCore::new(0.02, 2);
        // Exactly at threshold counts as speech.
        assert_eq!(vad.push(0.02), VadEvent::SpeechStart);
    }

    #[test]
    fn reset_returns_to_idle() {
        let mut vad = VadCore::new(0.02, 2);
        vad.push(0.05);
        assert!(vad.in_speech());
        vad.reset();
        assert!(!vad.in_speech());
        // After reset, next loud frame is a fresh onset.
        assert_eq!(vad.push(0.05), VadEvent::SpeechStart);
    }

    #[test]
    fn silence_throughout_never_fires() {
        let mut vad = VadCore::new(0.02, 3);
        for _ in 0..10 {
            assert_eq!(vad.push(0.0), VadEvent::None);
        }
        assert!(!vad.in_speech());
    }

    const NORMAL: f32 = 0.02;
    const BLEED: f32 = NORMAL * 2.0;
    const LOUD: f32 = NORMAL * 4.0;

    /// Run frames through the guard and the detector the way the listener does.
    fn hear(
        guard: &mut SelfSpeechGuard,
        vad: &mut VadCore,
        frames: impl IntoIterator<Item = (f32, bool)>,
    ) -> (Vec<GuardVerdict>, Vec<VadEvent>) {
        let (mut verdicts, mut events) = (Vec::new(), Vec::new());
        for (rms, playing) in frames {
            let verdict = guard.frame(rms, NORMAL, playing);
            let held = verdict == GuardVerdict::Hold;
            events.push(vad.push(if held { 0.0 } else { rms }));
            verdicts.push(verdict);
        }
        events.retain(|event| *event != VadEvent::None);
        (verdicts, events)
    }

    #[test]
    fn oceans_own_voice_is_never_recorded() {
        let (mut guard, mut vad) = (SelfSpeechGuard::default(), VadCore::new(NORMAL, 3));
        // The whole reply, then its echo dying away.
        let reply = [(BLEED, true)].repeat(200);
        let echo = [(BLEED, false)].repeat(PLAYBACK_TAIL_FRAMES as usize);
        let (verdicts, events) = hear(&mut guard, &mut vad, [reply, echo].concat());
        assert!(verdicts.iter().all(|v| *v == GuardVerdict::Hold));
        assert_eq!(events, []);
        // After that, listening is back to normal.
        let (verdicts, events) = hear(&mut guard, &mut vad, [(BLEED, false)]);
        assert_eq!(verdicts, [GuardVerdict::Open]);
        assert_eq!(events, [VadEvent::SpeechStart]);
    }

    #[test]
    fn talking_over_ocean_interrupts_it_once() {
        let (mut guard, mut vad) = (SelfSpeechGuard::default(), VadCore::new(NORMAL, 3));
        // One quiet frame starts the count again.
        let short = [(LOUD, true)].repeat(BARGE_IN_FRAMES as usize - 1);
        let frames = [short.clone(), vec![(BLEED, true)], short].concat();
        let (verdicts, events) = hear(&mut guard, &mut vad, frames);
        assert!(!verdicts.contains(&GuardVerdict::BargeIn));
        assert_eq!(events, []);
        // The next loud frame is enough. The person's words are then followed
        // at the normal bar, also while playback is still winding down.
        let words = [(LOUD, true), (BLEED, true), (BLEED, false), (BLEED, false)];
        let (verdicts, events) = hear(&mut guard, &mut vad, words);
        use GuardVerdict::{BargeIn, Open};
        assert_eq!(verdicts, [BargeIn, Open, Open, Open]);
        assert_eq!(events, [VadEvent::SpeechStart]);
        assert!(vad.in_speech());
        // The next reply is guarded again.
        assert_eq!(guard.frame(BLEED, NORMAL, true), GuardVerdict::Hold);
    }

    #[test]
    fn with_nothing_playing_the_guard_changes_nothing() {
        let sounds = [0.0, 0.05, 0.02, 0.0, 0.0, 0.0, 0.3, 0.0];
        let (mut guarded, mut plain) = (VadCore::new(NORMAL, 3), VadCore::new(NORMAL, 3));
        let mut guard = SelfSpeechGuard::default();
        let (verdicts, events) = hear(&mut guard, &mut guarded, sounds.map(|rms| (rms, false)));
        assert!(verdicts.iter().all(|v| *v == GuardVerdict::Open));
        let mut expected: Vec<_> = sounds.iter().map(|rms| plain.push(*rms)).collect();
        expected.retain(|event| *event != VadEvent::None);
        assert_eq!(events, expected);
    }

    #[test]
    fn rms_of_empty_is_zero() {
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn rms_of_silence_is_zero() {
        assert_eq!(rms(&[0.0, 0.0, 0.0, 0.0]), 0.0);
    }

    #[test]
    fn rms_of_constant_amplitude_equals_amplitude() {
        // RMS of a constant |x| signal is |x|.
        let r = rms(&[0.5, -0.5, 0.5, -0.5]);
        assert!((r - 0.5).abs() < 1e-6, "rms was {r}");
    }

    #[test]
    fn rms_full_scale_is_one() {
        let r = rms(&[1.0, -1.0, 1.0, -1.0]);
        assert!((r - 1.0).abs() < 1e-6, "rms was {r}");
    }
}
