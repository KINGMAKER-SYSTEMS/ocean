//! The code that a task names, small enough to stand in front of it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::RangeInclusive;
use std::path::Path;

use anyhow::Result;

use crate::git::grep;
use crate::index::{texts, Entry, Files, Index};
use crate::task::{names, places, words, Name};

/// Three bytes of code are about one token.
const BYTES_PER_TOKEN: usize = 3;
/// Nothing more is added to a pack of this size.
const ENOUGH_BYTES: usize = 5_000 * BYTES_PER_TOKEN;
const MAX_BYTES: usize = 10_000 * BYTES_PER_TOKEN;

/// How many places the task may name: a quoted log names hundreds.
const MAX_NAMED: usize = 20;
/// A name with more definitions says too little.
const MAX_SAME_NAME: usize = 5;
const MAX_FUNCTION_LINES: usize = 120;
const MAX_OUTLINE_LINES: usize = 100;
const MAX_TESTS: usize = 10;

/// How many commits say what usually changes together. One that changes more files
/// than [`MAX_COMMIT_FILES`] says nothing.
const COMMITS: &str = "2000";
const MAX_COMMIT_FILES: usize = 30;
const MAX_RELATED: usize = 5;

/// The code that a task names. The sets say which files each part shows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pack {
    pub text: String,
    /// Definitions that the task names, by name or by line.
    pub definitions: BTreeSet<String>,
    /// The outlines of files that the task names.
    pub outlines: BTreeSet<String>,
    /// Tests that mention the definitions.
    pub tests: BTreeSet<String>,
    /// Files that usually change together with what the task names.
    pub related: BTreeSet<String>,
}

impl Pack {
    /// About how many tokens a model reads.
    pub fn tokens(&self) -> usize {
        self.text.len().div_ceil(BYTES_PER_TOKEN)
    }

    /// Adds `part` whole or not at all.
    fn add(&mut self, part: &str) -> bool {
        let fits = !self.is_full() && self.text.len() + part.len() <= MAX_BYTES;
        if fits {
            self.text.push_str(part);
        }
        fits
    }

    fn is_full(&self) -> bool {
        self.text.len() >= ENOUGH_BYTES
    }

    /// Adds a list under `title` and returns whether it did.
    fn add_list(&mut self, title: &str, lines: impl Iterator<Item = String>) -> bool {
        let lines: String = lines.map(|line| line + "\n").collect();
        !lines.is_empty() && self.add(&format!("{title}\n{lines}\n"))
    }
}

/// What the task names, in its order.
#[derive(Default)]
struct Named {
    definitions: Vec<(String, Entry)>,
    files: Vec<String>,
}

impl Named {
    fn add(&mut self, path: &str, entry: Entry) {
        let known = self.definitions.iter().any(|(other, held)| {
            other == path
                && held.lines.start() <= entry.lines.start()
                && held.lines.end() >= entry.lines.end()
        });
        if !known {
            self.definitions.push((path.to_string(), entry));
        }
    }

    fn add_file(&mut self, path: &str) {
        if !self.files.iter().any(|known| known == path) {
            self.files.push(path.to_string());
        }
    }
}

impl Index {
    /// The code in `files` that `task` names. `None` when there is none.
    pub fn pack(&self, files: &Files, task: &str) -> Result<Option<Pack>> {
        let named = self.named_by(files, task)?;
        let mut pack = Pack::default();
        self.add_definitions(files, &named, &mut pack)?;
        for path in &named.files {
            let lines = outline(self.defined_in(files, path)?);
            if pack.add_list(&format!("Outline of {path}:"), lines.into_iter()) {
                pack.outlines.insert(path.clone());
            }
        }
        if pack.text.is_empty() {
            return Ok(None);
        }
        if !pack.is_full() {
            self.add_tests(files, &named, &mut pack)?;
        }
        if !pack.is_full() {
            self.add_related(files, &named, &mut pack)?;
        }
        Ok(Some(pack))
    }

    fn named_by(&self, files: &Files, task: &str) -> Result<Named> {
        let mut named = Named::default();
        let mut count = 0;
        for word in words(task) {
            if count == MAX_NAMED {
                break;
            }
            let mut places = places(word.text);
            let place = places.find_map(|(path, line)| Some((files.find(path)?, line)));
            if let Some((path, line)) = place {
                let at = match line {
                    Some(line) => self.innermost(files, path, line)?,
                    None => None,
                };
                match at {
                    Some(entry) => named.add(path, entry),
                    None => named.add_file(path),
                }
                count += 1;
                continue;
            }
            // `src/a.rs::name`
            let place = word.text.split_once("::");
            if let Some((path, name)) = place.and_then(|(p, n)| Some((files.find(p)?, n))) {
                let name = name.rsplit("::").next().unwrap_or(name);
                let name = name.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
                for entry in self.defined_in(files, path)? {
                    if entry.name == name && !entry.is_container() {
                        named.add(path, entry);
                    }
                }
                count += 1;
                continue;
            }
            for group in names(word) {
                for name in group {
                    let found = self.meant_by(files, &name)?;
                    if !found.is_empty() && count < MAX_NAMED {
                        count += 1;
                        for (path, entry) in found {
                            named.add(&path, entry);
                        }
                        break;
                    }
                }
            }
        }
        Ok(named)
    }

    /// The definition that holds `line`, the smallest one if several do.
    fn innermost(&self, files: &Files, path: &str, line: usize) -> Result<Option<Entry>> {
        let entries = self.defined_in(files, path)?.into_iter();
        let holding = entries.filter(|entry| !entry.is_container() && entry.lines.contains(&line));
        Ok(holding.min_by_key(|entry| entry.lines.end() - entry.lines.start()))
    }

    /// The definitions that `name` means, or none if it is no code or means too many.
    fn meant_by(&self, files: &Files, name: &Name) -> Result<Vec<(String, Entry)>> {
        if name.name.len() < 3 || !(name.looks_like_code || name.is_code) {
            return Ok(Vec::new());
        }
        let mut found = self.named(files, name.name)?;
        found.retain(|(_, entry)| !entry.is_container());
        if let Some(qualifier) = name.qualifier {
            let stands_in = |(path, entry): &(String, Entry)| {
                let path = Path::new(path);
                let folder = path.parent().and_then(Path::file_name);
                entry.parents.split(' ').any(|parent| parent == qualifier)
                    || path.file_stem().is_some_and(|stem| stem == qualifier)
                    || folder.is_some_and(|folder| folder == qualifier)
            };
            if found.iter().any(stands_in) {
                found.retain(stands_in);
            } else if !name.looks_like_code || qualifier.starts_with(char::is_uppercase) {
                // Another library's, as `Vec::insert` or `fs::read`.
                found.clear();
            }
        }
        if found.len() > MAX_SAME_NAME {
            found.clear();
        }
        Ok(found)
    }

    fn add_definitions(&self, files: &Files, named: &Named, pack: &mut Pack) -> Result<()> {
        let paths = named.definitions.iter().map(|(path, _)| path.as_str());
        let texts = self.texts(files, &paths.collect())?;
        for (path, entry) in &named.definitions {
            let part = match (&entry.signature, texts.get(path)) {
                (Some(_), Some(text)) => format!(
                    "{path}:{}-{}\n{}\n",
                    entry.lines.start(),
                    entry.lines.end(),
                    excerpt(text, &entry.lines)
                ),
                _ => format!("{path}:{}\n\n", bare(entry)),
            };
            if pack.add(&part) {
                pack.definitions.insert(path.clone());
            }
        }
        Ok(())
    }

    /// Tests that mention the definitions, those in the same files first.
    fn add_tests(&self, files: &Files, named: &Named, pack: &mut Pack) -> Result<()> {
        let mentioned: BTreeSet<&str> = named
            .definitions
            .iter()
            .map(|(_, entry)| entry.name.as_str())
            .filter(|name| name.len() >= 3)
            .collect();
        if mentioned.is_empty() {
            return Ok(());
        }
        let mentioned = Vec::from_iter(mentioned);
        let mut hits: BTreeMap<(bool, String), Vec<usize>> = BTreeMap::new();
        for (path, line) in grep(&self.root, files.commit.as_deref(), &mentioned)? {
            if files.contains(&path) {
                let elsewhere = !pack.definitions.contains(&path);
                hits.entry((elsewhere, path)).or_default().push(line);
            }
        }
        let mut tests: Vec<(String, String)> = Vec::new();
        for ((_, path), lines) in hits {
            let entries = self.defined_in(files, &path)?;
            let mut found: Vec<String> = entries
                .iter()
                .filter(|entry| {
                    entry.is_test && lines.iter().any(|line| entry.lines.contains(line))
                })
                .map(|entry| format!("{path}:{} {}", entry.lines.start(), entry.name))
                .collect();
            // Tests that are calls, such as `it("...")`, have no name here.
            if found.is_empty() && !entries.iter().any(|entry| entry.is_test) && is_test_file(&path)
            {
                found.push(path.clone());
            }
            tests.extend(found.into_iter().map(|line| (path.clone(), line)));
            if tests.len() >= MAX_TESTS {
                tests.truncate(MAX_TESTS);
                break;
            }
        }
        let lines = tests.iter().map(|(_, line)| line.clone());
        if pack.add_list("Tests that mention them:", lines) {
            pack.tests = tests.into_iter().map(|(path, _)| path).collect();
        }
        Ok(())
    }

    /// The files that changed most often in one commit with what the task names.
    fn add_related(&self, files: &Files, named: &Named, pack: &mut Pack) -> Result<()> {
        let paths = named.definitions.iter().map(|(path, _)| path);
        let named: HashSet<&str> = paths.chain(&named.files).map(String::as_str).collect();
        let commit = files.commit.as_deref().unwrap_or("HEAD");
        let question = [
            "log",
            "-n",
            COMMITS,
            "--no-merges",
            "--no-renames",
            "--name-only",
            "-z",
            "--format=%x01",
            commit,
            "--",
        ];
        // A repository without a commit has no history.
        let log = self.git(&question).unwrap_or_default();
        let mut together: BTreeMap<&str, usize> = BTreeMap::new();
        for commit in log.split(|byte| *byte == 1) {
            let changed: Vec<&str> = texts(commit)
                .map(|path| path.trim_start_matches('\n'))
                .filter(|path| !path.is_empty())
                .collect();
            if changed.len() <= MAX_COMMIT_FILES && changed.iter().any(|path| named.contains(path))
            {
                for path in changed {
                    *together.entry(path).or_default() += 1;
                }
            }
        }
        together.retain(|path, count| *count > 1 && files.contains(path) && !named.contains(path));
        let mut together: Vec<_> = together.into_iter().collect();
        together.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        together.truncate(MAX_RELATED);
        let related = together.iter().map(|(path, _)| path.to_string());
        if pack.add_list("Files that usually change with them:", related.clone()) {
            pack.related = related.collect();
        }
        Ok(())
    }
}

/// The lines `lines` of `text`, at most [`MAX_FUNCTION_LINES`].
fn excerpt(text: &str, lines: &RangeInclusive<usize>) -> String {
    let count = lines.end() + 1 - lines.start();
    let shown = text.lines().skip(lines.start() - 1);
    let shown = shown.take(count.min(MAX_FUNCTION_LINES));
    let mut shown: String = shown.map(|line| format!("{line}\n")).collect();
    if count > MAX_FUNCTION_LINES {
        shown += &format!("… {} more lines\n", count - MAX_FUNCTION_LINES);
    }
    shown
}

/// A definition in a file with errors.
fn bare(entry: &Entry) -> String {
    format!("{} {} {}", entry.lines.start(), entry.kind, entry.name)
}

/// One line for each definition but the tests. When there are too many, those that
/// stand deepest go first, and then the last ones.
fn outline(entries: Vec<Entry>) -> Vec<String> {
    let mut entries: Vec<_> = entries.into_iter().filter(|entry| !entry.is_test).collect();
    let mut depths: Vec<usize> = entries.iter().map(|entry| entry.depth).collect();
    depths.sort_unstable();
    let total = entries.len();
    if let Some(deepest) = depths.get(MAX_OUTLINE_LINES) {
        let above = depths.iter().filter(|depth| *depth < deepest).count();
        let mut left = MAX_OUTLINE_LINES - above;
        entries.retain(|entry| {
            let kept = entry.depth < *deepest || (entry.depth == *deepest && left > 0);
            left -= usize::from(kept && entry.depth == *deepest);
            kept
        });
    }
    let line = |entry: &Entry| {
        let indent = "  ".repeat(entry.depth);
        match &entry.signature {
            Some(signature) => {
                let (first, last) = (entry.lines.start(), entry.lines.end());
                format!("{indent}{first}-{last} {signature}")
            }
            None => indent + &bare(entry),
        }
    };
    let mut lines: Vec<String> = entries.iter().map(line).collect();
    if total > lines.len() {
        lines.push(format!("… {} more", total - lines.len()));
    }
    lines
}

fn is_test_file(path: &str) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let in_tests = |part| matches!(part, "test" | "tests" | "__tests__" | "e2e");
    folder.split('/').any(in_tests)
        || [".test.", ".spec.", "_test."]
            .iter()
            .any(|part| name.contains(part))
        || name.starts_with("test_")
}
