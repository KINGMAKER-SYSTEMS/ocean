use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::fs;

use crate::progress::ToolProgress;
use crate::tools::path::resolve_against_cwd;
use crate::tools::resource_uri::refuse_mutation;
use crate::types::{AgentTool, AgentToolResult, ToolExecutionResult};

pub struct EditTool {
    cwd: Option<PathBuf>,
}

impl Default for EditTool {
    fn default() -> Self {
        Self::new()
    }
}

impl EditTool {
    pub fn new() -> Self {
        Self { cwd: None }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self { cwd: Some(cwd) }
    }
}

#[async_trait]
impl AgentTool for EditTool {
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "edit"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Replace one occurrence (or all, with replace_all) of old_string with new_string in the file at path."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean", "default": false}
            },
            "required": ["path", "old_string", "new_string"]
        })
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.execute_reporting(id, args, ToolProgress::default())
            .await
            .map(ToolExecutionResult::into_result)
    }
    async fn execute_reporting(
        &self,
        _id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing 'path'")?;
        let old_s = args
            .get("old_string")
            .and_then(|v| v.as_str())
            .ok_or("missing 'old_string'")?;
        let new_s = args
            .get("new_string")
            .and_then(|v| v.as_str())
            .ok_or("missing 'new_string'")?;
        let replace_all = args
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Degenerate no-op: identical strings can never change the file. Reject
        // up front so a model looping on a changeless edit gets an actionable
        // error instead of an "edited" success that alters nothing.
        if old_s == new_s {
            return Err(format!(
                "old_string and new_string are identical — this edit changes nothing in {path}. \
                 Re-read the file if you expected different content."
            ));
        }

        // A resource URI is never an edit target (RS01).
        refuse_mutation(path, "edit")?;
        let display_path = path.to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), path);

        let text = fs::read_to_string(&path)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    format!("read {display_path}: {e} {}", looked_for(&path))
                }
                _ => format!("read {display_path}: {e}"),
            })?;
        let count = text.matches(old_s).count();
        if count == 0 {
            return Err(format!(
                "old_string not found in {display_path}\n{}",
                explain_missing(&text, old_s, new_s)
            ));
        }
        if count > 1 && !replace_all {
            return Err(format!(
                "old_string occurs {count} times in {display_path}; pass replace_all=true or expand the match\n{}",
                match_lines(&text, old_s, count)
            ));
        }
        let updated = if replace_all {
            text.replace(old_s, new_s)
        } else {
            text.replacen(old_s, new_s, 1)
        };
        fs::write(&path, updated)
            .await
            .map_err(|e| format!("write {display_path}: {e}"))?;
        progress.wrote(&path);
        let n = if replace_all { count } else { 1 };
        let result = AgentToolResult::text(format!("edited {display_path}: {n} replacement(s)"));
        Ok(ToolExecutionResult::plain(result))
    }
}

/// A line more frequent than this says nothing about where an edit belongs.
const COMMON_LINE: usize = 200;
/// Lines an edit may have gained or lost since `old_string` was read.
const MAX_SHIFT: isize = 3;
const CONTEXT_LINES: usize = 2;
/// A long context line must not take the room of the lines to match.
const CONTEXT_BYTES: usize = 200;
const SHOWN_LINES: usize = 40;
const SHOWN_BYTES: usize = 4_000;
const LISTED_MATCHES: usize = 10;
const SPARE_NEWLINE: &str =
    " old_string ends with a newline that the file does not have there; leave it out.";

fn looked_for(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("(looked for {})", path.display())
}

/// The 1-based line that holds byte `at`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// Where an ambiguous `old_string` starts.
fn match_lines(text: &str, old: &str, count: usize) -> String {
    let mut lines: Vec<usize> = text
        .match_indices(old)
        .take(LISTED_MATCHES)
        .map(|(at, _)| line_of(text, at))
        .collect();
    lines.dedup();
    let lines: Vec<String> = lines.iter().map(usize::to_string).collect();
    let which = if count > LISTED_MATCHES {
        "The first 10 matches"
    } else {
        "Matches"
    };
    format!("{which} start at line(s) {}.", lines.join(", "))
}

/// What to tell the model when `old` is not in `text`: whether the edit looks
/// applied already, and the lines `old` was probably meant to match. Nothing
/// here is ever applied. The same input gives the same text, because the repeat
/// guard compares results.
fn explain_missing(text: &str, old: &str, new: &str) -> String {
    let mut out = String::new();
    let windows = new.replace("\r\n", "\n").replace('\n', "\r\n");
    let applied = text.find(new).or_else(|| text.find(&windows));
    if let Some(at) = applied.filter(|_| !new.trim().is_empty()) {
        out.push_str(&format!(
            "new_string is already in the file at line {}; this edit may already be applied.\n",
            line_of(text, at)
        ));
    }
    out.push_str(&other_line_ends(text, old).unwrap_or_else(|| closest_place(text, old)));
    out
}

/// What to say when only the line ends keep `old` from matching.
fn other_line_ends(text: &str, old: &str) -> Option<String> {
    let (plain, wanted) = (text.replace("\r\n", "\n"), old.replace("\r\n", "\n"));
    let (at, spare) = match plain.find(&wanted) {
        Some(at) => (at, ""),
        // The last line of a file can lack the newline `old` ends with.
        None => {
            let wanted = wanted.strip_suffix('\n').filter(|w| !w.is_empty())?;
            (plain.strip_suffix(wanted)?.len(), SPARE_NEWLINE)
        }
    };
    let first = line_of(&plain, at);
    let lines: Vec<&str> = text
        .split_inclusive('\n')
        .skip(first - 1)
        .take(old.lines().count())
        .collect();
    Some(format!(
        "old_string is at line {first}, but its line ends differ.{}{spare}",
        line_end_advice(old, &lines)
    ))
}

/// The lines of `text` that `old` resembles most, compared line by line without
/// their indentation.
fn closest_place(text: &str, old_string: &str) -> String {
    let file: Vec<&str> = text.lines().collect();
    let with_ends: Vec<&str> = text.split_inclusive('\n').collect();
    let old: Vec<&str> = old_string.lines().map(str::trim).collect();
    let mut places: HashMap<&str, Vec<usize>> = old.iter().map(|line| (*line, vec![])).collect();
    for (at, line) in file.iter().enumerate() {
        if let Some(found) = places.get_mut(line.trim()) {
            found.push(at);
        }
    }

    // Each line votes for the start its place in the file implies, and for the
    // starts up to MAX_SHIFT lines away, once per start.
    let mut votes: HashMap<isize, (usize, usize)> = HashMap::new();
    for (position, line) in old.iter().enumerate() {
        let found = &places[line];
        if line.chars().count() <= 3 || found.len() > COMMON_LINE {
            continue;
        }
        let mut next = isize::MIN;
        for at in found {
            let start = *at as isize - position as isize;
            for near in next.max(start - MAX_SHIFT)..=start + MAX_SHIFT {
                votes.entry(near).or_default().0 += 1;
            }
            next = start + MAX_SHIFT + 1;
            votes.entry(start).or_default().1 += 1;
        }
    }
    // Most lines first, then most lines without a shift, then the earliest.
    let Some((&start, _)) = votes
        .iter()
        .max_by_key(|(start, (near, exact))| (*near, *exact, Reverse(**start)))
    else {
        return if places
            .iter()
            .any(|(line, found)| !line.is_empty() && !found.is_empty())
        {
            "The lines of old_string are too short or too common to place. Read the file again before editing."
        } else {
            "No line of old_string is in the file. Read it again before editing."
        }
        .into();
    };

    let mut first = start.max(0);
    let mut last = (start + old.len() as isize).min(file.len() as isize) - 1;
    let mut matched = HashSet::new();
    for (position, line) in old.iter().enumerate() {
        let expected = start + position as isize;
        let found = (0..=MAX_SHIFT)
            .flat_map(|shift| [expected + shift, expected - shift])
            .filter(|at| !matched.contains(at))
            .find(|&at| file.get(at as usize).is_some_and(|l| l.trim() == *line));
        if let Some(at) = found {
            matched.insert(at);
            first = first.min(at);
            last = last.max(at);
        }
    }
    let (first, last) = (first as usize, last as usize);

    let (shown, can_copy) = numbered(&file, first, last, &matched);
    let mut out = format!(
        "Closest place, lines {}-{} ({} of {} lines match):\n{shown}",
        first + 1,
        last + 1,
        matched.len(),
        old.len(),
    );
    if can_copy {
        out.push_str("Copy old_string exactly from these lines.");
        out.push_str(line_end_advice(old_string, &with_ends[first..=last]));
        if old_string.ends_with('\n') && !with_ends[last].ends_with('\n') {
            out.push_str(SPARE_NEWLINE);
        }
    } else {
        out.truncate(out.trim_end().len());
    }
    out
}

/// `file[first..=last]` and its context as the `read` tool prints it, within the
/// display limits, and whether that shows any of the `matched` lines.
fn numbered(file: &[&str], first: usize, last: usize, matched: &HashSet<isize>) -> (String, bool) {
    let from = first.saturating_sub(CONTEXT_LINES);
    let mut out = String::new();
    let mut can_copy = false;
    for (at, line) in file
        .iter()
        .enumerate()
        .take(last + CONTEXT_LINES + 1)
        .skip(from)
    {
        let row = if (first..=last).contains(&at) || line.len() <= CONTEXT_BYTES {
            format!("{:>5}\t{line}\n", at + 1)
        } else {
            format!("{:>5}\t{} [line cut]\n", at + 1, cut(line, CONTEXT_BYTES))
        };
        let room = SHOWN_BYTES - out.len();
        if at - from < SHOWN_LINES && row.len() <= room {
            out.push_str(&row);
            can_copy |= matched.contains(&(at as isize));
            continue;
        }
        if at - from < SHOWN_LINES {
            out.push_str(cut(&row, room));
            out.push('\n');
        }
        out.push_str(&format!("[cut here; read the file from line {}]\n", at + 1));
        break;
    }
    (out, can_copy)
}

/// The first `bytes` bytes of `text`, or fewer: a character is never cut in half.
fn cut(text: &str, mut bytes: usize) -> &str {
    while !text.is_char_boundary(bytes) {
        bytes -= 1;
    }
    &text[..bytes]
}

/// What the shown lines cannot tell: how `old` must end its lines to match
/// `lines`, which still hold their line ends.
fn line_end_advice(old: &str, lines: &[&str]) -> &'static str {
    if !old.contains('\n') {
        return "";
    }
    // Whether some lines end with `\r\n`, and whether some end with `\n` alone.
    let ends = |lines: &[&str]| {
        let windows = lines.iter().any(|line| line.ends_with("\r\n"));
        let unix = |line: &&str| line.ends_with('\n') && !line.ends_with("\r\n");
        (windows, lines.iter().any(unix))
    };
    let compared = match lines.split_last() {
        Some((_, before)) if !old.ends_with('\n') => before,
        _ => lines,
    };
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    match (ends(compared), ends(&old_lines)) {
        ((true, true), _) => " The line ends here are a mix of \\r\\n and \\n: edit one line at a time, without its line end.",
        ((true, false), (_, true)) => " The file has Windows line ends: write \\r\\n, not \\n, between the lines of old_string and new_string.",
        ((false, true), (true, _)) => " The file has Unix line ends: write \\n, not \\r\\n, between the lines of old_string and new_string.",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round_listener::Written;
    use std::sync::Arc;

    #[tokio::test]
    async fn only_an_edit_that_was_made_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        fs::write(&path, "fn a() {}\nfn b() {}\n").await.unwrap();
        let written = Arc::new(Written::default());
        let tool = EditTool::for_cwd(dir.path().to_path_buf());
        for (file, old, new, made) in [
            ("lib.rs", "absent", "x", false),
            ("lib.rs", "fn ", "x", false),
            ("lib.rs", "fn a", "fn a", false),
            ("missing.rs", "a", "b", false),
            ("lib.rs", "fn a", "fn z", true),
        ] {
            let args = json!({"path": file, "old_string": old, "new_string": new});
            let progress = ToolProgress::heard_by(vec![written.clone()]);
            let result = tool.execute_reporting("", args, progress).await;
            assert_eq!(result.is_ok(), made, "{file} {old}");
            assert_eq!(!written.0.lock().unwrap().is_empty(), made, "{file} {old}");
        }
        assert_eq!(*written.0.lock().unwrap(), [path]);
    }
}
