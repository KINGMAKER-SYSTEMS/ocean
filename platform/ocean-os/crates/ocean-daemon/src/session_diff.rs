//! What a session changed in its folder.
//!
//! Git compares the folder as it is now with the commit the session started at,
//! and the session's own record says which of the files its edit tools wrote.
//! What Git does not compare is shown as the recorded edits.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ocean_core::{
    DiffBase, DiffFile, FileChange, LineCounts, SessionDetail, SessionDiff, SessionToolContext,
};
use serde_json::Value;
use tokio::time::{timeout_at, Instant};

use crate::{filesystem::is_private_path, project_registry::bounded_git_output};

/// How long Git may take in all.
const GIT_DEADLINE: Duration = Duration::from_secs(10);
const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 300;
const MAX_PATCH_BYTES: usize = 256 * 1024;
const MAX_PATCHES_BYTES: usize = 2 * 1024 * 1024;
const PARALLEL_PATCHES: usize = 8;

const PRIVATE: &str = "not shown, because a file of this name may hold credentials";
const TOO_LARGE: &str = "too large to show";
const LEFT_OUT: &str = "left out, because the diff is too large or took too long";

/// What the comparison needs of a session.
pub(super) struct Work {
    folder: PathBuf,
    /// The commit its folder was at when it started.
    start: Option<String>,
    created: SystemTime,
    /// Each file its edit tools wrote, with those edits as lines of a diff.
    edits: BTreeMap<PathBuf, Vec<String>>,
}

impl Work {
    /// `None` when the session has no folder.
    pub(super) fn of(session: &SessionDetail) -> Option<Self> {
        let folder = session.cwd.as_ref().or(session.workspace_root.as_ref())?;
        let folder = settled(Path::new(folder));
        Some(Self {
            edits: recorded_edits(&session.tool_context, &folder),
            folder,
            start: session.git_commit.clone(),
            created: UNIX_EPOCH + Duration::from_millis(session.created_ms.max(0) as u64),
        })
    }

    /// The files that changed, with their diffs if `patches` asks for them.
    pub(super) async fn diff(self, patches: bool) -> SessionDiff {
        let work = Arc::new(self);
        let deadline = Instant::now() + GIT_DEADLINE;
        let mut diff = match timeout_at(deadline, work.clone().compare()).await {
            Ok(Ok((git, mut diff))) => {
                if patches {
                    // What is not done in time is left out below.
                    let _ = timeout_at(deadline, git.add_patches(&mut diff.files)).await;
                }
                diff
            }
            _ => {
                let folder = work.folder.clone();
                let mut diff = work.select(folder, Vec::new(), HashSet::new()).await;
                let reason = "Git could not compare this folder, so only the edit tools' own \
                              changes are listed.";
                diff.notes.insert(0, reason.into());
                diff
            }
        };
        fit(&mut diff.files);
        diff
    }

    async fn compare(self: Arc<Self>) -> Result<(Git, SessionDiff), String> {
        let git = Git::open(&self.folder, self.start.as_deref()).await?;
        let mut files = git.changed().await?;
        files.extend(git.untracked().await?);
        let edited: Vec<String> = self
            .edits
            .keys()
            .map(|path| name_in(&git.root, path))
            .filter(|name| Path::new(name).is_relative())
            .collect();
        let tracked = git.tracked(&edited).await?;
        let mut diff = self.select(git.root.clone(), files, tracked).await;
        diff.base = git.base.clone();
        Ok((git, diff))
    }

    async fn select(
        self: Arc<Self>,
        root: PathBuf,
        files: Vec<DiffFile>,
        tracked: HashSet<String>,
    ) -> SessionDiff {
        tokio::task::spawn_blocking(move || self.selection(&root, files, &tracked))
            .await
            .unwrap_or_default()
    }

    /// Picks what belongs to the session out of the `files` Git lists, and adds
    /// what its edit tools wrote besides. Of the latter, `tracked` files are
    /// again as they were.
    fn selection(
        &self,
        root: &Path,
        mut files: Vec<DiffFile>,
        tracked: &HashSet<String>,
    ) -> SessionDiff {
        let mut edited: BTreeMap<String, &Vec<String>> = self
            .edits
            .iter()
            .map(|(path, edits)| (name_in(root, path), edits))
            .collect();
        let mut older = 0;
        files.retain_mut(|file| {
            let former = file.renamed_from.as_ref();
            let former = former.and_then(|name| edited.remove(name));
            file.by_session = edited.remove(&file.path).or(former).is_some();
            let belongs = file.by_session || !self.predates(&root.join(&file.path));
            older += usize::from(!belongs);
            belongs
        });
        edited.retain(|name, _| !tracked.contains(name) && root.join(name).exists());
        files.extend(edited.iter().map(|(name, edits)| recorded(name, edits)));
        files.sort_by(|a, b| (!a.by_session, &a.path).cmp(&(!b.by_session, &b.path)));

        let mut notes = Vec::new();
        if files.len() > MAX_FILES {
            notes.push(format!(
                "Only the first {MAX_FILES} of {} files are listed.",
                files.len()
            ));
            files.truncate(MAX_FILES);
        }
        if older > 0 {
            notes.push(format!(
                "Left out: {older} other changed {}, last written before this session.",
                if older == 1 { "file" } else { "files" }
            ));
        }
        for file in &mut files {
            let private = |name: &String| is_private_path(Path::new(name));
            if private(&file.path) || file.renamed_from.as_ref().is_some_and(private) {
                file.patch.clear();
                file.note = Some(PRIVATE.into());
            } else if file.lines.is_none() && file.note.is_none() {
                read_new(&root.join(&file.path), file);
            }
        }
        SessionDiff {
            root: root.display().to_string(),
            base: None,
            files,
            notes,
        }
    }

    /// Whether the file was last written before the session. A deleted one has
    /// no date and counts as changed since.
    fn predates(&self, path: &Path) -> bool {
        path.symlink_metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < self.created)
    }
}

/// Whether Git counted lines of which there is no diff, nor a reason why.
fn lacks_patch(file: &DiffFile) -> bool {
    let differs = file
        .lines
        .is_some_and(|lines| lines != LineCounts::default());
    differs && file.patch.is_empty() && file.note.is_none()
}

/// Says where a diff is missing, and drops those the answer has no room for.
fn fit(files: &mut [DiffFile]) {
    let mut room = MAX_PATCHES_BYTES;
    for file in files {
        if lacks_patch(file) || file.patch.len() > room {
            file.patch.clear();
            file.note = Some(LEFT_OUT.into());
        }
        room -= file.patch.len();
    }
}

fn listed(path: &str, change: FileChange) -> DiffFile {
    DiffFile {
        path: path.to_string(),
        renamed_from: None,
        change,
        by_session: false,
        lines: None,
        patch: String::new(),
        note: None,
    }
}

/// How Git names `path`: from the root on, with slashes. A file outside keeps
/// its whole path.
fn name_in(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(inside) => {
            let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
            parts.join("/")
        }
        Err(_) => path.display().to_string(),
    }
}

/// `path` without symbolic links, as far as it exists.
fn settled(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => settled(folder).join(name),
        _ => path.to_path_buf(),
    }
}

fn recorded_edits(rows: &[SessionToolContext], folder: &Path) -> BTreeMap<PathBuf, Vec<String>> {
    let mut unanswered: HashMap<&str, VecDeque<&SessionToolContext>> = HashMap::new();
    let mut edits: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for row in rows {
        let calls = unanswered.entry(&row.tool_call_id).or_default();
        if row.kind == "call" {
            calls.push_back(row);
        } else if let Some(call) = calls.pop_front().filter(|_| row.is_error != Some(true)) {
            for (path, lines) in written_by(call, &row.text) {
                edits
                    .entry(settled(&folder.join(path)))
                    .or_default()
                    .push(lines);
            }
        }
    }
    edits
}

/// The files a successful call wrote, each with the change as lines of a diff.
fn written_by(call: &SessionToolContext, result: &str) -> Vec<(String, String)> {
    let argument = |name: &str| {
        let value = call.arguments.as_ref().and_then(|args| args[name].as_str());
        value.unwrap_or_default().to_string()
    };
    match call.tool_name.as_str() {
        "write" => vec![(argument("path"), rows('+', &argument("content")))],
        "edit" => vec![(
            argument("path"),
            rows('-', &argument("old_string")) + &rows('+', &argument("new_string")),
        )],
        "hashline_edit" => {
            let mut files: Vec<(String, String)> = Vec::new();
            for line in argument("patch").lines() {
                let header = line.trim_end().strip_prefix('[').and_then(|line| {
                    let (path, _hash) = line.strip_suffix(']')?.rsplit_once('#')?;
                    Some(path.to_string())
                });
                if let Some(path) = header {
                    files.push((path, String::new()));
                } else if let Some((_, lines)) = files.last_mut() {
                    let sigil = if line.starts_with('+') { "" } else { " " };
                    lines.push_str(&format!("{sigil}{line}\n"));
                }
            }
            files
        }
        // It applies a preview, so the call says nothing about the change.
        "ast_edit_apply" => serde_json::from_str::<Value>(result)
            .ok()
            .and_then(|result| result["path"].as_str().map(str::to_string))
            .map(|path| (path, " rewritten by ast_edit\n".to_string()))
            .into_iter()
            .collect(),
        // A rename may touch files the call does not name.
        "lsp" if result.starts_with("renamed ") => result
            .lines()
            .skip(1)
            .filter_map(|line| line.rsplit_once(": "))
            .map(|(path, edits)| (path.to_string(), format!(" lsp rename, {edits}\n")))
            .collect(),
        _ => Vec::new(),
    }
}

fn rows(sigil: char, text: &str) -> String {
    text.lines()
        .map(|line| format!("{sigil}{line}\n"))
        .collect()
}

/// A file Git does not compare, as the session's edits describe it.
fn recorded(name: &str, edits: &[String]) -> DiffFile {
    let mut file = listed(name, FileChange::Modified);
    file.by_session = true;
    for (n, edit) in edits.iter().enumerate() {
        let header = format!("@@ edit {} of {} @@\n", n + 1, edits.len());
        file.patch.push_str(&header);
        file.patch.push_str(edit);
    }
    let note = if file.patch.len() > MAX_PATCH_BYTES {
        file.patch.clear();
        TOO_LARGE
    } else {
        "not compared by Git, so each edit is shown as it was made"
    };
    file.note = Some(note.into());
    file
}

/// Fills in a file that is new to Git, whose whole text is the change.
fn read_new(path: &Path, file: &mut DiffFile) {
    let note = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => "a folder with its own Git repository",
        Ok(meta) if meta.is_symlink() => "a symbolic link",
        Ok(meta) if meta.is_file() && meta.len() > MAX_PATCH_BYTES as u64 => TOO_LARGE,
        Ok(meta) if meta.is_file() => match std::fs::read(path) {
            Ok(bytes) if bytes.iter().take(8_000).any(|byte| *byte == 0) => "a binary file",
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let added = text.lines().count() as u64;
                file.lines = Some(LineCounts { added, removed: 0 });
                if added > 0 {
                    file.patch = format!("@@ -0,0 +1,{added} @@\n{}", rows('+', &text));
                }
                return;
            }
            Err(_) => "could not be read",
        },
        _ => "could not be read",
    };
    file.note = Some(note.into());
}

/// A repository, and the commit its files are compared with.
#[derive(Clone)]
struct Git {
    root: PathBuf,
    base: Option<DiffBase>,
    /// The base commit, or the empty tree in a repository without one.
    tree: String,
}

const COMPARE: [&str; 7] = [
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--ignore-submodules=dirty",
    "--find-renames",
    "-z",
];

impl Git {
    async fn open(folder: &Path, start: Option<&str>) -> Result<Self, String> {
        let root = line(run(folder, &["rev-parse", "--show-toplevel"]).await?);
        let root = settled(Path::new(&root));
        // The session may have moved to another branch since: then the work of
        // that branch is not its own, and the commit both share is the base.
        let mut base = None;
        if let Some(start) =
            start.filter(|commit| commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            if let Ok(shared) = run(&root, &["merge-base", start, "HEAD"]).await {
                let commit = line(shared);
                base = Some(DiffBase {
                    session_start: commit.starts_with(start),
                    commit,
                });
            }
        }
        if base.is_none() {
            if let Ok(head) = run(&root, &["rev-parse", "--verify", "--quiet", "HEAD"]).await {
                base = Some(DiffBase {
                    commit: line(head),
                    session_start: false,
                });
            }
        }
        let tree = match &base {
            Some(base) => base.commit.clone(),
            None => line(run(&root, &["hash-object", "-t", "tree", "--stdin"]).await?),
        };
        Ok(Self { root, base, tree })
    }

    /// Tracked files that differ from the base.
    async fn changed(&self) -> Result<Vec<DiffFile>, String> {
        let only_list = ["--raw", "--numstat", self.tree.as_str(), "--"];
        let args = [&COMPARE[..], &only_list].concat();
        Ok(parse_changed(&run(&self.root, &args).await?))
    }

    /// Files that are new to Git, by name alone.
    async fn untracked(&self) -> Result<Vec<DiffFile>, String> {
        let args = ["ls-files", "--others", "--exclude-standard", "-z"];
        let names = names(&run(&self.root, &args).await?);
        Ok(names
            .iter()
            .map(|name| listed(name, FileChange::Added))
            .collect())
    }

    /// Which of `paths` Git tracks.
    async fn tracked(&self, paths: &[String]) -> Result<HashSet<String>, String> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend(paths.iter().map(String::as_str));
        Ok(names(&run(&self.root, &args).await?))
    }

    async fn patch(&self, file: &DiffFile) -> Result<String, String> {
        let one_file = [self.tree.as_str(), "--", file.path.as_str()];
        let mut args = [&COMPARE[..], &one_file].concat();
        args.extend(file.renamed_from.as_deref());
        let output = git_output(&self.root, &args, MAX_PATCH_BYTES).await?;
        let text = String::from_utf8_lossy(&output);
        Ok(text
            .find("\n@@ ")
            .map_or(String::new(), |header| text[header + 1..].to_string()))
    }

    async fn add_patches(&self, files: &mut [DiffFile]) {
        let mut size = 0;
        for group in files.chunks_mut(PARALLEL_PATCHES) {
            let mut patches = tokio::task::JoinSet::new();
            for (index, file) in group.iter().enumerate() {
                if lacks_patch(file) {
                    let (git, file) = (self.clone(), file.clone());
                    patches.spawn(async move { (index, git.patch(&file).await) });
                }
            }
            while let Some(done) = patches.join_next().await {
                if let Ok((index, Ok(patch))) = done {
                    group[index].patch = patch;
                }
            }
            size += group.iter().map(|file| file.patch.len()).sum::<usize>();
            if size > MAX_PATCHES_BYTES {
                break;
            }
        }
    }
}

async fn run(folder: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_output(folder, args, MAX_LIST_BYTES).await
}

async fn git_output(folder: &Path, args: &[&str], max_bytes: usize) -> Result<Vec<u8>, String> {
    let quiet = [
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
    ];
    let output = bounded_git_output(quiet.iter().chain(args), folder, max_bytes).await?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err("git reported a failure".into())
    }
}

fn line(output: Vec<u8>) -> String {
    String::from_utf8_lossy(&output).trim_end().to_string()
}

fn names(output: &[u8]) -> HashSet<String> {
    String::from_utf8_lossy(output)
        .split_terminator('\0')
        .map(str::to_string)
        .collect()
}

/// Reads `git diff --raw --numstat -z`: one record per file with its status,
/// then one per file with its line counts. A renamed file has two names in each.
fn parse_changed(output: &[u8]) -> Vec<DiffFile> {
    let output = String::from_utf8_lossy(output);
    let mut fields = output.split_terminator('\0');
    let mut files: Vec<DiffFile> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    while let Some(field) = fields.next() {
        if let Some(raw) = field.strip_prefix(':') {
            let status = raw.rsplit(' ').next().unwrap_or_default();
            let mut path = fields.next().unwrap_or_default();
            let mut renamed_from = None;
            if status.starts_with('R') {
                renamed_from = Some(path.to_string());
                path = fields.next().unwrap_or_default();
            }
            let change = match status {
                "A" => FileChange::Added,
                "D" => FileChange::Deleted,
                _ => FileChange::Modified,
            };
            places.insert(path, files.len());
            files.push(DiffFile {
                renamed_from,
                ..listed(path, change)
            });
            continue;
        }
        let mut counts = field.splitn(3, '\t');
        let mut count = || counts.next()?.parse().ok();
        let lines = (count(), count());
        let mut path = counts.next().unwrap_or_default();
        if path.is_empty() {
            path = fields.nth(1).unwrap_or_default();
        }
        let Some(file) = places.get(path).map(|place| &mut files[*place]) else {
            continue;
        };
        match lines {
            (Some(added), Some(removed)) => {
                file.lines = Some(LineCounts { added, removed });
                let untouched = file.change == FileChange::Modified && file.renamed_from.is_none();
                if untouched && added + removed == 0 {
                    file.note = Some("only its permissions changed".into());
                }
            }
            _ => file.note = Some("a binary file".into()),
        }
    }
    files
}

#[cfg(test)]
#[path = "../tests/session_inspect/diff.rs"]
mod tests;
