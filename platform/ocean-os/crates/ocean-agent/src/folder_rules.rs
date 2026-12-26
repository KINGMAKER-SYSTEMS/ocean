//! The rules of a folder, told when the agent gets there.
//!
//! The system prompt holds the instruction files from the turn's folder up to the
//! root of the project. A file that lies elsewhere in the project can have more of
//! them above it. After a round that read or wrote such a file, the runtime note
//! tells the pieces of them that name the file or its folder.
//!
//! What was used and what was told is read from the messages that the model can
//! still see. So a restart repeats nothing, what did not fit comes with the next
//! note, and a piece comes again when a summary has taken its place.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use futures::future::join_all;
use ignore::{
    gitignore::{Gitignore, GitignoreBuilder},
    Match,
};
use ocean_core::SessionToolContext;
use ocean_protocol::{Content, Message, RUNTIME_NOTE_PREFIX};
use ocean_runtime::round_listener::RoundListener;
use ocean_spawn::folder::{look_in_time, read_in};

use crate::{
    config::ProjectCompatibility,
    project_instruction::ProjectInstructions,
    session::{successful_calls, written_by},
    system_prompt::select_project_instruction,
    Settings,
};

/// The most of a note that rules fill: 1,500 tokens of about four bytes. A small
/// model gives them a thirty-second of its window.
const NOTE_BYTES: usize = 6_000;
/// How much of one instruction file is searched.
const FILE_BYTES: usize = 1024 * 1024;
/// The files used last. An older one had its turn, or a round never ends.
const USED_FILES: usize = 50;
/// Names that so many folders have that they do not say which file is meant.
const COMMON_NAMES: [&str; 16] = [
    "src",
    "lib",
    "test",
    "tests",
    "lib.rs",
    "main.rs",
    "mod.rs",
    "tests.rs",
    "index.js",
    "index.ts",
    "index.tsx",
    "__init__.py",
    "Cargo.toml",
    "package.json",
    "README.md",
    "AGENTS.md",
];
const INSTRUCTION_FILES: [&str; 3] = ["AGENTS.md", "AGENTS.override.md", "CLAUDE.md"];

#[derive(Clone)]
pub(crate) struct FolderRules {
    cwd: PathBuf,
    grants: Vec<ProjectCompatibility>,
    limit: usize,
}

impl FolderRules {
    /// For a turn in `cwd` with a model whose window has `window` tokens.
    pub(crate) fn listener(cwd: &str, config_dir: &Path, window: u32) -> Arc<dyn RoundListener> {
        Arc::new(Self {
            cwd: cwd.into(),
            grants: Settings::load(config_dir).config.project_compatibility,
            limit: NOTE_BYTES.min(window as usize / 32 * 4),
        })
    }
}

#[async_trait]
impl RoundListener for FolderRules {
    async fn note(&self, history: &[Message]) -> Option<String> {
        let mut seen = Seen::in_history(history, &self.cwd);
        seen.forget_silent_disks(&self.cwd).await;
        let rules = self.clone();
        read_in(&self.cwd, move || rules.note_after(&seen))
            .await
            .ok()?
    }
}

/// What the messages say of the rules so far.
struct Seen {
    /// The files that the tools read or wrote, the latest first.
    files: Vec<PathBuf>,
    /// The lines of earlier notes and of instruction files that were read.
    lines: String,
}

impl Seen {
    fn in_history(history: &[Message], cwd: &Path) -> Self {
        let (mut files, mut lines) = (Vec::new(), String::from("\n"));
        let mut add = |text: &str| {
            for line in text.lines() {
                lines.push_str(line.trim_end());
                lines.push('\n');
            }
        };
        for (call, result) in successful_calls(history) {
            let used = used_by(&call, &result, cwd);
            let is_rules = |file: &PathBuf| {
                let name = file.file_name().and_then(|name| name.to_str());
                name.is_some_and(|name| INSTRUCTION_FILES.contains(&name))
            };
            if used.iter().any(is_rules) {
                add(&result);
            }
            files.extend(used);
        }
        files.reverse();
        for note in history.iter().filter(|message| message.is_runtime_note()) {
            if let Message::User { content, .. } = note {
                let text = content.first().and_then(Content::as_text);
                add(text
                    .unwrap_or_default()
                    .trim_start_matches(RUNTIME_NOTE_PREFIX));
            }
        }
        Self { files, lines }
    }

    /// A file that was used can be on another disk, and stays in the history when that does
    /// not answer any more.
    async fn forget_silent_disks(&mut self, cwd: &Path) {
        let is_elsewhere = |file: &&PathBuf| {
            let inside = file.strip_prefix(cwd).ok();
            inside.is_none_or(|rest| rest.components().any(|part| part == Component::ParentDir))
        };
        let elsewhere = self.files.iter().filter(is_elsewhere);
        let folders: HashSet<_> = elsewhere.filter_map(|file| file.parent()).collect();
        let looks = folders.into_iter().map(|folder| async move {
            let look = look_in_time(folder).await;
            look.is_err().then(|| folder.to_owned())
        });
        let silent: HashSet<_> = join_all(looks).await.into_iter().flatten().collect();
        let is_heard = |file: &PathBuf| file.parent().is_none_or(|it| !silent.contains(it));
        self.files.retain(is_heard);
    }

    /// Whether every line of `text` ends a line seen so far. A tool can put a line
    /// number before a line, and a note puts a mark there.
    fn has(&self, text: &str) -> bool {
        let mut lines = text.lines();
        lines.all(|line| self.lines.contains(&format!("{line}\n")))
    }

    fn has_line_with_start(&self, start: &str) -> bool {
        self.lines.contains(&format!("\n{start}"))
    }
}

/// The files that a call read or wrote. Some of the paths may be no file.
fn used_by(call: &SessionToolContext, result: &str, cwd: &Path) -> Vec<PathBuf> {
    let written = written_by(call, result).into_iter();
    let mut files: Vec<_> = written.map(|(path, _)| cwd.join(path)).collect();
    let Some(arguments) = &call.arguments else {
        return files;
    };
    files.extend(arguments["path"].as_str().map(|path| cwd.join(path)));
    if call.tool_name == "bash" {
        let argv: Option<Vec<_>> = arguments["argv"]
            .as_array()
            .map(|argv| argv.iter().filter_map(|word| word.as_str()).collect());
        files.extend(printed(argv.unwrap_or_default(), &mut cwd.to_path_buf()));
        let command = arguments["command"].as_str().unwrap_or_default();
        let mut folder = cwd.to_path_buf();
        for command in command.split(['\n', ';', '|', '&']) {
            let words = command.split_whitespace();
            let words = words.map(|word| word.trim_matches(['"', '\'']));
            files.extend(printed(words.collect(), &mut folder));
        }
    }
    files
}

/// The paths that a simple command names when it is one that shows files.
fn printed(command: Vec<&str>, folder: &mut PathBuf) -> Vec<PathBuf> {
    match command.as_slice() {
        ["cd", to, ..] => folder.push(to),
        ["cat" | "head" | "nl" | "sed" | "tail", names @ ..] => {
            let names = names.iter().filter(|name| !name.starts_with('-'));
            return names.map(|name| folder.join(name)).collect();
        }
        _ => {}
    }
    Vec::new()
}

/// One instruction file below the turn's folder or beside it.
struct Rules {
    path: PathBuf,
    /// Its path from the root of the project.
    label: String,
    pieces: Vec<Piece>,
    /// The model has read it or heard of it.
    known: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Piece {
    heading: String,
    text: String,
}

impl FolderRules {
    fn note_after(&self, seen: &Seen) -> Option<String> {
        let project = ProjectInstructions::resolve(&self.cwd, &self.grants).ok()?;
        // Without a repository nothing says what belongs together: a download in
        // the same folder must not give the agent rules.
        fs::symlink_metadata(project.root.join(".git")).ok()?;
        let in_prompt: Vec<_> = project.directories().collect();
        let mut once = HashSet::new();
        let real = seen
            .files
            .iter()
            .filter_map(|file| file.canonicalize().ok());
        let files: Vec<PathBuf> = real
            .filter(|file| once.insert(file.clone()) && file.is_file())
            .take(USED_FILES)
            .collect();

        let mut ignored = Ignored::default();
        let mut found: Vec<Rules> = Vec::new();
        let mut of_folder: HashMap<&Path, Option<usize>> = HashMap::new();
        // Pieces by the place of their file in `found` and their own place in it.
        let (mut naming_file, mut naming_folder) = (Vec::new(), Vec::new());
        let mut without_match = BTreeMap::new();
        for file in &files {
            for folder in own_folders(&project, file, &mut ignored) {
                if in_prompt.contains(&folder) {
                    continue;
                }
                let at = *of_folder.entry(folder).or_insert_with(|| {
                    found.push(self.read_rules(&project, folder, seen)?);
                    Some(found.len() - 1)
                });
                let Some(at) = at.filter(|at| found[*at].path != *file) else {
                    continue;
                };
                let target = Target::new(&project.root, folder, file);
                let mut matched = false;
                for (place, piece) in found[at].pieces.iter().enumerate() {
                    let list = match target.named_in(piece) {
                        Some(Named::File) => &mut naming_file,
                        Some(Named::Folder) => &mut naming_folder,
                        None => continue,
                    };
                    matched = true;
                    if !seen.has(&piece.text) && !seen.has(&cut(&piece.text, self.limit)) {
                        list.push((at, place));
                    }
                }
                if !matched && !found[at].known && !found[at].pieces.is_empty() {
                    let name = file.file_name().unwrap_or_default();
                    without_match
                        .entry(at)
                        .or_insert(plain(&name.to_string_lossy()));
                }
            }
        }

        let mut chosen: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut left = self.limit;
        for at in naming_file.into_iter().chain(naming_folder) {
            let piece = &found[at.0].pieces[at.1];
            let bytes = piece.heading.len() + piece.text.len().min(self.limit);
            if chosen.contains(&at) {
                continue;
            }
            if bytes > left && !chosen.is_empty() {
                break;
            }
            left = left.saturating_sub(bytes);
            chosen.insert(at);
        }
        let mut note = String::new();
        let mut last = None;
        for (at, place) in chosen {
            let (rules, piece) = (&found[at], &found[at].pieces[place]);
            if last.map(|(at, _)| at) != Some(at) {
                let _ = writeln!(note, "Rules of this project, from {}:", rules.label);
                without_match.remove(&at);
            }
            let heading = last != Some((at, piece.heading.as_str()));
            for line in piece.heading.lines().filter(|_| heading) {
                let _ = writeln!(note, "> {line}");
            }
            for line in cut(&piece.text, self.limit).lines() {
                let _ = writeln!(note, "> {line}");
            }
            last = Some((at, piece.heading.as_str()));
        }
        for (at, name) in without_match {
            let label = &found[at].label;
            let _ = writeln!(note, "{label}{HAS_RULES} none names {name}.");
        }
        (!note.is_empty()).then_some(note)
    }

    /// The instruction file that a turn started in `folder` would have.
    fn read_rules(
        &self,
        project: &ProjectInstructions<'_>,
        folder: &Path,
        seen: &Seen,
    ) -> Option<Rules> {
        let file = select_project_instruction(project, folder).ok()??;
        let path = file.path.clone();
        let label = path.strip_prefix(&project.root).ok()?;
        let label = plain(&label.to_string_lossy());
        let (text, _) = file.read(FILE_BYTES).ok()?;
        let was_read = |file: &PathBuf| {
            file.file_name() == path.file_name()
                && file.canonicalize().is_ok_and(|file| file == path)
        };
        let known = seen.has_line_with_start(&format!("Rules of this project, from {label}:\n"))
            || seen.has_line_with_start(&format!("{label}{HAS_RULES}"))
            || seen.files.iter().any(was_read);
        Some(Rules {
            pieces: pieces(&text),
            path,
            label,
            known,
        })
    }
}

const HAS_RULES: &str = " has rules for this folder;";

/// The folders between the root of the project and `file`, the nearest first.
/// None when the file is not the project's own: it lies in another repository or
/// in an installed package, or Git ignores it.
fn own_folders<'a>(
    project: &ProjectInstructions<'_>,
    file: &'a Path,
    ignored: &mut Ignored,
) -> Vec<&'a Path> {
    let inside = |folder: &&Path| *folder != project.root && folder.starts_with(&project.root);
    let folders: Vec<_> = file.ancestors().skip(1).take_while(inside).collect();
    let foreign = |folder: &&Path| {
        folder.ends_with("node_modules") || fs::symlink_metadata(folder.join(".git")).is_ok()
    };
    if folders.iter().any(foreign) || ignored.holds(project, file) {
        return Vec::new();
    }
    folders
}

/// The `.gitignore` files met so far, by their folder.
#[derive(Default)]
struct Ignored(HashMap<PathBuf, Gitignore>);

impl Ignored {
    fn holds(&mut self, project: &ProjectInstructions<'_>, file: &Path) -> bool {
        let folders = file.ancestors().skip(1);
        for folder in folders.take_while(|folder| folder.starts_with(&project.root)) {
            let known = self.0.entry(folder.to_path_buf());
            let rules = known.or_insert_with(|| {
                let path = folder.join(".gitignore");
                let opened = project.open_confined(&path, ".gitignore").ok().flatten();
                let text = opened.and_then(|file| file.read(FILE_BYTES).ok());
                let mut rules = GitignoreBuilder::new(folder);
                for line in text.iter().flat_map(|(text, _)| text.lines()) {
                    // A line that is no pattern counts for nothing, as in Git.
                    let _ = rules.add_line(None, line);
                }
                rules.build().unwrap_or_else(|_| Gitignore::empty())
            });
            match rules.matched_path_or_any_parents(file, false) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        false
    }
}

enum Named {
    File,
    Folder,
}

/// A used file, as the rules in one of the folders above it can name it.
struct Target<'a> {
    /// From the root of the project.
    file: &'a Path,
    /// From the folder with the rules.
    own: &'a Path,
    /// The nearest folder whose name says something, if it is below the rules.
    folder: Option<(&'a Path, &'a Path)>,
}

impl<'a> Target<'a> {
    fn new(root: &Path, rules: &Path, file: &'a Path) -> Self {
        let from_root = |path: &'a Path| path.strip_prefix(root).unwrap_or(path);
        let mut folders = file.ancestors().skip(1);
        let folder = folders.find(|folder| !folder.file_name().is_some_and(is_common));
        let below = |folder: &'a Path| {
            let own = folder.strip_prefix(rules).ok()?;
            (own != Path::new("")).then(|| (from_root(folder), own))
        };
        Self {
            file: from_root(file),
            own: file.strip_prefix(rules).unwrap_or(file),
            folder: folder.and_then(below),
        }
    }

    fn named_in(&self, piece: &Piece) -> Option<Named> {
        let named = |path, own| names(&piece.heading, path, own) || names(&piece.text, path, own);
        if named(self.file, self.own) {
            return Some(Named::File);
        }
        let (folder, own) = self.folder?;
        named(folder, own).then_some(Named::Folder)
    }
}

fn is_common(name: &std::ffi::OsStr) -> bool {
    COMMON_NAMES.iter().any(|common| name == *common)
}

/// Whether a word of `text` is `path` or an end of it that says which one is meant:
/// not only `src/lib.rs`, unless that is the path from the rules, `own`. A word
/// that could be plain English counts between backticks.
fn names(text: &str, path: &Path, own: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Most pieces do not, and to look at every word of them takes long.
    if !text.contains(&*name) {
        return false;
    }
    let no_part = |c: char| !(c.is_alphanumeric() || "_-+@./".contains(c));
    let mut words = text.split(no_part).map(|word| word.trim_end_matches('.'));
    words.any(|word| {
        let named = Path::new(word.trim_start_matches("./"));
        let says_which = |part| matches!(part, Component::Normal(name) if !is_common(name));
        !word.is_empty()
            && path.ends_with(named)
            && (named == own || named.components().any(says_which))
            && (word.contains(['/', '.']) || text.contains(&format!("`{word}`")))
    })
}

/// `text` split at headings, blank lines, list items and table rows. A code block
/// and a list below an item stay with what is above them.
fn pieces(text: &str) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    let (mut heading, mut in_code, mut open) = (String::new(), false, false);
    for line in text.lines().map(plain) {
        let fence = line.trim_start().starts_with("```");
        if !in_code && !fence {
            if line.trim_start_matches('#').starts_with(' ') && line.starts_with('#') {
                heading = line;
                open = false;
                continue;
            }
            if line.is_empty() {
                open = false;
                continue;
            }
            open &= !starts_piece(&line);
        }
        in_code ^= fence;
        match pieces.last_mut().filter(|_| open) {
            Some(piece) => piece.text.push_str(&format!("\n{line}")),
            None => pieces.push(Piece {
                heading: heading.clone(),
                text: line,
            }),
        }
        open = true;
    }
    pieces
}

/// A list item at the left edge or a row of a table.
fn starts_piece(line: &str) -> bool {
    let number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let marks = |marks: &[&str], line: &str| marks.iter().any(|mark| line.starts_with(mark));
    marks(&["|", "- ", "* ", "+ "], line)
        || number.len() < line.len() && marks(&[". ", ") "], number)
}

fn cut(text: &str, limit: usize) -> Cow<'_, str> {
    if text.len() <= limit {
        return text.into();
    }
    let end = (0..=limit).rev().find(|end| text.is_char_boundary(*end));
    let kept = &text[..end.unwrap_or_default()];
    format!("{kept} ... [cut here; read the file for the rest]").into()
}

/// A line without what could end it or hide a part of it.
fn plain(line: &str) -> String {
    let shown = |c: char| c == '\t' || !c.is_control();
    line.trim_end().replace(|c: char| !shown(c), "\u{fffd}")
}

#[cfg(test)]
mod tests;
