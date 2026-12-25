//! Message-density derivation for the rooms timeline (daily-driver spec,
//! Slice 3 — @designer). Pure and presentation-agnostic: given adjacent
//! transcript entries, decide grouped rendering, conversation-gap headers,
//! compact system rows, and day separators.
//!
//! Consumed by the room timeline. Original transcript rows and durable audit
//! records remain unchanged. Class names map to the stylesheets:
//! `.rooms-workspace__msg--grouped`, `.rooms-workspace__day-separator`.

use crate::rooms::{RoomMessage, RoomMessageKind};

/// Same-author messages this close together (seconds) render grouped:
/// avatar/name once, tighter spacing. Slack/Discord convention: 5 minutes.
const GROUP_WINDOW_SECS: i64 = 300;

/// A silence longer than this (seconds) gets a timestamp header on the
/// next message: 15 minutes.
const GAP_HEADER_SECS: i64 = 900;

pub(crate) fn wire_time(ts: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    // Chrono also accepts a space here, outside the room wire format.
    if !matches!(ts.as_bytes().get(10), Some(b'T' | b't')) {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(ts).ok()
}

fn parse_iso_epoch(ts: &str) -> Option<i64> {
    Some(wire_time(ts)?.timestamp())
}

fn day_key(msg: &RoomMessage) -> Option<chrono::NaiveDate> {
    Some(viewer_time(&msg.created_at)?.date())
}

/// Offset in minutes east of UTC.
pub(crate) fn local_time_at_offset(
    instant: chrono::DateTime<chrono::FixedOffset>,
    minutes: i32,
) -> Option<chrono::NaiveDateTime> {
    instant
        .naive_utc()
        .checked_add_signed(chrono::TimeDelta::minutes(minutes.into()))
}

pub(crate) fn viewer_time(ts: &str) -> Option<chrono::NaiveDateTime> {
    let instant = wire_time(ts)?;
    // JS reports UTC minus local time. Ask at the message instant for DST.
    #[cfg(target_arch = "wasm32")]
    let minutes = -js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(
        instant.timestamp_millis() as f64
    ))
    .get_timezone_offset() as i32;
    #[cfg(not(target_arch = "wasm32"))]
    let minutes = 0;
    local_time_at_offset(instant, minutes)
}

// ── Density decisions ──────────────────────────────────────────────────────

/// Whether `cur` renders as a compact single-line system row (join/leave/
/// system) instead of a full message card.
pub(crate) fn is_compact_system_row(msg: &RoomMessage) -> bool {
    !matches!(msg.kind, RoomMessageKind::Message)
}

/// Audit projections may omit the agent name. Reject concatenated suffixes.
fn audit_agent<'a>(body: &'a str, label: &str) -> Option<&'a str> {
    let suffix = body.strip_prefix(label)?;
    if suffix.is_empty() {
        Some(suffix)
    } else {
        suffix.strip_prefix(' ')
    }
}

/// Routine daemon audit rows duplicate the conversation and work cards.
/// Keep failures and authority changes visible; filter presentation only.
pub(crate) fn is_convene_audit(msg: &RoomMessage) -> bool {
    matches!(msg.kind, RoomMessageKind::System)
        && (msg.body.starts_with("auto-convene: ")
            || [
                "[room agent bootstrap audit]",
                "[room agent admission audit]",
                "[room agent output audit]",
            ]
            .iter()
            .any(|label| audit_agent(&msg.body, label).is_some()))
}

/// The newest row that can add visible conversation content (including replies).
pub(crate) fn newest_conversation_seq(messages: &[RoomMessage]) -> Option<u64> {
    messages
        .iter()
        .rev()
        .find(|message| !is_convene_audit(message))
        .map(|message| message.seq)
}

/// Authority records are signals to re-read the daemon, never authority to
/// manufacture a binding state in the browser. Refusals also repair a stale
/// projection after a missed authority event or reconnect.
pub(crate) fn refreshes_agent_bindings(msg: &RoomMessage) -> bool {
    matches!(msg.kind, RoomMessageKind::System)
        && (audit_agent(&msg.body, "[room agent authority audit]").is_some()
            || audit_agent(&msg.body, "[room agent bootstrap audit]").is_some()
            || msg.body.starts_with("[room agent admission refused: "))
}

/// Translate the daemon's bounded system projection for the conversation.
/// The original message and durable audit remain unchanged.
pub(crate) fn conversation_body(msg: &RoomMessage) -> String {
    if !matches!(msg.kind, RoomMessageKind::System) {
        return msg.body.clone();
    }
    if let Some(agent) = audit_agent(&msg.body, "[room agent authority audit]") {
        return if agent.is_empty() {
            "Agent access updated.".into()
        } else {
            format!("Agent access updated · {agent}")
        };
    }
    if let Some(agent) = msg
        .body
        .strip_prefix("auto-convene failed for ")
        .and_then(|body| body.strip_suffix(": turn_failed"))
    {
        return format!("{agent} couldn't reply.");
    }
    if let Some((code, agent)) = msg
        .body
        .strip_prefix("[room agent admission refused: ")
        .and_then(|body| body.split_once(']'))
        .and_then(|(code, suffix)| {
            if suffix.is_empty() {
                Some((code, "The agent"))
            } else {
                suffix.strip_prefix(' ').map(|agent| (code, agent))
            }
        })
    {
        let reason = match code {
            "suspended" => "is paused in this room.",
            "revoked" => "no longer has access to this room.",
            "stale" => "needs its access reviewed before it can reply.",
            "workspace_unavailable" => "needs a project before it can reply.",
            "credential_slot_missing" => "needs a connection before it can reply.",
            "model_unavailable" => "has no model it may use here.",
            "binding_missing" => "is not approved to reply in this room yet.",
            "owner_ineligible" => "has no owner in this room who can speak for it.",
            "activation_policy_refused" => "is not set to answer this in this room.",
            "room_turn_capacity" => "could not reply because Ocean is busy. Ask again.",
            "room_memory_unavailable" => "could not open its memory of this room.",
            "agent_package_not_found" => "has no agent folder on this Ocean.",
            code if code.starts_with("agent_package_") => {
                "could not be loaded from its agent folder."
            }
            _ => return msg.body.clone(),
        };
        return format!("{agent} {reason}");
    }
    msg.body.clone()
}

/// Whether `cur` renders grouped under `prev` (avatar once, tight spacing):
/// both are real messages, same author identity, `cur` is 0..=5 minutes
/// after `prev`, and no day boundary sits between them. Unparseable or
/// out-of-order timestamps degrade to un-grouped — a wrong group is worse
/// than a missing one.
pub(crate) fn is_grouped(prev: &RoomMessage, cur: &RoomMessage) -> bool {
    if !matches!(prev.kind, RoomMessageKind::Message)
        || !matches!(cur.kind, RoomMessageKind::Message)
    {
        return false;
    }
    if prev.author_id != cur.author_id || prev.author_kind != cur.author_kind {
        return false;
    }
    match (
        parse_iso_epoch(&prev.created_at),
        parse_iso_epoch(&cur.created_at),
    ) {
        (Some(p), Some(c)) => {
            (0..=GROUP_WINDOW_SECS).contains(&(c - p)) && day_key(prev) == day_key(cur)
        }
        _ => false,
    }
}

/// Whether the silence before `cur` warrants a timestamp header
/// (> 15 minutes since `prev`). Unparseable timestamps: no header.
pub(crate) fn needs_gap_header(prev: &RoomMessage, cur: &RoomMessage) -> bool {
    match (
        parse_iso_epoch(&prev.created_at),
        parse_iso_epoch(&cur.created_at),
    ) {
        (Some(p), Some(c)) => c - p > GAP_HEADER_SECS,
        _ => false,
    }
}

/// Day-separator label to render before `cur`: its `YYYY-MM-DD` when it
/// opens the transcript or lands on a different day than `prev`.
/// (Humanizing "Today"/"Yesterday" is presentational and needs a client
/// clock — the adopting view layers that on top.)
pub(crate) fn day_separator_label(prev: Option<&RoomMessage>, cur: &RoomMessage) -> Option<String> {
    let cur_day = day_key(cur)?;
    match prev {
        None => Some(cur_day.to_string()),
        Some(p) => (day_key(p) != Some(cur_day)).then(|| cur_day.to_string()),
    }
}

/// Humanize a `YYYY-MM-DD` separator label against the client's current
/// day key: "Today", "Yesterday", or the date itself. Pure — the caller
/// supplies `today` (client clock is a view concern), so this stays
/// deterministic under test.
pub(crate) fn humanize_day_label(day: &str, today: &str) -> String {
    if day == today {
        return "Today".to_string();
    }
    match (
        parse_iso_epoch(&format!("{day}T00:00:00Z")),
        parse_iso_epoch(&format!("{today}T00:00:00Z")),
    ) {
        (Some(d), Some(t)) if t - d == 86_400 => "Yesterday".to_string(),
        _ => day.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rooms::RoomParticipantKind;

    fn msg(seq: u64, author: &str, kind: RoomMessageKind, ts: &str) -> RoomMessage {
        RoomMessage {
            seq,
            author_id: author.to_string(),
            author_kind: RoomParticipantKind::Human,
            kind,
            body: "b".to_string(),
            created_at: ts.to_string(),
            thread_parent_seq: None,
            federated: None,
        }
    }

    fn m(seq: u64, author: &str, ts: &str) -> RoomMessage {
        msg(seq, author, RoomMessageKind::Message, ts)
    }

    #[test]
    fn convene_audit_rows_are_recognized_but_failures_are_not() {
        let mut audit = msg(1, "system", RoomMessageKind::System, "2026-07-29T12:00:00Z");
        audit.body = "auto-convene: helper (on_mention: @helper mentioned)".into();
        assert!(is_convene_audit(&audit));
        audit.body = "auto-convene failed for helper: boom".into();
        assert!(!is_convene_audit(&audit));
        let mut chat = m(2, "ada", "2026-07-29T12:00:00Z");
        chat.body = "auto-convene: quoted".into();
        assert!(!is_convene_audit(&chat));
    }

    #[test]
    fn routine_audits_without_agent_names_hide_only_exact_system_labels() {
        let mut audit = msg(1, "system", RoomMessageKind::System, "2026-10-19T18:32:00Z");
        for label in [
            "[room agent bootstrap audit]",
            "[room agent admission audit]",
            "[room agent output audit]",
        ] {
            audit.kind = RoomMessageKind::System;
            audit.body = label.into();
            assert!(is_convene_audit(&audit));
            audit.body = format!("{label}unexpected");
            assert!(!is_convene_audit(&audit));
            audit.kind = RoomMessageKind::Message;
            audit.body = label.into();
            assert!(!is_convene_audit(&audit));
        }
    }

    #[test]
    fn anonymous_access_events_refresh_bindings_and_keep_readable_notices() {
        let mut audit = msg(1, "system", RoomMessageKind::System, "2026-10-19T18:32:00Z");
        for label in [
            "[room agent authority audit]",
            "[room agent bootstrap audit]",
        ] {
            for body in [label.to_string(), format!("{label} kobe")] {
                audit.body = body;
                assert!(refreshes_agent_bindings(&audit));
                audit.kind = RoomMessageKind::Message;
                assert!(!refreshes_agent_bindings(&audit));
                assert_eq!(conversation_body(&audit), audit.body);
                audit.kind = RoomMessageKind::System;
            }
            audit.body = format!("{label}unexpected");
            assert!(!refreshes_agent_bindings(&audit));
        }
        audit.body = "[room agent authority audit]".into();
        assert_eq!(conversation_body(&audit), "Agent access updated.");
        audit.body = "[room agent admission refused: suspended]".into();
        assert!(refreshes_agent_bindings(&audit));
        assert_eq!(
            conversation_body(&audit),
            "The agent is paused in this room."
        );
        for body in [
            "[room agent admission refused: future_code]",
            "[room agent admission refused: future_code] kobe",
        ] {
            audit.body = body.into();
            assert!(refreshes_agent_bindings(&audit));
            assert_eq!(conversation_body(&audit), audit.body);
        }
    }

    #[test]
    fn routine_audits_hide_but_refusals_and_access_changes_remain() {
        let mut audit = msg(1, "system", RoomMessageKind::System, "2026-10-19T18:32:00Z");
        for body in [
            "[room agent bootstrap audit] kobe",
            "[room agent admission audit] kobe",
            "[room agent output audit] kobe",
        ] {
            audit.body = body.into();
            assert!(is_convene_audit(&audit));
        }
        audit.body = "[room agent admission refused: suspended] kobe".into();
        assert!(!is_convene_audit(&audit));
        assert!(refreshes_agent_bindings(&audit));
        assert_eq!(conversation_body(&audit), "kobe is paused in this room.");
        audit.body = "[room agent admission refused: agent_package_not_found] kobe".into();
        assert_eq!(
            conversation_body(&audit),
            "kobe has no agent folder on this Ocean."
        );
        audit.body = "[room agent admission refused: agent_package_unavailable] kobe".into();
        assert_eq!(
            conversation_body(&audit),
            "kobe could not be loaded from its agent folder."
        );
        audit.body = "[room agent authority audit] kobe".into();
        assert!(!is_convene_audit(&audit));
        assert!(refreshes_agent_bindings(&audit));
        assert_eq!(conversation_body(&audit), "Agent access updated · kobe");
        audit.body = "auto-convene failed for kobe: turn_failed".into();
        assert!(!is_convene_audit(&audit));
        assert_eq!(conversation_body(&audit), "kobe couldn't reply.");
        audit.body = "auto-convene failed for kobe: unknown_error".into();
        assert_eq!(conversation_body(&audit), audit.body);
        audit.kind = RoomMessageKind::Message;
        assert!(!refreshes_agent_bindings(&audit));
        assert_eq!(conversation_body(&audit), audit.body);
        audit.body = "[room agent output audit] quoted".into();
        assert!(!is_convene_audit(&audit));
    }

    #[test]
    fn parse_iso_epoch_handles_day_and_bad_input() {
        assert_eq!(parse_iso_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_epoch("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(
            parse_iso_epoch("2026-07-29T12:00:00.123Z"),
            parse_iso_epoch("2026-07-29T12:00:00Z")
        );
        assert_eq!(parse_iso_epoch("garbage"), None);
        assert_eq!(parse_iso_epoch("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_iso_epoch(""), None);
    }

    #[test]
    fn wire_time_accepts_wire_separators_and_preserves_offset() {
        let utc = wire_time("2026-12-16T10:00:00Z").unwrap();
        assert_eq!(wire_time("2026-12-16t10:00:00Z"), Some(utc));

        let offset = wire_time("2026-12-16T10:00:00+05:30").unwrap();
        assert_eq!(offset.offset().local_minus_utc(), 5 * 3600 + 30 * 60);
        assert_eq!(offset.naive_local(), utc.naive_utc());
    }

    #[test]
    fn wire_time_rejects_space_separator_short_input_and_garbage() {
        assert_eq!(wire_time("2026-12-16 10:00:00Z"), None);
        assert_eq!(wire_time("2026-12-16"), None);
        assert_eq!(wire_time("2026-12-16Tgarbage"), None);
        assert_eq!(wire_time("not a timestamp at all"), None);
    }

    #[test]
    fn viewer_time_uses_utc_on_native() {
        assert_eq!(
            viewer_time("2026-01-01T23:30:00Z"),
            Some("2026-01-01T23:30:00".parse().unwrap())
        );
        assert_eq!(
            viewer_time("2026-01-01T23:30:00-05:00"),
            Some("2026-01-02T04:30:00".parse().unwrap())
        );
    }

    #[test]
    fn viewer_time_rejects_invalid_wire_timestamps() {
        for timestamp in ["2026-01-01 23:30:00Z", "2026-01-01", "garbage"] {
            assert_eq!(viewer_time(timestamp), None, "{timestamp}");
        }
    }

    #[test]
    fn local_time_at_offset_shifts_utc_and_crosses_midnight() {
        for (input, minutes, expected) in [
            ("2026-12-16T10:00:00Z", 0, "2026-12-16T10:00:00"),
            ("2026-12-16T10:00:00Z", 330, "2026-12-16T15:30:00"),
            ("2026-12-16T10:00:00Z", -300, "2026-12-16T05:00:00"),
            ("2026-12-16T02:00:00Z", -300, "2026-12-15T21:00:00"),
            ("2026-12-16T22:00:00Z", 330, "2026-12-17T03:30:00"),
            ("2026-12-16T10:00:00+02:00", 330, "2026-12-16T13:30:00"),
        ] {
            let instant = chrono::DateTime::parse_from_rfc3339(input).unwrap();
            assert_eq!(
                local_time_at_offset(instant, minutes),
                Some(expected.parse::<chrono::NaiveDateTime>().unwrap()),
                "{input} at {minutes} minutes east of UTC",
            );
        }
    }

    #[test]
    fn local_time_at_offset_returns_none_on_overflow() {
        let instant = chrono::NaiveDateTime::MAX.and_utc().fixed_offset();
        assert_eq!(local_time_at_offset(instant, 1), None);
    }

    #[test]
    fn groups_same_author_within_five_minutes() {
        let a = m(1, "u1", "2026-07-29T12:00:00Z");
        let b = m(2, "u1", "2026-07-29T12:05:00Z"); // exactly 300s: inclusive
        let c = m(3, "u1", "2026-07-29T12:05:01Z"); // 301s: full row
        assert!(is_grouped(&a, &b));
        assert!(!is_grouped(&a, &c));
    }

    #[test]
    fn never_groups_across_author_kind_or_disorder() {
        let a = m(1, "u1", "2026-07-29T12:00:00Z");
        assert!(!is_grouped(&a, &m(2, "u2", "2026-07-29T12:00:30Z")));
        assert!(!is_grouped(&a, &m(2, "u1", "2026-07-29T11:59:59Z"))); // out of order
        assert!(!is_grouped(
            &a,
            &msg(
                2,
                "u1",
                RoomMessageKind::ParticipantJoined,
                "2026-07-29T12:00:30Z"
            ),
        ));
        assert!(!is_grouped(&a, &m(2, "u1", "not-a-time")));
    }

    #[test]
    fn never_groups_across_midnight_even_within_window() {
        let a = m(1, "u1", "2026-07-29T23:58:00Z");
        let b = m(2, "u1", "2026-07-30T00:01:00Z"); // 180s but new day
        assert!(!is_grouped(&a, &b));
    }

    #[test]
    fn gap_header_after_fifteen_minutes_of_silence() {
        let a = m(1, "u1", "2026-07-29T12:00:00Z");
        assert!(!needs_gap_header(&a, &m(2, "u2", "2026-07-29T12:15:00Z"))); // exactly 900s: no
        assert!(needs_gap_header(&a, &m(2, "u2", "2026-07-29T12:15:01Z")));
        assert!(!needs_gap_header(&a, &m(2, "u2", "bad")));
    }

    #[test]
    fn day_separator_opens_transcript_and_marks_day_changes() {
        let a = m(1, "u1", "2026-07-29T23:00:00Z");
        let b = m(2, "u1", "2026-07-30T01:00:00Z");
        assert_eq!(
            day_separator_label(None, &a),
            Some("2026-07-29".to_string())
        );
        assert_eq!(
            day_separator_label(Some(&a), &b),
            Some("2026-07-30".to_string())
        );
        assert_eq!(
            day_separator_label(Some(&a), &m(3, "x", "2026-07-29T23:59:00Z")),
            None
        );
        assert_eq!(day_separator_label(Some(&a), &m(3, "x", "bad")), None);
    }

    #[test]
    fn system_rows_are_compact() {
        assert!(is_compact_system_row(&msg(
            1,
            "u",
            RoomMessageKind::ParticipantJoined,
            "t"
        )));
        assert!(is_compact_system_row(&msg(
            1,
            "u",
            RoomMessageKind::System,
            "t"
        )));
        assert!(!is_compact_system_row(&m(1, "u", "t")));
    }

    #[test]
    fn humanized_day_labels_today_yesterday_else_date() {
        assert_eq!(humanize_day_label("2026-07-29", "2026-07-29"), "Today");
        assert_eq!(humanize_day_label("2026-07-28", "2026-07-29"), "Yesterday");
        // month boundary yesterday
        assert_eq!(humanize_day_label("2026-06-30", "2026-07-01"), "Yesterday");
        assert_eq!(humanize_day_label("2026-07-20", "2026-07-29"), "2026-07-20");
        // future or garbage: plain date, never a wrong "Yesterday"
        assert_eq!(humanize_day_label("2026-07-30", "2026-07-29"), "2026-07-30");
        assert_eq!(humanize_day_label("bad", "2026-07-29"), "bad");
    }
}
