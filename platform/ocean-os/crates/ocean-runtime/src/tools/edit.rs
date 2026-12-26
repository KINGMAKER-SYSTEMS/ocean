use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::walk_control::WalkControl;
use crate::progress::ToolProgress;
use crate::tools::path::{places, resolve_against_cwd};
use crate::tools::read::SharedSnapshots;
use crate::tools::resource_uri::refuse_mutation;
use crate::tools::save::{save_all, with_notes, Found, SaveError};
use crate::types::{AgentTool, AgentToolResult, ToolExecutionResult};

pub struct EditTool {
    cwd: Option<PathBuf>,
    /// What the chat has seen of each file.
    snapshots: Option<SharedSnapshots>,
}

impl Default for EditTool {
    fn default() -> Self {
        Self::new()
    }
}

impl EditTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            snapshots: None,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            snapshots: None,
        }
    }

    /// Lets `write` know what the file holds after an edit.
    pub fn with_snapshots(mut self, snapshots: SharedSnapshots) -> Self {
        self.snapshots = Some(snapshots);
        self
    }

    /// The chat knows the whole new text only if it knew the old one: somebody else may
    /// have changed another place in the file.
    fn remember(&self, path: &str, before: &str, after: &str) {
        let store = self.snapshots.as_ref().and_then(|store| store.lock().ok());
        let Some(mut store) = store else { return };
        if store.head(path).is_some_and(|seen| seen.text == before) {
            store.record(path, after, None);
        }
    }
}

#[async_trait]
impl AgentTool for EditTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        places(self.cwd.as_deref(), args["path"].as_str())
    }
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
        // A resource URI is never an edit target (RS01).
        refuse_mutation(path, "edit")?;
        if old_s == new_s {
            return Ok(nothing_to_change(path));
        }
        let display_path = path;
        let path = resolve_against_cwd(self.cwd.as_deref(), path);

        let mut may_try_again = true;
        loop {
            let found = match Found::at(&path, display_path).await {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let others = same_name(self.cwd.clone(), path.clone()).await;
                    let looked_for = looked_for(&path);
                    return Err(format!("read {display_path}: {e} {looked_for}{others}"));
                }
                found => found.map_err(|e| format!("read {display_path}: {e}"))?,
            };
            let text = found
                .text()
                .map_err(|e| format!("read {display_path}: {e}"))?
                .to_owned();
            let (updated, n) = replaced(&text, old_s, new_s, replace_all, display_path)?;
            if updated == text {
                return Ok(nothing_to_change(display_path));
            }
            let notes = match save_all(vec![(found, updated.clone())], &progress).await {
                // Nothing was written, so the edit is made once at most. It fits the new
                // text too, or it fails.
                Err(SaveError::Changed(_)) if may_try_again => {
                    may_try_again = false;
                    continue;
                }
                saved => saved?,
            };
            self.remember(display_path, &text, &updated);
            let answer = format!("edited {display_path}: {n} replacement(s)");
            let result = AgentToolResult::text(with_notes(answer, &notes));
            return Ok(ToolExecutionResult::plain(result));
        }
    }
}

fn nothing_to_change(path: &str) -> ToolExecutionResult {
    let answer = format!("nothing to change in {path}: the new text is the same as the old one");
    ToolExecutionResult::plain(AgentToolResult::text(answer))
}

/// `text` with `new` in the place of `old`, and how often. `read` shows neither how
/// lines end nor the spaces before that, so `old` need not have them right if only one
/// place fits. The file keeps its line ends.
fn replaced(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
    path: &str,
) -> Result<(String, usize), String> {
    let (old, new) = match only_line_end(text) {
        Some(end) => (with_line_end(old, end), with_line_end(new, end)),
        None => (old.into(), new.into()),
    };
    let count = match all {
        true => text.matches(&*old).count(),
        false => starts_of(text, &old).count(),
    };
    if count > 1 && !all {
        return Err(format!(
            "old_string occurs {count} times in {path}; pass replace_all=true or expand the match\n{}",
            match_lines(text, starts_of(text, &old), count)
        ));
    }
    if count > 0 {
        return Ok((text.replace(&*old, &new), count));
    }
    let places = loose_places(text, &old);
    let [place] = &places[..] else {
        return Err(match places.len() {
            0 => format!(
                "old_string not found in {path}\n{}",
                explain_missing(text, &old, &new)
            ),
            count => format!(
                "old_string occurs {count} times in {path} when line ends and the spaces \
                 before them do not count; expand the match\n{}",
                match_lines(text, places.iter().map(|place| place.start), count)
            ),
        });
    };
    let end = only_line_end(
        text[place.clone()]
            .split_inclusive('\n')
            .next()
            .unwrap_or(""),
    );
    let mut new = end.map_or(new.clone(), |end| with_line_end(&new, end));
    // The last line of a file can lack the newline that `old` ends with.
    let ends_file = place.end == text.len() && !text.ends_with('\n');
    if ends_file && old.ends_with('\n') && new.ends_with('\n') {
        let bare = new.strip_suffix("\r\n").or(new.strip_suffix('\n'));
        new = bare.unwrap_or(&new).to_owned().into();
    }
    let updated = [&text[..place.start], &new, &text[place.end..]].concat();
    Ok((updated, 1))
}

/// Where `part` starts in `text`, also where two of these places overlap: then it is not
/// clear either which one is meant.
fn starts_of<'a>(text: &'a str, part: &'a str) -> impl Iterator<Item = usize> + 'a {
    let mut from = Some(0);
    std::iter::from_fn(move || {
        let at = from? + text[from?..].find(part)?;
        from = text[at..].chars().next().map(|c| at + c.len_utf8());
        Some(at)
    })
}

/// How all lines of `text` end, if they agree.
fn only_line_end(text: &str) -> Option<&'static str> {
    match (text.matches('\n').count(), text.matches("\r\n").count()) {
        (0, _) => None,
        (_, 0) => Some("\n"),
        (all, windows) => (all == windows).then_some("\r\n"),
    }
}

fn with_line_end<'a>(text: &'a str, end: &str) -> Cow<'a, str> {
    if !text.contains('\n') {
        return text.into();
    }
    text.replace("\r\n", "\n").replace('\n', end).into()
}

/// Where `old` is in `text` when line ends, and the spaces before them, do not count.
fn loose_places(text: &str, old: &str) -> Vec<Range<usize>> {
    let bare = |line: &str| line.trim_end_matches([' ', '\t', '\r', '\n']).len();
    let mut wanted = String::new();
    for line in old.split_inclusive('\n') {
        match line.ends_with('\n') {
            true => wanted.extend([&line[..bare(line)], "\n"]),
            false => wanted.push_str(line),
        }
    }
    if wanted.trim().is_empty() {
        return Vec::new();
    }
    // Each line without its end, and where it starts here and in `text`.
    let (mut loose, mut starts, mut start) = (String::new(), Vec::new(), 0);
    for line in text.split_inclusive('\n') {
        starts.push((loose.len(), start));
        loose.extend([&line[..bare(line)], "\n"]);
        start += line.len();
    }
    starts.push((loose.len(), start));
    let in_text = |at: usize| {
        let line = starts.partition_point(|(loose, _)| *loose <= at) - 1;
        starts[line].1 + at - starts[line].0
    };
    starts_of(&loose, &wanted)
        .map(|at| in_text(at)..in_text(at + wanted.len()))
        .collect()
}

/// How long the search for a file of the same name may take.
const SAME_NAME_TIME: Duration = Duration::from_secs(1);

/// Up to three files of the project that have the name of `path`, those in the most
/// similar folders first.
async fn same_name(cwd: Option<PathBuf>, path: PathBuf) -> String {
    let (_guard, control) = WalkControl::new(SAME_NAME_TIME);
    let search = move || {
        let cwd = cwd?;
        // Outside of a project this could be the whole home folder.
        let in_project = |cwd: &Path| cwd.ancestors().any(|above| above.join(".git").exists());
        if !in_project(&cwd) {
            return None;
        }
        let mut found = Vec::new();
        for entry in ignore::WalkBuilder::new(&cwd).build() {
            control.check().ok()?;
            let Ok(entry) = entry else { continue };
            let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
            if is_file && Some(entry.file_name()) == path.file_name() {
                let (ours, theirs) = (path.components().rev(), entry.path().components().rev());
                let alike = ours.zip(theirs).take_while(|(a, b)| a == b).count();
                let shown = entry.path().strip_prefix(&cwd).unwrap_or(entry.path());
                found.push((Reverse(alike), shown.to_path_buf()));
            }
        }
        found.sort();
        let names = found.iter().take(3).map(|(_, path)| path.to_string_lossy());
        let names = names.collect::<Vec<_>>().join(", ");
        (!names.is_empty()).then(|| format!("\nFiles with that name: {names}"))
    };
    let found = tokio::task::spawn_blocking(search).await;
    found.ok().flatten().unwrap_or_default()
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

fn looked_for(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("(looked for {})", path.display())
}

/// The 1-based line that holds byte `at`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// Where an ambiguous `old_string` starts.
fn match_lines(text: &str, starts: impl Iterator<Item = usize>, count: usize) -> String {
    let mut lines: Vec<usize> = starts
        .take(LISTED_MATCHES)
        .map(|at| line_of(text, at))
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
    if let Some(at) = text.find(new).filter(|_| !new.trim().is_empty()) {
        out.push_str(&format!(
            "new_string is already in the file at line {}; this edit may already be applied.\n",
            line_of(text, at)
        ));
    }
    out.push_str(&closest_place(text, old));
    out
}

/// The lines of `text` that `old` resembles most, compared line by line without
/// their indentation.
fn closest_place(text: &str, old_string: &str) -> String {
    let file: Vec<&str> = text.lines().collect();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round_listener::Written;
    use std::sync::Arc;

    #[tokio::test]
    async fn only_an_edit_that_was_made_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "fn a() {}\nfn b() {}\n").unwrap();
        let written = Arc::new(Written::default());
        let tool = EditTool::for_cwd(dir.path().to_path_buf());
        for (file, old, new, is_ok, made) in [
            ("lib.rs", "absent", "x", false, false),
            ("lib.rs", "fn ", "x", false, false),
            ("lib.rs", "fn a", "fn a", true, false),
            ("lib.rs", "a() {}  \n", "a() {}\n", true, false),
            ("missing.rs", "a", "b", false, false),
            ("lib.rs", "fn a", "fn z", true, true),
        ] {
            let args = json!({"path": file, "old_string": old, "new_string": new});
            let progress = ToolProgress::heard_by(vec![written.clone()]);
            let result = tool.execute_reporting("", args, progress).await;
            assert_eq!(result.is_ok(), is_ok, "{file} {old}");
            assert_eq!(!written.0.lock().unwrap().is_empty(), made, "{file} {old}");
        }
        assert_eq!(*written.0.lock().unwrap(), [path.canonicalize().unwrap()]);
    }

    #[test]
    fn line_ends_and_the_spaces_before_them_do_not_keep_an_edit_from_its_place() {
        for (text, old, new, updated) in [
            // The model writes `\n` for any line end, and the file keeps its own.
            (
                "a\r\nb\r\nc\r\n",
                "a\nb\n",
                "x\ny\nz\n",
                "x\r\ny\r\nz\r\nc\r\n",
            ),
            ("a\r\nb\r\n", "b", "b\nc", "a\r\nb\r\nc\r\n"),
            ("a\r\n}\r\n", "\n}", "\nb\n}", "a\r\nb\r\n}\r\n"),
            ("a\nb\n", "a\r\nb", "x\r\ny", "x\ny\n"),
            // Only here the lines end in two ways. The place decides.
            ("a\r\nb\nc\n", "a\nb\nc", "x\ny", "x\r\ny\n"),
            // Spaces before a line end.
            ("a  \nb\t\nc\n", "a\nb\nc", "x", "x\n"),
            ("a\nb\n", "a \nb", "x\nb", "x\nb\n"),
            ("if a {  \n  b\n}\n", "{\n  b", "{\n  c", "if a {\n  c\n}\n"),
            // The last line has no newline and gets none.
            ("a\nb", "a\nb\n", "a\nc\n", "a\nc"),
            ("a\r\nb", "b\n", "c\n", "a\r\nc"),
            // The mark at the start of a file stays.
            ("\u{feff}a\r\nb\r\n", "a\nb", "x\nb", "\u{feff}x\r\nb\r\n"),
            // What fits exactly is taken as it is.
            ("a  \nb\n", "a  \n", "a\n", "a\nb\n"),
        ] {
            let result = replaced(text, old, new, false, "a.txt");
            assert_eq!(result, Ok((updated.to_owned(), 1)), "{text:?} {old:?}");
        }
        // Two places fit then, or anything would.
        let error = replaced("a \nb\na\t\nb\n", "a\nb", "x", false, "a.txt").unwrap_err();
        assert!(
            error.contains("occurs 2 times in a.txt when line ends"),
            "{error}"
        );
        assert!(error.ends_with("Matches start at line(s) 1, 3."), "{error}");
        assert!(replaced("a\n \nb\n", " \t\n", "x", false, "a.txt").is_err());
        // Also when they overlap, whether or not line ends count.
        for (text, all, updated) in [
            ("a \na \na \n", false, None),
            ("a\na\na\n", false, None),
            ("a\na\na\n", true, Some("x\na\n")),
            ("é\né\n", false, Some("x\n")),
        ] {
            let old = if text.starts_with('a') {
                "a\na\n"
            } else {
                "é\né\n"
            };
            let result = replaced(text, old, "x\n", all, "a.txt");
            match updated {
                Some(updated) => assert_eq!(result, Ok((updated.to_owned(), 1))),
                None => {
                    let error = result.unwrap_err();
                    assert!(error.contains("occurs 2 times"), "{error}");
                    assert!(error.ends_with("start at line(s) 1, 2."), "{error}");
                }
            }
        }
    }

    /// Both agents wait for the other's save, or read again. None overwrites.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn edits_of_one_file_at_the_same_time_all_stay() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "end\n").unwrap();
        let tool = Arc::new(EditTool::for_cwd(dir.path().to_path_buf()));
        let agents = (0..4).map(|agent| {
            let tool = tool.clone();
            tokio::spawn(async move {
                let mut made = Vec::new();
                for n in 0..15 {
                    let line = format!("{agent}-{n}\n");
                    let new = format!("{line}end\n");
                    let args = json!({"path": "a.txt", "old_string": "end\n", "new_string": new});
                    match tool.execute("", args).await {
                        Ok(_) => made.push(line),
                        Err(error) => assert!(error.contains("it changed"), "{error}"),
                    }
                }
                made
            })
        });
        let made = futures::future::join_all(agents).await;
        let text = std::fs::read_to_string(dir.path().join("a.txt")).unwrap();
        let mut lines: Vec<_> = text.split_inclusive('\n').collect();
        let mut made: Vec<_> = made.into_iter().flat_map(Result::unwrap).collect();
        made.push("end\n".into());
        lines.sort_unstable();
        made.sort_unstable();
        assert_eq!(lines, made);
        assert!(made.len() > 15, "{} edits were made", made.len());
    }

    #[tokio::test]
    async fn a_missing_file_names_those_of_the_project_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        for file in [
            "a/mod.rs",
            "b/tools/mod.rs",
            "c/mod.rs",
            "d/mod.rs",
            "out/mod.rs",
        ] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        std::fs::write(dir.path().join(".gitignore"), "out\n").unwrap();
        let tool = EditTool::for_cwd(dir.path().to_path_buf());
        let args = json!({"path": "src/tools/mod.rs", "old_string": "a", "new_string": "b"});
        let error = tool.execute("", args.clone()).await.unwrap_err();
        assert!(
            !error.contains("Files with"),
            "outside of a project: {error}"
        );
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let error = tool.execute("", args).await.unwrap_err();
        let names = ["b/tools/mod.rs", "a/mod.rs", "c/mod.rs"].map(|name| {
            let name = name.split('/').collect::<PathBuf>();
            name.display().to_string()
        });
        let names = format!("\nFiles with that name: {}", names.join(", "));
        assert!(error.ends_with(&names), "{error}");
    }
}
