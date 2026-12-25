//! The outline that goes below a print of a source file that had to be cut, so that
//! the model knows what the rest holds and at which lines.

use std::path::{Path, PathBuf};

use ocean_ast::{fit_outline, outline, Lang};
use ocean_protocol::Content;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::artifacts::SharedArtifacts;
use crate::tools::bash;
use crate::tools::path::resolve_against_cwd;

/// A file that is not longer needs no outline.
const SHORT_FILE_LINES: usize = 400;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LINES: usize = 150;
const MAX_BYTES: usize = 10_000;

/// The one file that a call of the built-in `read` or `bash` prints.
pub(crate) fn printed_file(tool: &str, args: &Value, cwd: &Path) -> Option<PathBuf> {
    match tool {
        "bash" => bash::printed_file(args, cwd),
        "read" => Some(resolve_against_cwd(Some(cwd), args.get("path")?.as_str()?)),
        _ => None,
    }
}

/// What to say below a cut print of the file at `path`. Nothing if it is no longer
/// source file, or if the chat of `store` got the outline of the same text before.
pub(crate) fn below_cut_print(path: &Path, store: &SharedArtifacts) -> Option<Content> {
    let lang = Lang::from_extension(path.extension()?.to_str()?)?;
    let file = std::fs::metadata(path).ok()?;
    if !file.is_file() || file.len() > MAX_FILE_BYTES {
        return None;
    }
    let source = std::fs::read_to_string(path).ok()?;
    let total = source.lines().count();
    if total <= SHORT_FILE_LINES {
        return None;
    }
    let lines = outline(&source, lang);
    if lines.is_empty() {
        return None;
    }
    let version = Sha256::new()
        .chain_update(path.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(&source)
        .finalize();
    if !store.lock().ok()?.is_new_outline(version.into()) {
        return None;
    }
    let mut limit = MAX_LINES;
    let shown = loop {
        let shown = fit_outline(&lines, limit).join("\n");
        if shown.len() <= MAX_BYTES {
            break shown;
        }
        limit = limit * MAX_BYTES / shown.len();
    };
    Some(Content::text(format!(
        "[outline of {}, {total} lines; each entry begins with its lines]\n{shown}\n",
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::new_shared;

    fn outline_of(name: &str, source: &str) -> Option<String> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(name);
        std::fs::write(&path, source).unwrap();
        let below = below_cut_print(&path, &new_shared())?;
        Some(below.as_text().unwrap().to_owned())
    }

    fn functions(count: usize, parameter: &str) -> String {
        (0..count)
            .map(|n| format!("fn part_{n}({parameter}: u8) {{\n}}\n\n"))
            .collect()
    }

    #[test]
    fn a_long_outline_stays_within_its_limits() {
        let text = outline_of("a.rs", &functions(300, "a")).unwrap();
        assert!(text.contains(", 900 lines;") && text.contains("\n448-449 fn part_149(a: u8)\n"));
        assert!(text.ends_with("\n… 150 more\n") && !text.contains("part_150("));

        let text = outline_of("a.rs", &functions(300, &"long".repeat(30))).unwrap();
        assert!(text.len() < MAX_BYTES + 300, "{}", text.len());
        assert!(text.contains("fn part_50(") && text.contains(" more\n"));
    }

    #[test]
    fn a_short_file_or_one_without_definitions_has_no_outline() {
        assert_eq!(outline_of("a.rs", &functions(133, "a")), None);
        assert_eq!(outline_of("a.log", &functions(300, "a")), None);
        assert_eq!(outline_of("a.json", &"[\n".repeat(900)), None);
        assert_eq!(outline_of("a.rs", &"// nothing\n".repeat(900)), None);
    }
}
