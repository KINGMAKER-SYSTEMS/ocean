//! Typed status/health state + the bottom row's pure segment selection.
//!
//! Health is tracked per SOURCE (daemon probe, SSE transport) so a recovery
//! clears only its own source — the effective indication stays degraded while
//! ANY source remains degraded. Healthy/recovered success text is never
//! rendered; the segment simply disappears.
//!
//! The bottom row selects, in priority order: model, effective degraded
//! health, unresolved error/notice, live activity, exceptional Git. Selection
//! is width-aware — lowest-priority context clips first, whole segments at a
//! time, and the model is never dropped. Formatting lives here as pure
//! functions so it's unit-testable without a terminal; `app::draw_status`
//! composes the returned segments with theme colours.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::action::HealthSource;
use super::git;
use super::theme;

/// Independently-clearable degraded state per health source. `Some(condition)`
/// = degraded with that terse condition; `None` = healthy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    daemon: Option<String>,
    sse: Option<String>,
    upkeep: Option<String>,
}

impl Health {
    /// Mark `source` degraded with `condition` (replaces the source's prior
    /// condition; never touches the other source).
    pub fn degrade(&mut self, source: HealthSource, condition: String) {
        match source {
            HealthSource::Daemon => self.daemon = Some(condition),
            HealthSource::Sse => self.sse = Some(condition),
            HealthSource::Upkeep => self.upkeep = Some(condition),
        }
    }

    /// Mark `source` healthy. Clears ONLY that source — a daemon recovery must
    /// not mask a still-degraded stream, and vice versa.
    pub fn recover(&mut self, source: HealthSource) {
        match source {
            HealthSource::Daemon => self.daemon = None,
            HealthSource::Sse => self.sse = None,
            HealthSource::Upkeep => self.upkeep = None,
        }
    }

    /// The effective degraded condition, if any. The daemon probe outranks the
    /// SSE transport: a dead daemon explains a dead stream, so it reads first.
    pub fn effective(&self) -> Option<&str> {
        let sources = [&self.daemon, &self.sse, &self.upkeep];
        sources.into_iter().find_map(|source| source.as_deref())
    }
}

/// A colour role for a segment, mapped to a concrete `theme::` colour by the
/// renderer. Kept as a small enum (not a ratatui `Color`) so this module stays
/// terminal-agnostic and testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Primary info (the bound model) — foreground.
    Primary,
    /// Muted contextual info (activity) — comment grey.
    Muted,
    /// Attention (degraded health, unresolved error, exceptional Git).
    Warn,
}

/// One rendered segment: its text and colour role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub tone: Tone,
}

impl Segment {
    fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: sanitize(&text.into()),
            tone,
        }
    }
}

/// Layout-safe text: newlines/tabs become spaces, remaining control chars are
/// stripped. Daemon-fed strings (model ids, error bodies) are untrusted for
/// layout and must never wrap or corrupt the single status row.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect()
}

/// Live voice dictation recording state for the bottom status row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecordingStatus {
    /// Whole elapsed seconds since microphone capture started.
    pub elapsed_secs: u64,
    /// Latest normalized input level in `0.0..=1.0`.
    pub level: f32,
    /// Effective capture duration cap in seconds.
    pub max_secs: u64,
}

/// Everything the bottom row draws from, snapshotted once per frame.
pub struct StatusData<'a> {
    /// Model driving turns, if bound. Highest priority — never clipped.
    pub model: Option<&'a str>,
    /// Effective degraded health condition ([`Health::effective`]).
    pub health: Option<&'a str>,
    /// Unresolved error/notice message (empty/whitespace = nothing to show).
    pub error: Option<&'a str>,
    /// Live turn/tool activity, derived from chat state (`working` or the
    /// current tool name). `None` when idle — never a stale copy.
    pub activity: Option<&'a str>,
    /// Cached git status; the branch renders whenever the workspace is a
    /// repo, the counts (and Warn tone) only when nonzero.
    pub git: Option<&'a git::Status>,
    /// Last finished turn's tokens/sec, as the daemon reported it (provider
    /// usage when available, daemon estimate otherwise). `None` = no reading.
    pub tok_per_s: Option<f64>,
    /// Authoritative provider-reported total for the last finished turn.
    /// Unknown totals stay absent; cache breakdowns are never added here.
    pub provider_footprint: Option<u64>,
    /// Active voice dictation recording timer, input level, and cap.
    /// `None` when idle or outside the recording phase.
    pub recording: Option<RecordingStatus>,
}

/// Width of the two-space separator between rendered segments (plain ASCII —
/// no decorative interpuncts on UI surfaces).
const SEP_W: usize = 2;

/// Number of cells in the compact footer recording level bar.
const RECORDING_LEVEL_BAR_CELLS: usize = 6;

/// Seconds before the capture cap when recording switches to a warning countdown.
pub(crate) const RECORDING_CAP_WARN_SECS: u64 = 10;

/// Build the ordered segment list, clipping to `max_width` display columns.
/// LAYOUT order: model · branch · health · error · recording · activity · processed tokens/rate.
/// SURVIVAL is separate: on overflow whole segments drop by rank — processed
/// tokens/rate first, then activity, then branch, then health/error/recording;
/// the model (identity, rank 0) never drops. Whatever survives alone is
/// width-clamped so a single long name can't overflow the row.
pub fn segments(d: &StatusData, max_width: usize) -> Vec<Segment> {
    // (segment, drop_rank) — higher rank drops first; ties drop rightmost.
    let mut ranked: Vec<(Segment, u8)> = Vec::new();
    if let Some(m) = d.model {
        ranked.push((Segment::new(m.to_string(), Tone::Primary), 0));
    }
    if let Some(g) = d.git {
        if let Some(seg) = git_segment(g) {
            ranked.push((seg, 2));
        }
    }
    if let Some(h) = d.health {
        ranked.push((Segment::new(h.to_string(), Tone::Warn), 1));
    }
    if let Some(e) = d.error.filter(|e| !e.trim().is_empty()) {
        ranked.push((Segment::new(e.to_string(), Tone::Warn), 1));
    }
    if let Some(rec) = d.recording {
        ranked.push((recording_segment(rec), 1));
    }
    if let Some(a) = d.activity {
        ranked.push((Segment::new(a.to_string(), Tone::Muted), 3));
    }
    if d.provider_footprint.is_some() || d.tok_per_s.is_some() {
        let mut metrics = Vec::new();
        if let Some(total) = d.provider_footprint {
            metrics.push(format!("{} tokens processed", compact_token_count(total)));
        }
        if let Some(rate) = d.tok_per_s {
            metrics.push(format!("{rate:.0} tok/s"));
        }
        ranked.push((Segment::new(metrics.join(", "), Tone::Muted), 4));
    }
    while ranked.len() > 1 && ranked_row_width(&ranked) > max_width {
        let idx = ranked
            .iter()
            .enumerate()
            .max_by_key(|(i, (_, rank))| (*rank, *i))
            .map(|(i, _)| i)
            .expect("non-empty");
        ranked.remove(idx);
    }
    let mut out: Vec<Segment> = ranked.into_iter().map(|(s, _)| s).collect();
    if let [only] = out.as_mut_slice() {
        let budget = max_width.saturating_sub(1); // leading pad space
        if only.text.width() > budget {
            only.text = truncate_cells(&only.text, budget);
        }
    }
    out
}

fn compact_token_count(tokens: u64) -> String {
    const THOUSAND: u64 = 1_000;
    const MILLION: u64 = 1_000_000;
    if tokens >= MILLION {
        format!("{:.1}m", tokens as f64 / MILLION as f64)
    } else if tokens >= THOUSAND {
        format!("{}k", tokens / THOUSAND)
    } else {
        tokens.to_string()
    }
}

/// [`row_width`] over the ranked working list.
fn ranked_row_width(segs: &[(Segment, u8)]) -> usize {
    let text: usize = segs.iter().map(|(s, _)| s.text.width()).sum();
    text + segs.len().saturating_sub(1) * SEP_W + 1
}

/// Hard-clip `s` to at most `max` display cells (no ellipsis — plain clip).
fn truncate_cells(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

/// Git: `branch [~dirty +ahead -behind]` (plain ASCII). The branch is
/// identity and renders whenever the workspace is a repo; the counts stay
/// exceptional — appended (and the tone warns) only when nonzero.
fn git_segment(g: &git::Status) -> Option<Segment> {
    if !g.is_repo || g.branch.is_empty() {
        return None;
    }
    let mut text = g.branch.clone();
    if g.dirty > 0 {
        text.push_str(&format!(" ~{}", g.dirty));
    }
    if g.ahead > 0 {
        text.push_str(&format!(" +{}", g.ahead));
    }
    if g.behind > 0 {
        text.push_str(&format!(" -{}", g.behind));
    }
    let exceptional = g.dirty > 0 || g.ahead > 0 || g.behind > 0;
    Some(Segment::new(
        text,
        if exceptional { Tone::Warn } else { Tone::Muted },
    ))
}

/// Voice recording: `● REC M:SS ▓▓▓░░░`, switching to `Tone::Warn` with a
/// `· Ns left` countdown when within [`RECORDING_CAP_WARN_SECS`] of the cap.
fn recording_segment(r: RecordingStatus) -> Segment {
    let mins = r.elapsed_secs / 60;
    let secs = r.elapsed_secs % 60;
    let level = if r.level.is_finite() {
        r.level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = ((level * RECORDING_LEVEL_BAR_CELLS as f32).round() as usize)
        .min(RECORDING_LEVEL_BAR_CELLS);
    let mut bar = String::with_capacity(RECORDING_LEVEL_BAR_CELLS * 3);
    for idx in 0..RECORDING_LEVEL_BAR_CELLS {
        bar.push_str(if idx < filled {
            theme::g("▓", "#")
        } else {
            theme::g("░", ".")
        });
    }

    let remaining = r.max_secs.saturating_sub(r.elapsed_secs);
    let near_cap = r.max_secs > 0 && remaining <= RECORDING_CAP_WARN_SECS;
    let dot = theme::g("●", "*");
    let text = if near_cap {
        let sep = theme::g("·", "-");
        format!("{dot} REC {mins}:{secs:02} {bar} {sep} {remaining}s left")
    } else {
        format!("{dot} REC {mins}:{secs:02} {bar}")
    };
    Segment::new(text, if near_cap { Tone::Warn } else { Tone::Primary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_token_count_formats_unit_boundaries_and_rounds_millions() {
        assert_eq!(compact_token_count(0), "0");
        assert_eq!(compact_token_count(999), "999");
        assert_eq!(compact_token_count(1_000), "1k");
        assert_eq!(compact_token_count(999_999), "999k");
        assert_eq!(compact_token_count(1_000_000), "1.0m");
        assert_eq!(compact_token_count(1_250_000), "1.2m");
        assert_eq!(compact_token_count(12_345_678), "12.3m");
    }

    #[test]
    fn truncate_cells_keeps_whole_characters_within_the_display_budget() {
        for (input, max, expected) in [
            ("hello", 10, "hello"),
            ("hello", 3, "hel"),
            ("anything", 0, ""),
            ("日本語", 3, "日"),
            ("a日", 2, "a"),
            ("a🦀", 2, "a"),
            ("a🦀", 3, "a🦀"),
        ] {
            let clipped = truncate_cells(input, max);
            assert_eq!(clipped, expected, "input={input:?}, max={max}");
            assert!(clipped.width() <= max, "input={input:?}, max={max}");
        }
    }

    #[test]
    fn sanitize_maps_newline_and_tab_to_space_strips_controls_keeps_unicode() {
        // Newline and tab become spaces so the one-line row never wraps.
        assert_eq!(sanitize("a\nb\tc"), "a b c");
        // BEL/ESC and other control characters are stripped entirely.
        assert_eq!(sanitize("x\u{7}y\u{1b}z"), "xyz");
        // A lone carriage return is a control char, not a line break: dropped.
        assert_eq!(sanitize("a\rb"), "ab");
        // Printable non-ASCII text passes through untouched.
        assert_eq!(sanitize("héllo ☃"), "héllo ☃");
        // Empty input stays empty.
        assert_eq!(sanitize(""), "");
    }

    fn base() -> StatusData<'static> {
        StatusData {
            model: None,
            health: None,
            error: None,
            activity: None,
            tok_per_s: None,
            provider_footprint: None,
            git: None,
            recording: None,
        }
    }

    #[test]
    fn idle_healthy_state_shows_model_only() {
        let mut d = base();
        d.model = Some("claude-sonnet-5");
        let segs = segments(&d, 120);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "claude-sonnet-5");
        assert_eq!(segs[0].tone, Tone::Primary);
    }

    #[test]
    fn empty_state_renders_nothing() {
        assert!(segments(&base(), 120).is_empty());
    }

    #[test]
    fn authoritative_footprint_has_a_clear_processed_label() {
        let mut d = base();
        d.provider_footprint = Some(862);
        assert_eq!(segments(&d, 120)[0].text, "862 tokens processed");

        d.provider_footprint = Some(128_000);
        d.tok_per_s = Some(42.0);
        assert_eq!(segments(&d, 120)[0].text, "128k tokens processed, 42 tok/s");
    }

    #[test]
    fn health_daemon_outranks_sse_and_recovery_clears_own_source_only() {
        let mut h = Health::default();
        h.degrade(HealthSource::Sse, "stream reconnecting".into());
        h.degrade(HealthSource::Daemon, "daemon offline".into());
        assert_eq!(h.effective(), Some("daemon offline"));
        // Daemon recovers — the still-degraded stream must NOT be masked.
        h.recover(HealthSource::Daemon);
        assert_eq!(h.effective(), Some("stream reconnecting"));
        // Stream recovers — all healthy, nothing rendered.
        h.recover(HealthSource::Sse);
        assert_eq!(h.effective(), None);
        // What the daemon itself reports is behind both.
        h.degrade(HealthSource::Upkeep, "1 problem, /status".into());
        assert_eq!(h.effective(), Some("1 problem, /status"));
        h.degrade(HealthSource::Sse, "stream reconnecting".into());
        assert_eq!(h.effective(), Some("stream reconnecting"));
        h.recover(HealthSource::Sse);
        h.recover(HealthSource::Upkeep);
        assert_eq!(h.effective(), None);
    }

    #[test]
    fn recovery_of_one_source_never_touches_the_other() {
        let mut h = Health::default();
        h.degrade(HealthSource::Daemon, "daemon offline".into());
        h.recover(HealthSource::Sse); // unrelated recovery
        assert_eq!(h.effective(), Some("daemon offline"));
    }

    #[test]
    fn git_branch_always_renders_counts_stay_exceptional() {
        let clean = git::Status {
            is_repo: true,
            branch: "main".into(),
            dirty: 0,
            ahead: 0,
            behind: 0,
        };
        let seg = git_segment(&clean).expect("branch is identity — always renders in a repo");
        assert_eq!(seg.text, "main", "clean tree shows the bare branch");
        assert_eq!(
            seg.tone,
            Tone::Muted,
            "clean branch is muted, not a warning"
        );

        let dirty = git::Status {
            is_repo: true,
            branch: "feat/x".into(),
            dirty: 3,
            ahead: 2,
            behind: 1,
        };
        let seg = git_segment(&dirty).expect("exceptional git renders");
        assert_eq!(seg.text, "feat/x ~3 +2 -1");
        assert_eq!(seg.tone, Tone::Warn);

        let not_repo = git::Status {
            is_repo: false,
            branch: String::new(),
            dirty: 0,
            ahead: 0,
            behind: 0,
        };
        assert!(git_segment(&not_repo).is_none(), "no repo, no segment");
    }

    #[test]
    fn width_matrix_drops_by_rank_health_outlives_extras_model_survives() {
        let git = git::Status {
            is_repo: true,
            branch: "feat/x".into(),
            dirty: 3,
            ahead: 0,
            behind: 0,
        };
        let mut d = base();
        d.model = Some("claude-sonnet-5");
        d.health = Some("daemon offline");
        d.activity = Some("working");
        d.tok_per_s = Some(42.0);
        d.git = Some(&git);
        let texts =
            |w: usize| -> Vec<String> { segments(&d, w).iter().map(|s| s.text.clone()).collect() };
        // Wide: everything fits, LAYOUT order (branch beside the model).
        assert_eq!(
            texts(200),
            vec![
                "claude-sonnet-5",
                "feat/x ~3",
                "daemon offline",
                "working",
                "42 tok/s"
            ]
        );
        // Shrinking drops by RANK, not position: tok/s first…
        assert_eq!(
            texts(55),
            vec!["claude-sonnet-5", "feat/x ~3", "daemon offline", "working"]
        );
        // …then activity…
        assert_eq!(
            texts(45),
            vec!["claude-sonnet-5", "feat/x ~3", "daemon offline"]
        );
        // …then the branch — HEALTH outlives every optional segment even
        // though it renders to the branch's right.
        assert_eq!(texts(40), vec!["claude-sonnet-5", "daemon offline"]);
        // …then health, leaving identity…
        assert_eq!(texts(20), vec!["claude-sonnet-5"]);
        // …which survives alone, hard-clipped to the row.
        assert_eq!(texts(10), vec!["claude-so"]);
    }

    #[test]
    fn blank_error_is_not_a_segment() {
        let mut d = base();
        d.model = Some("m");
        d.error = Some("   ");
        assert_eq!(segments(&d, 120).len(), 1);
    }

    #[test]
    fn recording_segment_formats_timer_and_level_bar() {
        let dot = theme::g("●", "*");
        let full = theme::g("▓", "#");
        let empty = theme::g("░", ".");

        let mut d = base();
        d.recording = Some(RecordingStatus {
            elapsed_secs: 12,
            level: 0.5,
            max_secs: 300,
        });
        let segs = segments(&d, 120);
        assert_eq!(segs.len(), 1);
        assert_eq!(
            segs[0].text,
            format!("{dot} REC 0:12 {}{}", full.repeat(3), empty.repeat(3))
        );
        assert_eq!(segs[0].tone, Tone::Primary);

        d.recording = Some(RecordingStatus {
            elapsed_secs: 65,
            level: 1.5,
            max_secs: 300,
        });
        let segs = segments(&d, 120);
        assert_eq!(segs[0].text, format!("{dot} REC 1:05 {}", full.repeat(6)));
        assert_eq!(segs[0].tone, Tone::Primary);

        d.recording = Some(RecordingStatus {
            elapsed_secs: 0,
            level: f32::NAN,
            max_secs: 300,
        });
        let segs = segments(&d, 120);
        assert_eq!(segs[0].text, format!("{dot} REC 0:00 {}", empty.repeat(6)));
        assert_eq!(segs[0].tone, Tone::Primary);
    }

    #[test]
    fn recording_segment_warns_within_ten_seconds_of_cap() {
        let dot = theme::g("●", "*");
        let full = theme::g("▓", "#");
        let empty = theme::g("░", ".");
        let sep = theme::g("·", "-");

        // 11s left stays normal primary tone without countdown text.
        let mut d = base();
        d.recording = Some(RecordingStatus {
            elapsed_secs: 289,
            level: 0.5,
            max_secs: 300,
        });
        let seg = &segments(&d, 120)[0];
        assert_eq!(seg.tone, Tone::Primary);
        assert!(!seg.text.contains("left"), "{seg:?}");

        // Exactly 10s left enters Warn tone with countdown.
        d.recording = Some(RecordingStatus {
            elapsed_secs: 290,
            level: 0.5,
            max_secs: 300,
        });
        let seg = &segments(&d, 120)[0];
        assert_eq!(seg.tone, Tone::Warn);
        assert_eq!(
            seg.text,
            format!(
                "{dot} REC 4:50 {}{} {sep} 10s left",
                full.repeat(3),
                empty.repeat(3)
            )
        );

        // 8s left matches expected countdown format.
        d.recording = Some(RecordingStatus {
            elapsed_secs: 292,
            level: 0.5,
            max_secs: 300,
        });
        let seg = &segments(&d, 120)[0];
        assert_eq!(seg.tone, Tone::Warn);
        assert_eq!(
            seg.text,
            format!(
                "{dot} REC 4:52 {}{} {sep} 8s left",
                full.repeat(3),
                empty.repeat(3)
            )
        );

        // At or past cap clamps remaining at 0s left.
        d.recording = Some(RecordingStatus {
            elapsed_secs: 305,
            level: 0.0,
            max_secs: 300,
        });
        let seg = &segments(&d, 120)[0];
        assert_eq!(seg.tone, Tone::Warn);
        assert!(seg.text.ends_with("0s left"), "{seg:?}");
    }

    #[test]
    fn recording_segment_survives_narrow_widths_above_extras_while_model_wins() {
        let git = git::Status {
            is_repo: true,
            branch: "feat/voice".into(),
            dirty: 2,
            ahead: 0,
            behind: 0,
        };
        let mut d = base();
        d.model = Some("claude-sonnet-5");
        d.git = Some(&git);
        d.recording = Some(RecordingStatus {
            elapsed_secs: 12,
            level: 0.5,
            max_secs: 300,
        });
        d.activity = Some("working");
        d.tok_per_s = Some(42.0);

        let rec_text = recording_segment(d.recording.unwrap()).text;
        let texts =
            |w: usize| -> Vec<String> { segments(&d, w).iter().map(|s| s.text.clone()).collect() };

        // Wide: model · branch · recording · activity · tok/s.
        assert_eq!(
            texts(200),
            vec![
                "claude-sonnet-5",
                "feat/voice ~2",
                rec_text.as_str(),
                "working",
                "42 tok/s",
            ]
        );
        // Narrow enough to drop tok/s, activity, and branch — recording (rank 1) survives.
        let model_and_rec_w = "claude-sonnet-5".width() + SEP_W + rec_text.width() + 1;
        assert_eq!(
            texts(model_and_rec_w),
            vec!["claude-sonnet-5", rec_text.as_str()]
        );
        // Tighter still: recording drops, model (rank 0) survives alone.
        assert_eq!(texts(model_and_rec_w - 1), vec!["claude-sonnet-5"]);
    }
}
