//! What a source file defines, in one line for each definition.

use std::ops::RangeInclusive;

use crate::definitions::{definitions, Definition};
use crate::lang::Lang;

/// One line of an outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineLine {
    /// In how many other definitions it stands.
    depth: usize,
    text: String,
}

impl OutlineLine {
    /// `signature` is `None` when the file does not parse: its lines may then be
    /// wrong, and only the name is shown.
    pub fn new(
        depth: usize,
        lines: &RangeInclusive<usize>,
        kind: &str,
        name: &str,
        signature: Option<&str>,
    ) -> Self {
        let (first, last) = (lines.start(), lines.end());
        let text = match signature {
            Some(signature) => format!("{first}-{last} {signature}"),
            None => format!("{first} {kind} {name}"),
        };
        Self { depth, text }
    }
}

/// The outline of `source`, or nothing for a language without definitions.
pub fn outline(source: &str, lang: Lang) -> Vec<OutlineLine> {
    let Some(found) = definitions(source, lang) else {
        return Vec::new();
    };
    let line = |item: &Definition| {
        let signature = (!found.has_errors).then_some(item.signature.as_str());
        OutlineLine::new(item.depth, &item.lines, item.kind, &item.name, signature)
    };
    found.items.iter().map(line).collect()
}

/// At most `limit` of the lines, and how many more there are. Those that stand
/// deepest go first, and then the last ones.
pub fn fit_outline(lines: &[OutlineLine], limit: usize) -> Vec<String> {
    let mut depths: Vec<usize> = lines.iter().map(|line| line.depth).collect();
    depths.sort_unstable();
    let deepest = depths.get(limit).copied().unwrap_or(usize::MAX);
    let above = depths.iter().filter(|depth| **depth < deepest).count();
    let mut left = limit.saturating_sub(above);
    let kept = lines.iter().filter(|line| {
        let has_room = line.depth == deepest && left > 0;
        left -= usize::from(has_room);
        line.depth < deepest || has_room
    });
    let indented = |line: &OutlineLine| "  ".repeat(line.depth) + &line.text;
    let mut kept: Vec<String> = kept.map(indented).collect();
    if kept.len() < lines.len() {
        kept.push(format!("… {} more", lines.len() - kept.len()));
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "\
struct Gate;

impl Gate {
    fn open(&self) {
        let key = 1;
    }
}

fn last() {}
";

    #[test]
    fn a_line_for_each_definition_says_where_it_is() {
        let lines = fit_outline(&outline(SOURCE, Lang::Rust), 9);
        assert_eq!(
            lines,
            [
                "1-1 struct Gate;",
                "3-7 impl Gate",
                "  4-6 fn open(&self)",
                "9-9 fn last()"
            ]
        );
        assert_eq!(outline("{\"a\": 1}", Lang::Json), []);
    }

    #[test]
    fn the_deepest_lines_go_first_and_then_the_last() {
        let lines = outline(SOURCE, Lang::Rust);
        let fits = |limit| fit_outline(&lines, limit).join("|");
        assert_eq!(
            fits(3),
            "1-1 struct Gate;|3-7 impl Gate|9-9 fn last()|… 1 more"
        );
        assert_eq!(fits(2), "1-1 struct Gate;|3-7 impl Gate|… 2 more");
        assert_eq!(fits(0), "… 4 more");
    }

    #[test]
    fn a_file_with_errors_shows_only_names() {
        let lines = outline("fn whole() {}\nfn broken( {\n", Lang::Rust);
        let lines = fit_outline(&lines, 9);
        assert!(lines.contains(&"1 fn whole".to_string()), "{lines:?}");
    }
}
