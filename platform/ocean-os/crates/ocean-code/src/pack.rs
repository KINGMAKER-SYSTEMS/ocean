//! The code that a task names, small enough to stand in front of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::ops::RangeInclusive;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use ocean_ast::{fit_outline, OutlineLine};
use ocean_hashline::{compute_file_hash, format_header};

use crate::git::{changed_together, grep};
use crate::index::{Entry, Files, Index};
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

/// A commit that changes more files says nothing about what belongs together.
const MAX_COMMIT_FILES: usize = 30;
const MAX_RELATED: usize = 5;

/// What a pack is made for.
#[derive(Debug, Clone, Copy)]
pub struct Task<'t> {
    pub text: &'t str,
    /// Whether each file has the `[path#HASH]` tag of `read` that a hashline edit
    /// needs.
    pub tagged: bool,
    /// The tests and the related files are left out when they are not found by then,
    /// also when that time is over already.
    pub until: Instant,
}

/// The code that a task names. In the text, every line begins with a number, a dash or
/// a word of Ocean, so that no code and no path can pass for one of its notes. The sets
/// say which files each part shows, as paths from the top of the repository.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pack {
    pub text: String,
    pub excerpts: Vec<Excerpt>,
    /// Definitions that the task names, by name or by line.
    pub definitions: BTreeSet<String>,
    /// The outlines of files that the task names.
    pub outlines: BTreeSet<String>,
    /// Tests that mention the definitions.
    pub tests: BTreeSet<String>,
    /// Files that usually change together with what the task names.
    pub related: BTreeSet<String>,
    /// Whether the search for the tests or the related files did not end in time.
    pub is_cut_short: bool,
    pub times: Times,
}

/// Lines that a pack shows of a file.
#[derive(Debug, PartialEq, Eq)]
pub struct Excerpt {
    /// The path as the pack writes it.
    pub path: String,
    /// The whole text of the file.
    pub source: String,
    pub lines: RangeInclusive<usize>,
}

/// How long each part of a pack took. The last two are searched for at once.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    /// Finding what the task names.
    pub names: Duration,
    /// Reading the definitions and the outlines.
    pub code: Duration,
    pub tests: Duration,
    pub related: Duration,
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
    fn add_list(&mut self, title: &str, lines: impl Iterator<Item: Display>) -> bool {
        let lines: String = lines.map(|line| format!("{line}\n")).collect();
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
    pub fn pack(&self, files: &Files, task: &Task) -> Result<Option<Pack>> {
        let pack = self.look_up(files, task);
        // Damage to the definitions does not show before.
        pack.inspect_err(|error| {
            self.remove_damaged(error);
        })
    }

    fn look_up(&self, files: &Files, task: &Task) -> Result<Option<Pack>> {
        let start = Instant::now();
        let named = self.named_by(files, task.text)?;
        let mut pack = Pack::default();
        pack.times.names = start.elapsed();
        self.add_definitions(files, &named, task.tagged, &mut pack)?;
        for path in &named.files {
            let lines = outline(self.defined_in(files, path)?);
            let title = format!("Outline of {}:", self.shown_path(path));
            if pack.add_list(&title, lines.into_iter()) {
                pack.outlines.insert(path.clone());
            }
        }
        if pack.text.is_empty() {
            return Ok(None);
        }
        pack.times.code = start.elapsed() - pack.times.names;
        if !pack.is_full() {
            self.add_surroundings(files, &named, task.until, &mut pack)?;
        }
        Ok(Some(pack))
    }

    /// The tests and the files that belong to what the task names.
    fn add_surroundings(
        &self,
        files: &Files,
        named: &Named,
        until: Instant,
        pack: &mut Pack,
    ) -> Result<()> {
        let words = named.definitions.iter().map(|(_, entry)| &*entry.name);
        let words: BTreeSet<&str> = words.filter(|name| name.len() >= 3).collect();
        let words = Vec::from_iter(words);
        let paths = named.definitions.iter().map(|(path, _)| path);
        let paths: BTreeSet<&str> = paths.chain(&named.files).map(String::as_str).collect();
        let paths = Vec::from_iter(paths);
        let (root, commit) = (&self.root, files.commit.as_deref());
        let (hits, commits) = std::thread::scope(|scope| {
            let commits = scope.spawn(|| timed(|| changed_together(root, commit, &paths, until)));
            let hits = timed(|| match words.is_empty() {
                true => Ok(Some(Vec::new())),
                false => grep(root, commit, &words, until),
            });
            (hits, commits.join().expect("the search does not panic"))
        });
        (pack.times.tests, pack.times.related) = (hits.1, commits.1);
        // One that fails, such as for a word that is everywhere, must not cost the rest.
        let (hits, commits) = (hits.0.unwrap_or_default(), commits.0.unwrap_or_default());
        pack.is_cut_short = hits.is_none() || commits.is_none();
        self.add_tests(files, hits.unwrap_or_default(), pack)?;
        self.add_related(files, &paths, &commits.unwrap_or_default(), pack);
        Ok(())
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

    fn add_definitions(
        &self,
        files: &Files,
        named: &Named,
        tagged: bool,
        pack: &mut Pack,
    ) -> Result<()> {
        let paths = named.definitions.iter().map(|(path, _)| path.as_str());
        let texts = self.texts(files, &paths.collect())?;
        for (path, entry) in &named.definitions {
            let shown = self.shown_path(path);
            let (first, last) = (*entry.lines.start(), *entry.lines.end());
            let (Some(_), Some(source)) = (&entry.signature, texts.get(path)) else {
                // In a file with errors, whose lines may be wrong.
                if pack.add(&format!(
                    "- {shown}:{first} {} {}\n\n",
                    entry.kind, entry.name
                )) {
                    pack.definitions.insert(path.clone());
                }
                continue;
            };
            let mut part = match tagged {
                true => format!("File {}", format_header(&shown, &compute_file_hash(source))),
                false => format!("File {shown}:"),
            };
            let end = last.min(first + MAX_FUNCTION_LINES - 1);
            let lines = source.lines().enumerate();
            for (at, line) in lines.skip(first - 1).take(end + 1 - first) {
                part += &format!("\n{}\t{line}", at + 1);
            }
            if end < last {
                part += &format!("\n… {} more lines", last - end);
            }
            if pack.add(&(part + "\n\n")) {
                pack.definitions.insert(path.clone());
                pack.excerpts.push(Excerpt {
                    path: shown,
                    source: source.clone(),
                    lines: first..=end,
                });
            }
        }
        Ok(())
    }

    /// Tests that hold one of `found`, those in the files of the definitions first.
    fn add_tests(&self, files: &Files, found: Vec<(String, usize)>, pack: &mut Pack) -> Result<()> {
        let mut hits: BTreeMap<(bool, String), Vec<usize>> = BTreeMap::new();
        for (path, line) in found {
            if files.contains(&path) {
                let elsewhere = !pack.definitions.contains(&path);
                hits.entry((elsewhere, path)).or_default().push(line);
            }
        }
        let mut tests: Vec<(String, String)> = Vec::new();
        for ((_, path), lines) in hits {
            let entries = self.defined_in(files, &path)?;
            let shown = self.shown_path(&path);
            let mut found: Vec<String> = entries
                .iter()
                .filter(|entry| {
                    entry.is_test && lines.iter().any(|line| entry.lines.contains(line))
                })
                .map(|entry| format!("- {shown}:{} {}", entry.lines.start(), entry.name))
                .collect();
            // Tests that are calls, such as `it("...")`, have no name here.
            if found.is_empty() && !entries.iter().any(|entry| entry.is_test) && is_test_file(&path)
            {
                found.push(format!("- {shown}"));
            }
            tests.extend(found.into_iter().map(|line| (path.clone(), line)));
            if tests.len() >= MAX_TESTS {
                tests.truncate(MAX_TESTS);
                break;
            }
        }
        let lines = tests.iter().map(|(_, line)| line);
        if pack.add_list("Tests that mention them:", lines) {
            pack.tests = tests.into_iter().map(|(path, _)| path).collect();
        }
        Ok(())
    }

    /// The files that changed most often in one of `commits` with `named`.
    fn add_related(&self, files: &Files, named: &[&str], commits: &[Vec<String>], pack: &mut Pack) {
        let mut together: BTreeMap<&str, usize> = BTreeMap::new();
        for changed in commits.iter().filter(|c| c.len() <= MAX_COMMIT_FILES) {
            for path in changed {
                *together.entry(path).or_default() += 1;
            }
        }
        together.retain(|path, count| *count > 1 && files.contains(path) && !named.contains(path));
        let mut together: Vec<_> = together.into_iter().collect();
        together.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        together.truncate(MAX_RELATED);
        let related = together.iter().map(|(path, _)| path.to_string());
        let lines = related
            .clone()
            .map(|path| format!("- {}", self.shown_path(&path)));
        if pack.add_list("Files that usually change with them:", lines) {
            pack.related = related.collect();
        }
    }
}

/// What `work` gives, and how long it took.
fn timed<T>(work: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    (work(), start.elapsed())
}

/// One line for each definition but the tests.
fn outline(entries: Vec<Entry>) -> Vec<String> {
    let entries = entries.iter().filter(|entry| !entry.is_test);
    let lines: Vec<OutlineLine> = entries
        .map(|entry| {
            let signature = entry.signature.as_deref();
            OutlineLine::new(
                entry.depth,
                &entry.lines,
                &entry.kind,
                &entry.name,
                signature,
            )
        })
        .collect();
    fit_outline(&lines, MAX_OUTLINE_LINES)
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
