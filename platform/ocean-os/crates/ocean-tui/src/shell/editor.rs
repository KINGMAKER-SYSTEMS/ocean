//! A single editable text buffer / tab.
use crate::shell::git::Mark;
use crate::shell::highlight::{Highlighter, StyledLine};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

mod on_disk;

pub use on_disk::Conflict;

/// "812 B", "11.3 KiB" or "2.0 MiB".
pub(crate) fn size_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub struct EditorTab {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll: usize,
    pub dirty: bool,
    /// Top visual row for prose soft-wrap mode.
    pub visual_scroll: usize,
    /// Left terminal-cell offset for unwrapped source-code mode.
    pub horizontal_scroll: usize,
    /// Pretty, read-only Markdown projection for this tab. The source buffer
    /// remains authoritative and is never rewritten by preview rendering.
    pub markdown_preview: bool,
    /// Read-only image file tab. Binary bytes are never loaded into or saved from
    /// the text buffer.
    pub image_preview: bool,
    /// Peek mode: file-summary header + read-only preview on first open. Enter
    /// commits to full edit; Esc closes the tab. Always false for image tabs.
    pub peek: bool,
    /// Top wrapped row in Markdown preview mode; independent from source scroll.
    pub preview_scroll: usize,
    pub highlighted: Vec<StyledLine>,
    pub git_lines: HashMap<usize, Mark>,
    // incremental-highlight bookkeeping: edits re-highlight only the touched
    // line(s); a full pass runs once you pause (fixes multi-line constructs).
    needs_full_hl: bool,
    last_edit: Option<Instant>,
    on_disk: on_disk::OnDisk,
    /// Why the file could not be saved or read again.
    pub problem: Option<String>,
    pub conflict: Option<Conflict>,
}

impl EditorTab {
    pub fn open(path: PathBuf, hl: &Highlighter) -> std::io::Result<Self> {
        let (text, on_disk) = on_disk::read_text(&path)?;
        let text = text.unwrap_or_default();
        let lines: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.split('\n').map(|s| s.to_string()).collect()
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string();
        let mut highlighted = hl.highlight(&text, &ext);
        // keep the highlight cache row-aligned with `lines` (a file ending in
        // \n yields one fewer syntect row than split lines)
        highlighted.resize(lines.len().max(1), Vec::new());
        Ok(Self {
            path,
            lines,
            cursor_row: 0,
            cursor_col: 0,
            scroll: 0,
            dirty: false,
            visual_scroll: 0,
            horizontal_scroll: 0,
            markdown_preview: false,
            image_preview: false,
            peek: true,
            preview_scroll: 0,
            highlighted,
            git_lines: HashMap::new(),
            needs_full_hl: false,
            last_edit: None,
            on_disk,
            problem: None,
            conflict: None,
        })
    }

    /// Construct a read-only image tab without ever decoding binary bytes as
    /// editable UTF-8. Kitty normalization/placement happens at draw time.
    pub fn open_image(path: PathBuf) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(&path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "image path is not a file",
            ));
        }
        Ok(Self {
            path,
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            scroll: 0,
            dirty: false,
            visual_scroll: 0,
            horizontal_scroll: 0,
            markdown_preview: false,
            image_preview: true,
            peek: false,
            preview_scroll: 0,
            highlighted: vec![Vec::new()],
            git_lines: HashMap::new(),
            needs_full_hl: false,
            last_edit: None,
            on_disk: on_disk::OnDisk::default(),
            problem: None,
            conflict: None,
        })
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "untitled".into())
    }

    pub fn ext(&self) -> String {
        self.path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string()
    }

    /// Human-readable language name from the file extension.
    pub fn language(&self) -> &'static str {
        match self.ext().as_str() {
            "rs" => "Rust",
            "ts" | "tsx" => "TypeScript",
            "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
            "py" | "pyi" | "pyx" => "Python",
            "md" | "mdx" | "markdown" => "Markdown",
            "json" | "jsonc" => "JSON",
            "toml" => "TOML",
            "yaml" | "yml" => "YAML",
            "html" | "htm" => "HTML",
            "css" | "scss" | "less" => "CSS",
            "sh" | "bash" | "zsh" => "Shell",
            "sql" => "SQL",
            "go" => "Go",
            "c" | "h" => "C",
            "cpp" | "hpp" | "cc" | "hh" | "cxx" | "hxx" => "C++",
            "java" => "Java",
            "rb" => "Ruby",
            "swift" => "Swift",
            "kt" | "kts" => "Kotlin",
            "lua" => "Lua",
            "zig" => "Zig",
            "nix" => "Nix",
            "tf" | "tfvars" => "Terraform",
            "dockerfile" => "Docker",
            "txt" | "text" => "Plain Text",
            "svg" => "SVG",
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" => "Image",
            _ => "Text",
        }
    }

    /// Formatted file size string.
    pub fn file_size(&self) -> Option<String> {
        std::fs::metadata(&self.path)
            .ok()
            .map(|m| size_label(m.len()))
    }

    /// Human-readable relative time since last modification.
    pub fn modified_ago(&self) -> Option<String> {
        std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| {
                let elapsed = std::time::SystemTime::now()
                    .duration_since(t)
                    .unwrap_or_default();
                if elapsed.as_secs() < 60 {
                    "just now".into()
                } else if elapsed.as_secs() < 3600 {
                    format!("{}m ago", elapsed.as_secs() / 60)
                } else if elapsed.as_secs() < 86400 {
                    format!("{}h ago", elapsed.as_secs() / 3600)
                } else {
                    format!("{}d ago", elapsed.as_secs() / 86400)
                }
            })
    }

    /// Commit peek mode: start editing. Returns true if the tab transitioned.
    pub fn commit_peek(&mut self) -> bool {
        if !self.peek {
            return false;
        }
        self.peek = false;
        self.markdown_preview = false;
        true
    }

    fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Show another text, with the cursor where it was as far as that is possible.
    fn set_text(&mut self, text: &str, hl: &Highlighter) {
        self.lines = text.split('\n').map(str::to_string).collect();
        let last = self.lines.len() - 1;
        self.cursor_row = self.cursor_row.min(last);
        self.scroll = self.scroll.min(last);
        self.clamp_col();
        self.rehighlight(hl);
    }

    fn rehighlight(&mut self, hl: &Highlighter) {
        self.highlighted = hl.highlight(&self.text(), &self.ext());
        self.highlighted.resize(self.lines.len().max(1), Vec::new());
        self.needs_full_hl = false;
    }

    /// Re-highlight just one line (O(line)) — used on every keystroke so typing
    /// stays instant even in large files.
    fn highlight_line(&mut self, row: usize, hl: &Highlighter) {
        if row >= self.lines.len() {
            return;
        }
        let one = hl.highlight(&self.lines[row], &self.ext());
        let styled = one.into_iter().next().unwrap_or_default();
        if row < self.highlighted.len() {
            self.highlighted[row] = styled;
        } else {
            self.highlighted.push(styled);
        }
    }

    /// Mark an edit: dirty + schedule a debounced full re-highlight.
    fn mark_edited(&mut self) {
        self.dirty = true;
        self.needs_full_hl = true;
        self.last_edit = Some(Instant::now());
    }

    /// Run a deferred full re-highlight once typing has paused (fixes multi-line
    /// strings/comments). Returns true if it re-highlighted (caller redraws).
    pub fn settle(&mut self, hl: &Highlighter) -> bool {
        if self.needs_full_hl
            && self
                .last_edit
                .map(|t| t.elapsed() >= Duration::from_millis(140))
                .unwrap_or(false)
        {
            self.rehighlight(hl);
            true
        } else {
            false
        }
    }

    /// Load per-line git gutter marks for this file from `git diff HEAD`.
    pub fn load_git(&mut self, root: &std::path::Path) {
        self.git_lines = crate::shell::git::changed_lines(root, &self.path);
    }

    fn clamp_col(&mut self) {
        let len = self
            .lines
            .get(self.cursor_row)
            .map(|l| l.chars().count())
            .unwrap_or(0);
        if self.cursor_col > len {
            self.cursor_col = len;
        }
    }

    pub fn move_cursor(&mut self, drow: isize, dcol: isize, viewport_h: usize) {
        if drow != 0 {
            let n = self.lines.len() as isize;
            let mut r = self.cursor_row as isize + drow;
            r = r.clamp(0, (n - 1).max(0));
            self.cursor_row = r as usize;
            self.clamp_col();
        }
        if dcol != 0 {
            let c = self.cursor_col as isize + dcol;
            if c < 0 {
                if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    self.cursor_col = self.lines[self.cursor_row].chars().count();
                }
            } else {
                let len = self.lines[self.cursor_row].chars().count() as isize;
                self.cursor_col = c.min(len) as usize;
            }
        }
        // keep cursor in view
        if self.cursor_row < self.scroll {
            self.scroll = self.cursor_row;
        } else if viewport_h > 0 && self.cursor_row >= self.scroll + viewport_h {
            self.scroll = self.cursor_row + 1 - viewport_h;
        }
    }

    /// Move the logical-line viewport directly (mouse wheel). Cursor movement
    /// remains independent; the next keyboard move snaps it back into view.
    pub fn scroll_lines(&mut self, delta: isize, viewport_h: usize) {
        let max = self.lines.len().saturating_sub(viewport_h.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    fn byte_idx(line: &str, col: usize) -> usize {
        line.char_indices()
            .nth(col)
            .map(|(i, _)| i)
            .unwrap_or(line.len())
    }

    pub fn insert_char(&mut self, ch: char, hl: &Highlighter) {
        let bi = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col);
        self.lines[self.cursor_row].insert(bi, ch);
        self.cursor_col += 1;
        self.mark_edited();
        let row = self.cursor_row;
        self.highlight_line(row, hl); // O(line), not O(file)
    }

    pub fn insert_newline(&mut self, hl: &Highlighter) {
        let bi = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col);
        let rest = self.lines[self.cursor_row].split_off(bi);
        self.lines.insert(self.cursor_row + 1, rest);
        // keep the highlight cache structurally in sync, then re-light both lines
        if self.cursor_row < self.highlighted.len() {
            self.highlighted.insert(self.cursor_row + 1, Vec::new());
        }
        let r = self.cursor_row;
        self.cursor_row += 1;
        self.cursor_col = 0;
        self.mark_edited();
        self.highlight_line(r, hl);
        self.highlight_line(r + 1, hl);
    }

    pub fn delete_forward(&mut self, hl: &Highlighter) {
        let len = self.lines[self.cursor_row].chars().count();
        if self.cursor_col < len {
            let bi = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col);
            self.lines[self.cursor_row].remove(bi);
        } else if self.cursor_row + 1 < self.lines.len() {
            // join: pull the next line up onto this one
            let next = self.lines.remove(self.cursor_row + 1);
            if self.cursor_row + 1 < self.highlighted.len() {
                self.highlighted.remove(self.cursor_row + 1);
            }
            self.lines[self.cursor_row].push_str(&next);
        } else {
            return;
        }
        self.mark_edited();
        let row = self.cursor_row;
        self.highlight_line(row, hl);
    }

    pub fn backspace(&mut self, hl: &Highlighter) {
        if self.cursor_col > 0 {
            let bi = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col - 1);
            self.lines[self.cursor_row].remove(bi);
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            let cur = self.lines.remove(self.cursor_row);
            if self.cursor_row < self.highlighted.len() {
                self.highlighted.remove(self.cursor_row);
            }
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].chars().count();
            self.lines[self.cursor_row].push_str(&cur);
        } else {
            return;
        }
        self.mark_edited();
        let row = self.cursor_row;
        self.highlight_line(row, hl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let timestamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ocean-tui-editor-{}-{timestamp}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn file_size_formats_bytes_kibibytes_and_mebibytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("size.png");
        let file = fs::File::create(&path).unwrap();
        let tab = EditorTab::open_image(path).unwrap();

        for (bytes, expected) in [
            (10, "10 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (2048, "2.0 KiB"),
            (1024 * 1024 - 1, "1024.0 KiB"),
            (1024 * 1024, "1.0 MiB"),
            (2 * 1024 * 1024, "2.0 MiB"),
        ] {
            file.set_len(bytes).unwrap();
            assert_eq!(tab.file_size().as_deref(), Some(expected), "{bytes} bytes");
        }
    }

    #[test]
    fn file_metadata_refreshes_after_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh.png");
        fs::write(&path, b"fresh").unwrap();
        let tab = EditorTab::open_image(path.clone()).unwrap();

        assert_eq!(tab.modified_ago().as_deref(), Some("just now"));
        fs::remove_file(path).unwrap();
        assert_eq!(tab.file_size(), None);
        assert_eq!(tab.modified_ago(), None);
    }

    #[test]
    fn missing_path_opens_as_one_empty_line() {
        let dir = TestDir::new();
        let path = dir.0.join("missing.txt");
        let tab = EditorTab::open(path.clone(), &Highlighter::new()).unwrap();

        assert_eq!(tab.lines, [""]);
        assert!(!path.exists());
    }

    #[test]
    fn invalid_utf8_is_rejected_without_changing_file() {
        let dir = TestDir::new();
        let path = dir.0.join("invalid.txt");
        let bytes = b"caf\xe9\n";
        fs::write(&path, bytes).unwrap();

        let result = EditorTab::open(path.clone(), &Highlighter::new());
        assert!(matches!(result, Err(err) if err.kind() == ErrorKind::InvalidData));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn directory_path_is_rejected() {
        let dir = TestDir::new();
        assert!(EditorTab::open(dir.0.clone(), &Highlighter::new()).is_err());
    }

    #[test]
    fn editing_multibyte_text_uses_character_columns() {
        let dir = TestDir::new();
        let path = dir.0.join("edit.txt");
        fs::write(&path, "êx").unwrap();
        let hl = Highlighter::new();
        let mut tab = EditorTab::open(path, &hl).unwrap();

        tab.insert_char('é', &hl);
        assert_eq!(tab.lines, ["éêx"]);
        assert_eq!(tab.cursor_col, 1);

        tab.insert_newline(&hl);
        assert_eq!(tab.lines, ["é", "êx"]);
        assert_eq!((tab.cursor_row, tab.cursor_col), (1, 0));

        tab.backspace(&hl);
        assert_eq!(tab.lines, ["éêx"]);
        assert_eq!((tab.cursor_row, tab.cursor_col), (0, 1));

        tab.delete_forward(&hl);
        assert_eq!(tab.lines, ["éx"]);
        assert_eq!(tab.cursor_col, 1);

        tab.insert_newline(&hl);
        tab.move_cursor(-1, 1, 2);
        tab.delete_forward(&hl);
        assert_eq!(tab.lines, ["éx"]);
        assert_eq!((tab.cursor_row, tab.cursor_col), (0, 1));

        tab.backspace(&hl);
        assert_eq!(tab.lines, ["x"]);
        assert_eq!(tab.cursor_col, 0);
    }

    #[test]
    fn save_round_trips_text_with_trailing_newline() {
        let dir = TestDir::new();
        let path = dir.0.join("round-trip.txt");
        let text = "café\nsecond line\n";
        fs::write(&path, text).unwrap();
        let mut tab = EditorTab::open(path.clone(), &Highlighter::new()).unwrap();

        tab.save();
        assert_eq!(tab.problem, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    fn open_tab(dir: &TestDir, name: &str, text: &str) -> EditorTab {
        let path = dir.0.join(name);
        fs::write(&path, text).unwrap();
        EditorTab::open(path, &Highlighter::new()).unwrap()
    }

    #[test]
    fn commit_peek_enters_editing_once() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "notes.md", "# Notes\n");
        assert!(tab.peek);
        tab.markdown_preview = true;

        assert!(tab.commit_peek());
        assert!(!tab.peek);
        assert!(!tab.markdown_preview);
        assert!(!tab.commit_peek());
    }

    #[test]
    fn commit_peek_preserves_preview_when_not_peeking() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "notes.md", "# Notes\n");
        tab.peek = false;
        tab.markdown_preview = true;

        assert!(!tab.commit_peek());
        assert!(!tab.peek);
        assert!(tab.markdown_preview);
    }

    #[test]
    fn load_git_marks_modified_line() {
        use crate::shell::git::Mark;
        use std::process::Command;

        if let Err(err) = Command::new("git").arg("--version").output() {
            assert_eq!(err.kind(), ErrorKind::NotFound, "could not run git");
            eprintln!("skipping: git is not on PATH");
            return;
        }

        let dir = TestDir::new();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&dir.0)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git(&["init"]);
        let mut tab = open_tab(&dir, "notes.txt", "alpha\nbeta\ngamma\n");
        git(&["add", "--", "notes.txt"]);
        git(&[
            "-c",
            "user.name=Ocean Test",
            "-c",
            "user.email=ocean@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.git/disabled-hooks",
            "commit",
            "-m",
            "fixture",
        ]);
        fs::write(&tab.path, "alpha\nBETA\ngamma\n").unwrap();

        tab.load_git(&dir.0);
        assert_eq!(tab.git_lines, [(1, Mark::Modified)].into());
    }

    #[test]
    fn load_git_clears_marks_without_a_repo() {
        use crate::shell::git::Mark;

        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "notes.txt", "alpha\n");
        tab.git_lines.insert(0, Mark::Modified);

        tab.load_git(&dir.0);
        assert!(tab.git_lines.is_empty());
    }

    fn cursor(tab: &EditorTab) -> (usize, usize, usize) {
        (tab.cursor_row, tab.cursor_col, tab.scroll)
    }

    #[test]
    fn move_cursor_clamps_column_when_crossing_lines() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "cursor.txt", "long line\nab\n\nxyz");
        assert_eq!(tab.lines, ["long line", "ab", "", "xyz"]);

        // Right stops at the end of the line instead of running past it.
        tab.move_cursor(0, 20, 4);
        assert_eq!(cursor(&tab), (0, 9, 0));

        // Down onto the shorter "ab" clamps the column to its length.
        tab.move_cursor(1, 0, 4);
        assert_eq!(cursor(&tab), (1, 2, 0));

        // Down onto the empty line clamps the column to 0.
        tab.move_cursor(1, 0, 4);
        assert_eq!(cursor(&tab), (2, 0, 0));

        // A combined row move and far-right move stops at the end of "xyz".
        tab.move_cursor(1, 5, 4);
        assert_eq!(cursor(&tab), (3, 3, 0));
    }

    #[test]
    fn move_cursor_left_wraps_to_previous_line_end() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "wrap.txt", "long line\nab\n\nxyz");

        tab.move_cursor(3, 0, 4);
        assert_eq!(cursor(&tab), (3, 0, 0));

        // Left from column 0 wraps to the end of the previous line.
        tab.move_cursor(0, -1, 4);
        assert_eq!(cursor(&tab), (2, 0, 0)); // end of the empty line
        tab.move_cursor(0, -1, 4);
        assert_eq!(cursor(&tab), (1, 2, 0)); // end of "ab"
        tab.move_cursor(0, -3, 4);
        assert_eq!(cursor(&tab), (0, 9, 0)); // end of "long line"

        // ...but on row 0 it stays put instead of wrapping.
        tab.move_cursor(0, -9, 4);
        assert_eq!(cursor(&tab), (0, 0, 0));
        tab.move_cursor(0, -1, 4);
        assert_eq!(cursor(&tab), (0, 0, 0));
    }

    #[test]
    fn move_cursor_clamps_row_to_buffer_bounds() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "rows.txt", "long line\nab\n\nxyz");

        // Up past the first row clamps to row 0.
        tab.move_cursor(-3, 0, 4);
        assert_eq!(cursor(&tab), (0, 0, 0));

        // Down past the last row clamps to row 3, and the column with it.
        tab.move_cursor(0, 9, 4);
        tab.move_cursor(99, 0, 4);
        assert_eq!(cursor(&tab), (3, 3, 0));
    }

    #[test]
    fn move_cursor_scrolls_to_keep_cursor_in_viewport() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "scroll.txt", "long line\nab\n\nxyz");

        // Leaving the viewport downward drags the scroll offset along.
        tab.move_cursor(1, 0, 2);
        assert_eq!(cursor(&tab), (1, 0, 0));
        tab.move_cursor(1, 0, 2);
        assert_eq!(cursor(&tab), (2, 0, 1));
        tab.move_cursor(1, 0, 2);
        assert_eq!(cursor(&tab), (3, 0, 2));

        // Moving back up pulls the viewport up once the cursor leaves it.
        tab.move_cursor(-2, 0, 2);
        assert_eq!(cursor(&tab), (1, 0, 1));
        tab.move_cursor(-1, 0, 2);
        assert_eq!(cursor(&tab), (0, 0, 0));

        // A zero-height viewport never scrolls.
        let mut tab = open_tab(&dir, "zero-height.txt", "long line\nab\n\nxyz");
        tab.move_cursor(2, 0, 0);
        assert_eq!(cursor(&tab), (2, 0, 0));
    }

    #[test]
    fn scroll_lines_clamps_to_buffer_and_viewport() {
        let dir = TestDir::new();
        let mut tab = open_tab(&dir, "wheel.txt", "long line\nab\n\nxyz");

        // Never below 0.
        tab.scroll_lines(-5, 2);
        assert_eq!(tab.scroll, 0);

        // Never past lines.len() - viewport_h.
        tab.scroll_lines(10, 2);
        assert_eq!(tab.scroll, 2);
        tab.scroll_lines(1, 2);
        assert_eq!(tab.scroll, 2);
        tab.scroll_lines(-1, 2);
        assert_eq!(tab.scroll, 1);

        // A viewport taller than the file leaves only offset 0 valid.
        tab.scroll_lines(-1, 10);
        assert_eq!(tab.scroll, 0);
        tab.scroll_lines(3, 10);
        assert_eq!(tab.scroll, 0);

        // Scrolling the viewport never moves the cursor.
        assert_eq!((tab.cursor_row, tab.cursor_col), (0, 0));
    }

    #[test]
    fn move_cursor_clamps_columns_by_characters_not_bytes() {
        let dir = TestDir::new();
        // "αααα" is 4 characters but 8 bytes.
        let mut tab = open_tab(&dir, "multibyte.txt", "αααα\nabcdef");
        assert_eq!(tab.lines, ["αααα", "abcdef"]);

        tab.move_cursor(1, 20, 4);
        assert_eq!(cursor(&tab), (1, 6, 0));

        // Up onto "αααα" clamps the column to its 4 characters, not 8 bytes.
        tab.move_cursor(-1, 0, 4);
        assert_eq!(cursor(&tab), (0, 4, 0));

        // Left from the start of "abcdef" wraps after the 4th character.
        tab.move_cursor(1, -6, 4);
        assert_eq!(cursor(&tab), (0, 4, 0));
    }

    #[test]
    fn byte_idx_maps_ascii_columns_one_to_one() {
        assert_eq!(EditorTab::byte_idx("abc", 0), 0);
        assert_eq!(EditorTab::byte_idx("abc", 1), 1);
        assert_eq!(EditorTab::byte_idx("abc", 2), 2);
    }

    #[test]
    fn byte_idx_handles_multibyte_characters() {
        // "héllo" is 5 characters but 6 bytes: h(1) é(2) l(1) l(1) o(1).
        assert_eq!(EditorTab::byte_idx("héllo", 0), 0);
        assert_eq!(EditorTab::byte_idx("héllo", 1), 1);
        assert_eq!(EditorTab::byte_idx("héllo", 2), 3);
        assert_eq!(EditorTab::byte_idx("héllo", 4), 5);

        // "a🌊b" is 3 characters but 6 bytes: a(1) 🌊(4) b(1).
        assert_eq!(EditorTab::byte_idx("a🌊b", 0), 0);
        assert_eq!(EditorTab::byte_idx("a🌊b", 1), 1);
        assert_eq!(EditorTab::byte_idx("a🌊b", 2), 5);
    }

    #[test]
    fn byte_idx_clamps_past_end_and_handles_empty_line() {
        // The end-of-line column and any column past it clamp to line.len().
        assert_eq!(EditorTab::byte_idx("héllo", 5), 6);
        assert_eq!(EditorTab::byte_idx("héllo", 99), 6);

        // An empty line has no columns; every request returns 0.
        assert_eq!(EditorTab::byte_idx("", 0), 0);
        assert_eq!(EditorTab::byte_idx("", 3), 0);
    }

    #[test]
    fn ext_and_language_map_known_extensions() {
        let dir = TestDir::new();
        let cases = [
            ("main.rs", "rs", "Rust"),
            ("x.tsx", "tsx", "TypeScript"),
            ("x.mjs", "mjs", "JavaScript"),
            ("x.yml", "yml", "YAML"),
        ];
        for (name, ext, language) in cases {
            let tab = open_tab(&dir, name, "");
            assert_eq!(tab.ext(), ext, "ext of {name}");
            assert_eq!(tab.language(), language, "language of {name}");
        }
    }

    #[test]
    fn ext_is_empty_and_language_falls_back_without_extension() {
        let dir = TestDir::new();
        let tab = open_tab(&dir, "Makefile", "all:\n");
        assert_eq!(tab.ext(), "");
        assert_eq!(tab.language(), "Text");
    }

    #[test]
    fn language_falls_back_for_unknown_extension() {
        let dir = TestDir::new();
        let tab = open_tab(&dir, "data.qqzz", "");
        assert_eq!(tab.ext(), "qqzz");
        assert_eq!(tab.language(), "Text");
    }
}
