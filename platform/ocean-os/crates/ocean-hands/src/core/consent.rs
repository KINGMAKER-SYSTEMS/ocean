//! Consent before the first frame, from Freefall's `clients/core/consent.rs`:
//! the user sees who receives the screen and says yes before anything is
//! captured. The answer is kept per set of recipients in the caller's file, so
//! a new recipient (another model) asks again. Everything staying on this
//! computer still needs the first yes.
//!
//! Stricter than the source: only a clear yes counts, there is no switch that
//! answers for the user, and the caller must supply the question's window.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Shows the question. `Some(true)` is a yes; `None` when no one can answer.
pub type Ask = Box<dyn FnMut(&str) -> Option<bool> + Send>;

/// Names the recipients and asks for a yes, once per recipient set.
pub struct Gate {
    /// Where the accepted set is kept. None: nothing is remembered.
    path: Option<PathBuf>,
    ask: Ask,
}

impl Gate {
    pub fn new(path: Option<PathBuf>, ask: Ask) -> Self {
        Gate { path, ask }
    }

    /// The recipients accepted so far; None before the first yes, or when the
    /// file cannot be read (then it asks again).
    fn accepted(&self) -> Option<BTreeSet<String>> {
        let text = std::fs::read_to_string(self.path.as_ref()?).ok()?;
        let stored: Value = serde_json::from_str(&text).ok()?;
        let names = stored.get("accepted")?.as_array()?;
        names.iter().map(|n| n.as_str().map(String::from)).collect()
    }

    fn remember(&self, accepted: &BTreeSet<String>) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let failed = |e: std::io::Error| format!("cannot keep the consent in {}: {e}", path.display());
        if let Some(dir) = path.parent() {
            create_private_dir(dir).map_err(failed)?;
        }
        std::fs::write(path, json!({ "accepted": accepted }).to_string()).map_err(failed)
    }

    /// Ok once the user accepted every name in `recipients` (now or on an
    /// earlier run); an error, and no frame, otherwise.
    pub fn check(&mut self, recipients: &[String]) -> Result<(), String> {
        let before = self.accepted();
        let new: Vec<&str> = recipients
            .iter()
            .filter(|r| !before.as_ref().is_some_and(|a| a.contains(*r)))
            .map(String::as_str)
            .collect();
        if before.is_some() && new.is_empty() {
            return Ok(());
        }
        let whom = if recipients.is_empty() {
            "a model on this computer; no hosted service gets it".to_string()
        } else {
            recipients.join(", ")
        };
        let changed = if before.is_some() {
            format!(" New since you last accepted: {}.", new.join(", "))
        } else {
            String::new()
        };
        let question = format!(
            "Ocean will send your screen, the text it types and the text of the app it uses to {whom}.{changed} \
             Nothing is sent before you accept. Allow this?"
        );
        match (self.ask)(&question) {
            Some(true) => {}
            Some(false) => return Err("no screen sent: you did not accept".into()),
            None => return Err("no screen sent: it needs your yes first, and no one could answer".into()),
        }
        let mut accepted = before.unwrap_or_default();
        accepted.extend(recipients.iter().cloned());
        self.remember(&accepted)
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A gate that always answers `answer` and records each question.
    fn gate(path: &Path, answer: Option<bool>) -> (Gate, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let ask = Box::new(move |q: &str| {
            log.lock().unwrap().push(q.to_string());
            answer
        });
        (Gate::new(Some(path.to_path_buf()), ask), asked)
    }

    #[test]
    fn asks_once_per_recipient_and_only_a_yes_counts() {
        let dir = std::env::temp_dir().join(format!("ocean-hands-consent-{}", std::process::id()));
        let path = dir.join("consent.json");
        let _ = std::fs::remove_file(&path);

        for no in [None, Some(false)] {
            let (mut g, asked) = gate(&path, no);
            assert!(g.check(&names(&["OpenAI"])).unwrap_err().starts_with("no screen sent"));
            assert!(asked.lock().unwrap()[0].contains("OpenAI"));
            assert!(!path.exists(), "a no is never remembered as a yes");
        }
        let (mut g, asked) = gate(&path, Some(true));
        g.check(&names(&["OpenAI"])).unwrap();
        g.check(&names(&["OpenAI"])).unwrap();
        assert_eq!(asked.lock().unwrap().len(), 1, "remembered");

        // A new recipient asks again and is named; a no keeps it out.
        let (mut g, asked) = gate(&path, Some(false));
        g.check(&names(&["OpenAI"])).unwrap();
        g.check(&names(&["OpenAI", "Google"])).unwrap_err();
        assert!(asked.lock().unwrap()[0].contains("New since you last accepted: Google."));

        // A file it cannot read counts as no consent.
        std::fs::write(&path, "{").unwrap();
        g.check(&names(&["OpenAI"])).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_dir(&dir);
    }
}
