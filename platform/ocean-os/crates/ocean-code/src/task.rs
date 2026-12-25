//! What a task says that may name a file or a definition.

use std::collections::HashSet;

/// The rest of a long task is a log or a file, and not read.
const MAX_BYTES: usize = 64 * 1024;

/// A piece of the task between spaces and quotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Word<'t> {
    pub(crate) text: &'t str,
    /// It stands alone between backticks, so it is code whatever it looks like.
    pub(crate) is_code: bool,
}

/// A word that may be the name of a definition.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Name<'t> {
    pub(crate) name: &'t str,
    /// The type, module or variable in front of it.
    pub(crate) qualifier: Option<&'t str>,
    /// Its writing alone says that it is code.
    pub(crate) looks_like_code: bool,
    /// It is code because of what stands around it.
    pub(crate) is_code: bool,
}

/// The words of `task` in their order, each once.
pub(crate) fn words(task: &str) -> Vec<Word<'_>> {
    let mut end = task.len().min(MAX_BYTES);
    while !task.is_char_boundary(end) {
        end -= 1;
    }
    let mut words = Vec::new();
    let mut in_block = false;
    for line in task[..end].lines() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            continue;
        }
        let parts: Vec<&str> = line.split('`').collect();
        let last = parts.len() - 1;
        for (at, part) in parts.into_iter().enumerate() {
            // Without its partner, the last backtick quotes nothing.
            let quoted = !in_block && at % 2 == 1 && at < last;
            let split = |c: char| c.is_whitespace() || "\"'<>|,;".contains(c);
            let pieces: Vec<&str> = part.split(split).filter(|p| !p.is_empty()).collect();
            let is_code = quoted && pieces.len() == 1;
            words.extend(pieces.into_iter().map(|text| Word { text, is_code }));
        }
    }
    let mut seen = HashSet::new();
    words.retain(|word| seen.insert(*word));
    words
}

/// What `word` may name in a file list, the likeliest first, each with the line
/// that follows it.
pub(crate) fn places(word: &str) -> impl Iterator<Item = (&str, Option<usize>)> {
    let pieces = word.split(['(', ')', '[', ']', '{', '}', '=']);
    std::iter::once(word)
        .chain(pieces)
        .map(|piece| piece.trim_matches(|c: char| "()[]{}*.,:!?".contains(c)))
        .filter(|piece| !piece.is_empty())
        .map(place)
}

/// `src/a.rs:12:5` and `src/a.rs#L12-L20` are line 12 of `src/a.rs`.
fn place(piece: &str) -> (&str, Option<usize>) {
    for sign in ["#L", ":"] {
        for (at, _) in piece.match_indices(sign) {
            let rest = &piece[at + sign.len()..];
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            if let Ok(line) = rest[..digits].parse() {
                return (&piece[..at], Some(line));
            }
        }
    }
    (piece, None)
}

/// The names in `word`. Each group is one chain such as `gate::Gate::pass`, its
/// last name first: the first one that is known is meant.
pub(crate) fn names(word: Word<'_>) -> Vec<Vec<Name<'_>>> {
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | ':' | '.');
    let mut groups = Vec::new();
    let mut rest = word.text;
    while let Some(start) = rest.find(is_part) {
        let chain = &rest[start..];
        let end = chain.find(|c| !is_part(c)).unwrap_or(chain.len());
        rest = &chain[end..];
        let is_call = rest.starts_with('(') && !rest.starts_with("(s)");
        let chain = &chain[..end];
        let is_path = chain.contains("::");
        let parts: Vec<&str> = chain.split([':', '.']).filter(|p| !p.is_empty()).collect();
        let name = |at: usize| Name {
            name: parts[at],
            qualifier: at
                .checked_sub(1)
                .map(|before| parts[before])
                .filter(|qualifier| {
                    !["self", "Self", "this", "super", "crate"].contains(qualifier)
                }),
            looks_like_code: looks_like_code(parts[at]),
            is_code: word.is_code || is_path || (is_call && at + 1 == parts.len()),
        };
        let group: Vec<_> = (0..parts.len()).rev().map(name).collect();
        groups.push(group);
    }
    groups
}

/// `snake_case`, `camelCase` or `PascalCase` with more than one part.
fn looks_like_code(name: &str) -> bool {
    let inner = name.trim_matches('_');
    let mut before = inner.chars();
    let mut pairs = inner
        .chars()
        .skip(1)
        .map(|c| (before.next().unwrap_or(c), c));
    inner.contains('_') || pairs.any(|(a, b)| a.is_lowercase() && b.is_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backtick_marks_one_word_as_code() {
        let task = "Fix `index` in `cargo test`, not the ` rest\n```\nindex `log`\n```\nindex";
        let marked: Vec<_> = words(task)
            .into_iter()
            .map(|w| (w.text, w.is_code))
            .collect();
        let plain = ["in", "cargo", "test", "not", "the", "rest", "index", "log"];
        let mut expected = vec![("Fix", false), ("index", true)];
        expected.extend(plain.map(|word| (word, false)));
        assert_eq!(marked, expected);
    }

    #[test]
    fn only_the_start_of_a_long_task_is_read() {
        let task = format!("{}é tail", "x".repeat(MAX_BYTES - 1));
        assert_eq!(words(&task).len(), 1);
    }

    #[test]
    fn a_place_is_a_path_with_or_without_a_line() {
        for (word, path, line) in [
            ("(src/a.rs:12:5).", "src/a.rs", Some(12)),
            ("**src/a.rs**", "src/a.rs", None),
            ("src/a.rs#L12-L20", "src/a.rs", Some(12)),
            (
                "https://example.com/o/r/blob/main/src/a.rs#L7",
                "https://example.com/o/r/blob/main/src/a.rs",
                Some(7),
            ),
            ("app/[id]/page.tsx", "app/[id]/page.tsx", None),
        ] {
            assert_eq!(places(word).next(), Some((path, line)), "{word}");
        }
        assert!(places("[text](src/a.rs)").any(|place| place == ("src/a.rs", None)));
        assert_eq!(places("::").next(), None);
    }

    #[test]
    fn a_name_is_known_by_its_writing_or_its_surroundings() {
        let first = |text, is_code| {
            let groups = names(Word { text, is_code });
            let name = &groups[0][0];
            let is_code = name.looks_like_code || name.is_code;
            (
                name.name.to_string(),
                name.qualifier.map(str::to_string),
                is_code,
            )
        };
        let known = |name: &str, qualifier: Option<&str>, is_code| {
            (name.to_string(), qualifier.map(str::to_string), is_code)
        };
        assert_eq!(first("run", false), known("run", None, false));
        assert_eq!(first("run", true), known("run", None, true));
        assert_eq!(first("run()", false), known("run", None, true));
        assert_eq!(first("file(s)", false), known("file", None, false));
        assert_eq!(
            first("Gate::pass", false),
            known("pass", Some("Gate"), true)
        );
        assert_eq!(first("self.pass_all", false), known("pass_all", None, true));
        assert_eq!(
            first("done.Then", false),
            known("Then", Some("done"), false)
        );
        for name in ["read_file", "readFile", "ReadFile", "MAX_SIZE"] {
            assert!(looks_like_code(name), "{name}");
        }
        for name in ["file", "File", "HTTP", "_file", "É"] {
            assert!(!looks_like_code(name), "{name}");
        }
        let chain = names(Word {
            text: "&Mode::Open)",
            is_code: false,
        });
        let chain: Vec<_> = chain[0].iter().map(|name| name.name).collect();
        assert_eq!(chain, ["Open", "Mode"]);
    }
}
