//! What a server wants to change in the project. Every file is read and its new text
//! worked out before anything is written.

use std::path::{Path, PathBuf};

use ocean_runtime::tools::save::Found;
use serde_json::Value;

use crate::client::{byte_col_from_utf16, path_from_uri};

/// A file as a server wants it.
#[derive(Debug, Clone)]
pub(crate) struct Edited {
    /// What the server calls it.
    pub(crate) name: PathBuf,
    pub(crate) edits: usize,
    pub(crate) found: Found,
    pub(crate) text: String,
}

impl Edited {
    pub(crate) fn before(&self) -> &str {
        self.found.text().unwrap_or_default()
    }

    /// The file, and the text in which the server has to have counted.
    pub(crate) fn counted_in(&self) -> (&Path, &str) {
        (&self.name, self.before())
    }
}

/// What [`save_all`](ocean_runtime::tools::save::save_all) takes.
pub(crate) fn to_save(change: Vec<Edited>) -> Vec<(Found, String)> {
    let files = change.into_iter();
    files.map(|file| (file.found, file.text)).collect()
}

/// The files that a WorkspaceEdit changes, none for `null`. A person says yes to a change
/// of this `project`, so one that reaches out of it is refused.
pub(crate) async fn edited_files(edit: &Value, project: &Path) -> Result<Vec<Edited>, String> {
    let change = prepare(&collect(edit)?).await?;
    match change
        .iter()
        .find(|file| !file.found.path().starts_with(project))
    {
        Some(file) => Err(outside(&file.name, project)),
        None => Ok(change),
    }
}

pub(crate) fn outside(file: &Path, project: &Path) -> String {
    let (file, project) = (file.display(), project.display());
    format!("{file} is outside of the project {project}")
}

/// One text edit: (start_line, start_col_utf16, end_line, end_col_utf16, new_text).
type Edit = (u32, u32, u32, u32, String);

/// Flatten a WorkspaceEdit (`changes` or `documentChanges`) to per-file edits.
fn collect(edit: &Value) -> Result<Vec<(PathBuf, Vec<Edit>)>, String> {
    let mut out: Vec<(PathBuf, Vec<Edit>)> = Vec::new();
    let mut push = |uri: &str, arr: &[Value]| -> Result<(), String> {
        let path = path_from_uri(uri).ok_or_else(|| format!("bad uri {uri}"))?;
        let mut edits = Vec::new();
        for e in arr {
            let range = e.get("range").ok_or("edit missing range")?;
            let get = |p: &Value, k: &str, k2: &str| -> Result<u32, String> {
                p.get(k)
                    .and_then(|x| x.get(k2))
                    .and_then(|x| x.as_u64())
                    .map(|x| x as u32)
                    .ok_or_else(|| "bad range".to_string())
            };
            edits.push((
                get(range, "start", "line")?,
                get(range, "start", "character")?,
                get(range, "end", "line")?,
                get(range, "end", "character")?,
                e.get("newText")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string(),
            ));
        }
        out.push((path, edits));
        Ok(())
    };
    if let Some(changes) = edit.get("changes").and_then(|c| c.as_object()) {
        for (uri, arr) in changes {
            push(uri, arr.as_array().map(|a| a.as_slice()).unwrap_or(&[]))?;
        }
    }
    if let Some(doc_changes) = edit.get("documentChanges").and_then(|c| c.as_array()) {
        for dc in doc_changes {
            // Only TextDocumentEdit is supported; file create/rename/delete ops
            // are refused loudly rather than half-applied.
            if dc.get("kind").is_some() {
                return Err(
                    "it would create, rename or delete files, which is not supported".into(),
                );
            }
            let uri = dc
                .get("textDocument")
                .and_then(|t| t.get("uri"))
                .and_then(|u| u.as_str())
                .ok_or("documentChange missing uri")?;
            push(
                uri,
                dc.get("edits")
                    .and_then(|e| e.as_array())
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]),
            )?;
        }
    }
    Ok(out)
}

/// Read and validate every file before any workspace edit is written.
async fn prepare(per_file: &[(PathBuf, Vec<Edit>)]) -> Result<Vec<Edited>, String> {
    let mut prepared: Vec<Edited> = Vec::with_capacity(per_file.len());
    for (path, edits) in per_file {
        let failed = |e| format!("read {}: {e}", path.display());
        let shown = path.display().to_string();
        let found = Found::at(path, shown).await.map_err(failed)?;
        let same = |file: &&mut Edited| file.found.path() == found.path();
        if let Some(file) = prepared.iter_mut().find(same) {
            // Repeated entries use the preceding entry's resulting text and
            // coordinates, just as sequential application did before staging.
            file.text = edited_text(path, &file.text, edits)?;
            file.edits += edits.len();
        } else {
            let text = edited_text(path, found.text().map_err(failed)?, edits)?;
            prepared.push(Edited {
                name: path.clone(),
                edits: edits.len(),
                found,
                text,
            });
        }
    }
    Ok(prepared)
}

/// Compute one file's new text, applying edits last-first so earlier offsets
/// stay valid. This function never writes to disk.
fn edited_text(path: &Path, text: &str, edits: &[Edit]) -> Result<String, String> {
    // Byte offset of each line start.
    let mut line_starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let offset = |line: u32, chr: u32| -> Result<usize, String> {
        let ls = *line_starts
            .get(line as usize)
            .ok_or_else(|| format!("edit line {line} out of range in {}", path.display()))?;
        let line_str = text[ls..].split('\n').next().unwrap_or("");
        Ok(ls + byte_col_from_utf16(line_str, chr))
    };
    let mut spans: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
    for (sl, sc, el, ec, new_text) in edits {
        if (sl, sc) > (el, ec) {
            return Err(format!("reversed edit range in {}", path.display()));
        }
        spans.push((offset(*sl, *sc)?, offset(*el, *ec)?, new_text));
    }
    // Of two texts that go into the same place, the first one comes first.
    spans.reverse();
    spans.sort_by_key(|(start, end, _)| std::cmp::Reverse((*start, *end)));
    // Overlapping edits would corrupt the file — refuse.
    for w in spans.windows(2) {
        if w[1].1 > w[0].0 {
            return Err(format!("overlapping edits in {}", path.display()));
        }
    }
    let mut out = text.to_string();
    for (start, end, new_text) in spans {
        out.replace_range(start..end, new_text);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::uri_for;
    use ocean_runtime::round_listener::RoundListener;
    use ocean_runtime::tools::save::save_all;
    use ocean_runtime::ToolProgress;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn workspace_edit_shapes_are_collected() {
        let changes = json!({ "changes": { "file:///w/a.rs": [
            { "range": { "start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6} }, "newText": "bar" }
        ]}});
        let per_file = collect(&changes).unwrap();
        assert_eq!(per_file.len(), 1);
        assert_eq!(per_file[0].1.len(), 1);

        let doc_changes = json!({ "documentChanges": [{
            "textDocument": { "uri": "file:///w/a.rs", "version": 2 },
            "edits": [{ "range": { "start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3} }, "newText": "baz" }]
        }]});
        assert_eq!(collect(&doc_changes).unwrap()[0].1.len(), 1);

        // Resource ops are refused, not half-applied.
        let with_rename_file = json!({ "documentChanges": [{ "kind": "rename", "oldUri": "file:///a", "newUri": "file:///b" }]});
        assert!(collect(&with_rename_file).is_err());
    }

    #[test]
    fn edited_text_applies_non_overlapping_edits_on_different_lines() {
        // Pure string computation: the path only ever appears in messages,
        // so nothing on disk is read or written.
        let path = Path::new("/w/a.rs");
        let text = "fn foo() {}\nfoo();\n";
        // Server order is first-line-first; application is last-first, so the
        // earlier offsets stay valid without recomputing them.
        let edits = [
            (0, 3, 0, 6, "bar".to_string()),
            (1, 0, 1, 3, "bar".to_string()),
        ];
        assert_eq!(
            edited_text(path, text, &edits).unwrap(),
            "fn bar() {}\nbar();\n"
        );
    }

    #[test]
    fn edited_text_applies_two_edits_on_one_line() {
        let path = Path::new("/w/a.rs");
        let text = "foo + foo\n";
        // Both `foo`s are renamed in one pass; the later edit is applied
        // first, leaving the earlier offset untouched.
        let edits = [
            (0, 0, 0, 3, "alpha".to_string()),
            (0, 6, 0, 9, "beta".to_string()),
        ];
        assert_eq!(edited_text(path, text, &edits).unwrap(), "alpha + beta\n");
    }

    #[test]
    fn edited_text_maps_utf16_columns_after_multibyte_chars() {
        let path = Path::new("/w/a.rs");
        // 'é' is 2 bytes / 1 UTF-16 unit and '😀' is 4 bytes / 2 UTF-16
        // units, so `old` sits at UTF-16 columns 18..21 but byte columns
        // 21..24: a byte-column bug would slice into `use`.
        let text = "let é = \"😀\"; use old;\n";
        let edits = [(0, 18, 0, 21, "new".to_string())];
        assert_eq!(
            edited_text(path, text, &edits).unwrap(),
            "let é = \"😀\"; use new;\n"
        );
    }

    #[test]
    fn edited_text_rejects_out_of_range_line() {
        let path = Path::new("/w/a.rs");
        // Two content lines plus a trailing newline: line 2 is the empty
        // final line, line 3 does not exist.
        let text = "foo();\nbar();\n";
        let edits = [(3, 0, 3, 3, "x".to_string())];
        let err = edited_text(path, text, &edits).unwrap_err();
        assert!(err.contains("out of range"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }

    #[test]
    fn edited_text_rejects_reversed_range() {
        let path = Path::new("/w/a.rs");
        let text = "abcdef\n";
        // Start after end on one line, and start line after end line.
        for (sl, sc, el, ec) in [(0, 4, 0, 2), (1, 0, 0, 2)] {
            let edits = [(sl, sc, el, ec, "X".to_string())];
            let err = edited_text(path, text, &edits).unwrap_err();
            assert!(err.contains("reversed"), "{err}");
            assert!(err.contains(&path.display().to_string()), "{err}");
        }
    }

    #[test]
    fn edited_text_rejects_overlapping_edits() {
        let path = Path::new("/w/a.rs");
        let text = "abcdef\n";
        let edits = [(0, 0, 0, 4, "X".to_string()), (0, 2, 0, 6, "Y".to_string())];
        let err = edited_text(path, text, &edits).unwrap_err();
        assert!(err.contains("overlapping"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }

    #[tokio::test]
    async fn apply_edits_rewrites_disk_last_first() {
        let dir = std::env::temp_dir().join(format!("ocean-lsp-apply-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Disk-backed fixtures also need filenames accepted by Windows.
        let file = dir.join("café #100%20.rs");
        std::fs::write(&file, "fn foo() {}\nfoo();\n").unwrap();
        // Rename both `foo`s → `bar` through a server WorkspaceEdit URI.
        let uri = uri_for(&file);
        let changes = json!({ "changes": { uri: [
            { "range": { "start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6} }, "newText": "bar" },
            { "range": { "start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3} }, "newText": "bar" }
        ]}});
        let per_file = collect(&changes).unwrap();
        assert_eq!(per_file[0].0, file);
        let prepared = prepare(&per_file).await.unwrap();
        save_all(to_save(prepared), &ToolProgress::default())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn bar() {}\nbar();\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn repeated_targets_apply_to_staged_text() {
        let dir = std::env::temp_dir().join(format!("ocean-lsp-repeated-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("repeated.rs");
        let other = dir.join("other.rs");
        for (replacement, end_col, expected) in [("A", 2, "AbC"), ("Alpha", 6, "AlphabC")] {
            std::fs::write(&file, "abc").unwrap();
            std::fs::write(&other, "old").unwrap();
            let uri = uri_for(&file);
            let edit = json!({ "documentChanges": [
                { "textDocument": { "uri": uri, "version": null }, "edits": [
                    { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1} }, "newText": replacement }
                ]},
                { "textDocument": { "uri": uri_for(&other), "version": null }, "edits": [
                    { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3} }, "newText": "new" }
                ]},
                { "textDocument": { "uri": uri, "version": null }, "edits": [
                    { "range": { "start": {"line": 0, "character": end_col}, "end": {"line": 0, "character": end_col + 1} }, "newText": "C" }
                ]}
            ]});
            let per_file = collect(&edit).unwrap();
            let prepared = prepare(&per_file).await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "abc");
            assert_eq!(std::fs::read_to_string(&other).unwrap(), "old");
            assert_eq!(prepared.len(), 2);
            save_all(to_save(prepared), &ToolProgress::default())
                .await
                .unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
            assert_eq!(std::fs::read_to_string(&other).unwrap(), "new");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn repeated_target_invalid_after_staging_leaves_all_files_untouched() {
        let dir =
            std::env::temp_dir().join(format!("ocean-lsp-repeated-invalid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("repeated.rs");
        let other = dir.join("other.rs");
        std::fs::write(&file, "abc\nxyz").unwrap();
        std::fs::write(&other, "old").unwrap();
        // The first entry removes line 1. A later entry must validate against
        // that staged text, rather than accepting line 1 from the original.
        let err = prepare(&[
            (file.clone(), vec![(0, 0, 1, 3, "abc".into())]),
            (other.clone(), vec![(0, 0, 0, 3, "new".into())]),
            (file.clone(), vec![(1, 0, 1, 3, "XYZ".into())]),
        ])
        .await
        .unwrap_err();
        assert!(err.contains("out of range"), "{err}");
        assert!(err.contains(&file.display().to_string()), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "abc\nxyz");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn workspace_preflight_failure_leaves_all_files_untouched() {
        let dir = std::env::temp_dir().join(format!("ocean-lsp-preflight-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.rs");
        let second = dir.join("second.rs");
        let missing = dir.join("missing.rs");
        std::fs::write(&first, "foo();\n").unwrap();
        std::fs::write(&second, "abcdef\n").unwrap();
        let valid = vec![(0, 0, 0, 3, "longer_name".into())];
        let cases = vec![
            (
                second.clone(),
                vec![(0, 0, 0, 4, "X".into()), (0, 2, 0, 6, "Y".into())],
                "overlapping",
            ),
            (
                second.clone(),
                vec![(2, 0, 2, 1, "X".into())],
                "out of range",
            ),
            (second.clone(), vec![(0, 4, 0, 2, "X".into())], "reversed"),
            (second.clone(), vec![(1, 0, 0, 2, "X".into())], "reversed"),
            (missing.clone(), valid.clone(), "read"),
        ];
        for (path, edits, expected) in cases {
            let err = prepare(&[(first.clone(), valid.clone()), (path.clone(), edits)])
                .await
                .unwrap_err();
            assert!(err.contains(expected), "{err}");
            assert!(err.contains(&path.display().to_string()), "{err}");
            assert_eq!(std::fs::read_to_string(&first).unwrap(), "foo();\n");
            assert_eq!(std::fs::read_to_string(&second).unwrap(), "abcdef\n");
            assert!(!missing.exists());
        }
        // A valid multi-file edit is staged without writes, then committed.
        let prepared = prepare(&[
            (first.clone(), valid),
            (second.clone(), vec![(0, 0, 0, 6, "renamed".into())]),
        ])
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "foo();\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "abcdef\n");
        save_all(to_save(prepared), &ToolProgress::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "longer_name();\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "renamed\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A rename is made in all files or in none.
    #[tokio::test]
    async fn a_file_that_cannot_be_written_keeps_the_others_as_they_are() {
        let dir =
            std::env::temp_dir().join(format!("ocean-lsp-write-failure-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = ["first.rs", "second.rs", "third.rs"].map(|name| dir.join(name));
        for path in &files {
            std::fs::write(path, "foo").unwrap();
        }
        let edits = files
            .clone()
            .map(|path| (path, vec![(0, 0, 0, 3, "bar".into())]));
        let prepared = prepare(&edits).await.unwrap();
        // This also fails when the tests run as root.
        std::fs::remove_file(&files[2]).unwrap();
        std::fs::create_dir(&files[2]).unwrap();
        #[derive(Default)]
        struct Written(Mutex<Vec<PathBuf>>);
        impl RoundListener for Written {
            fn wrote(&self, path: &Path) {
                self.0.lock().unwrap().push(path.to_owned());
            }
        }
        let written = Arc::new(Written::default());
        let progress = ToolProgress::heard_by(vec![written.clone()]);
        let error = save_all(to_save(prepared), &progress)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&files[2].display().to_string()), "{error}");
        assert!(error.contains("nothing was written"), "{error}");
        for path in &files[..2] {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "foo");
        }
        assert!(written.0.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn overlapping_edits_are_refused() {
        let dir = std::env::temp_dir().join(format!("ocean-lsp-overlap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "abcdef\n").unwrap();
        let edits: Vec<Edit> = vec![(0, 0, 0, 4, "X".into()), (0, 2, 0, 6, "Y".into())];
        let err = prepare(&[(file.clone(), edits)]).await.unwrap_err();
        assert!(err.contains("overlapping"), "{err}");
        // File untouched on refusal.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "abcdef\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Import and formatting edits often go into the same place.
    #[test]
    fn edited_text_keeps_the_order_of_texts_for_one_place() {
        let insert = |text: &str| (0, 0, 0, 0, text.to_string());
        let replace = (0, 0, 0, 1, "X".to_string());
        for edits in [
            [insert("1"), insert("2"), replace.clone()],
            [replace, insert("1"), insert("2")],
        ] {
            let text = edited_text(Path::new("/w/a.rs"), "abc\n", &edits).unwrap();
            assert_eq!(text, "12Xbc\n");
        }
    }

    #[tokio::test]
    async fn a_change_that_reaches_out_of_the_project_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let around = folder.path().canonicalize().unwrap();
        let project = around.join("project");
        std::fs::create_dir(&project).unwrap();
        for file in [around.join("a.rs"), project.join("b.rs")] {
            std::fs::write(file, "abc\n").unwrap();
        }
        let edits = json!([{ "newText": "X", "range": {
            "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 }
        }}]);
        let change = |files: &[&Path]| {
            let changes = files.iter().map(|file| (uri_for(file), edits.clone()));
            json!({ "changes": changes.collect::<serde_json::Map<_, _>>() })
        };
        let (inside, outside) = (project.join("b.rs"), around.join("a.rs"));
        let both = change(&[&inside, &outside]);
        let error = edited_files(&both, &project).await.unwrap_err();
        assert!(error.contains("a.rs is outside of the project"), "{error}");
        let files = edited_files(&change(&[&inside]), &project).await.unwrap();
        assert_eq!((files.len(), &*files[0].text), (1, "Xbc\n"));
        assert!(edited_files(&Value::Null, &project)
            .await
            .unwrap()
            .is_empty());

        #[cfg(unix)]
        {
            let link = project.join("link.rs");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(edited_files(&change(&[&link]), &project).await.is_err());
        }
    }
}
