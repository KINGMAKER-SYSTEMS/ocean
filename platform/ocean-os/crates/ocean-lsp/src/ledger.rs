//! Diagnostics ledger: dedupe so the model only sees NEW problems.
//!
//! Ported from oh-my-pi's `DiagnosticsLedger`. A diagnostic's *identity* is its
//! message with any leading `path:line:col`-style location prefix stripped —
//! line numbers shift as edits land, but the message text is stable. `reduce()`
//! returns only diagnostics not previously seen for that file and records them.
//! Net effect: after an edit, the model reads the problems the edit introduced,
//! not the file's whole pre-existing backlog again and again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::client::Diagnostic;

#[derive(Default)]
pub struct DiagnosticsLedger {
    seen: HashMap<PathBuf, HashSet<String>>,
}

impl DiagnosticsLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Identity of a diagnostic: severity + message with location prefixes
    /// stripped, so a line shift does not make an old problem look new.
    fn identity(d: &Diagnostic) -> String {
        let msg = strip_location_prefix(&d.message);
        format!("{}:{}", d.severity, msg)
    }

    /// Return only the diagnostics for `path` not seen before, recording them.
    pub fn reduce(&mut self, path: &Path, diags: &[Diagnostic]) -> Vec<Diagnostic> {
        let seen = self.seen.entry(path.to_path_buf()).or_default();
        diags
            .iter()
            .filter(|d| seen.insert(Self::identity(d)))
            .cloned()
            .collect()
    }

    /// Return those of `diags` that `path` did not have at the last call, and remember
    /// only `diags`. So a problem that went away and came back is new again.
    pub fn replace(&mut self, path: &Path, diags: &[Diagnostic]) -> Vec<Diagnostic> {
        let new = self.reduce(path, diags);
        self.reset(path);
        self.reduce(path, diags);
        new
    }

    /// Forget a file (e.g. the model asked for the full picture via a fresh
    /// `diagnostics` action).
    pub fn reset(&mut self, path: &Path) {
        self.seen.remove(path);
    }
}

/// Strip a leading `path:12:34:` / `12:34:` location prefix from a message.
fn strip_location_prefix(msg: &str) -> &str {
    // Find a prefix of the form `<non-space>*:<digits>(:<digits>)?:` and cut it.
    let bytes = msg.as_bytes();
    let mut idx = 0;
    let mut colon_groups = 0;
    let mut saw_digit_group = false;
    let mut last_cut = 0;
    while idx < bytes.len() && idx < 256 {
        let b = bytes[idx];
        if b == b' ' && colon_groups == 0 {
            break; // spaces before any colon → not a location prefix
        }
        if b == b':' {
            colon_groups += 1;
            // Check whether the NEXT group is digits.
            let rest = &msg[idx + 1..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                saw_digit_group = true;
                last_cut = idx + 1 + digits.len();
            }
        }
        idx += 1;
    }
    if saw_digit_group && last_cut < msg.len() && msg[last_cut..].starts_with(':') {
        msg[last_cut + 1..].trim_start()
    } else {
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(line: u32, msg: &str) -> Diagnostic {
        diag_with(line, "error", msg)
    }

    fn diag_with(line: u32, severity: &'static str, msg: &str) -> Diagnostic {
        Diagnostic {
            line,
            severity,
            message: msg.into(),
            raw: serde_json::Value::Null,
        }
    }

    #[test]
    fn reduce_reports_each_problem_once() {
        let mut ledger = DiagnosticsLedger::new();
        let path = Path::new("/w/src/main.rs");
        let first = ledger.reduce(path, &[diag(3, "cannot find value `x`")]);
        assert_eq!(first.len(), 1);
        // Same message again (even at a shifted line) → suppressed.
        let again = ledger.reduce(path, &[diag(7, "cannot find value `x`")]);
        assert!(again.is_empty(), "shifted duplicate must be suppressed");
        // A genuinely new problem still surfaces.
        let fresh = ledger.reduce(path, &[diag(9, "mismatched types")]);
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn replace_reports_what_was_not_there_the_last_time() {
        let mut ledger = DiagnosticsLedger::new();
        let path = Path::new("/w/src/main.rs");
        let (old, new) = (diag(3, "old"), diag(4, "new"));
        ledger.replace(path, std::slice::from_ref(&old));
        let found = ledger.replace(path, &[old.clone(), new.clone()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].message, "new");
        assert!(ledger.replace(path, &[new.clone(), old.clone()]).is_empty());
        // It went away and came back.
        assert!(ledger.replace(path, &[old]).is_empty());
        assert_eq!(ledger.replace(path, &[new]).len(), 1);
    }

    #[test]
    fn location_prefixes_are_stripped_from_identity() {
        assert_eq!(
            strip_location_prefix("src/main.rs:3:10: unused variable"),
            "unused variable"
        );
        assert_eq!(strip_location_prefix("plain message"), "plain message");
        assert_eq!(
            strip_location_prefix("expected `:` after field"),
            "expected `:` after field",
            "colons inside a normal message must not be treated as a location"
        );
    }

    #[test]
    fn reset_resurfaces_diagnostics_for_that_path_only() {
        let mut ledger = DiagnosticsLedger::new();
        let a = Path::new("/w/a.rs");
        let b = Path::new("/w/b.rs");
        assert_eq!(
            ledger.reduce(a, &[diag(3, "cannot find value `x`")]).len(),
            1
        );
        assert_eq!(ledger.reduce(b, &[diag(1, "mismatched types")]).len(), 1);
        // Both files are now fully seen; repeats are suppressed.
        assert!(ledger
            .reduce(a, &[diag(3, "cannot find value `x`")])
            .is_empty());
        assert!(ledger.reduce(b, &[diag(1, "mismatched types")]).is_empty());
        // After reset(A), A's diagnostic resurfaces but B stays suppressed.
        ledger.reset(a);
        assert_eq!(
            ledger.reduce(a, &[diag(3, "cannot find value `x`")]).len(),
            1,
            "reset(A) must forget A's history"
        );
        assert!(
            ledger.reduce(b, &[diag(1, "mismatched types")]).is_empty(),
            "reset(A) must not clear path B"
        );
    }

    #[test]
    fn same_message_on_another_file_is_new() {
        let mut ledger = DiagnosticsLedger::new();
        let a = Path::new("/w/a.rs");
        let b = Path::new("/w/b.rs");
        assert_eq!(ledger.reduce(a, &[diag(3, "unused variable")]).len(), 1);
        let on_b = ledger.reduce(b, &[diag(3, "unused variable")]);
        assert_eq!(on_b.len(), 1, "per-path ledgers must be independent");
    }

    #[test]
    fn severity_distinguishes_identity() {
        let mut ledger = DiagnosticsLedger::new();
        let path = Path::new("/w/main.rs");
        assert_eq!(
            ledger
                .reduce(path, &[diag_with(3, "error", "unused variable")])
                .len(),
            1
        );
        let warned = ledger.reduce(path, &[diag_with(3, "warning", "unused variable")]);
        assert_eq!(
            warned.len(),
            1,
            "same message at a different severity is a new problem"
        );
        assert!(ledger
            .reduce(path, &[diag_with(4, "warning", "unused variable")])
            .is_empty());
    }

    #[test]
    fn duplicates_within_one_reduce_collapse() {
        let mut ledger = DiagnosticsLedger::new();
        let path = Path::new("/w/main.rs");
        let out = ledger.reduce(
            path,
            &[diag(3, "unused variable"), diag(3, "unused variable")],
        );
        assert_eq!(out.len(), 1, "identical diagnostics in one call collapse");
        assert!(ledger
            .reduce(path, &[diag(3, "unused variable")])
            .is_empty());
    }

    #[test]
    fn shifted_location_prefix_counts_as_one() {
        let mut ledger = DiagnosticsLedger::new();
        let path = Path::new("/w/main.rs");
        let first = ledger.reduce(path, &[diag(3, "src/main.rs:3:10: unused variable")]);
        assert_eq!(first.len(), 1);
        let shifted = ledger.reduce(path, &[diag(9, "src/main.rs:9:2: unused variable")]);
        assert!(
            shifted.is_empty(),
            "only the line:col prefix differs → the same problem"
        );
    }
}
