//! Syntax highlighting via syntect, converted to owned ratatui-friendly spans.
//! Harvested from CTRL's `highlight.rs`.
use ratatui::style::Color;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style as SynStyle, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// One highlighted line: a list of (foreground color, text) runs.
pub type StyledLine = Vec<(Color, String)>;

pub struct Highlighter {
    syntaxes: SyntaxSet,
    themes: ThemeSet,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl Highlighter {
    pub fn new() -> Self {
        Self {
            syntaxes: SyntaxSet::load_defaults_newlines(),
            themes: ThemeSet::load_defaults(),
        }
    }

    /// Highlight an entire file. `ext` is the file extension (no dot).
    pub fn highlight(&self, text: &str, ext: &str) -> Vec<StyledLine> {
        let theme = &self.themes.themes["base16-ocean.dark"];
        let syntax = self
            .syntaxes
            .find_syntax_by_extension(ext)
            .or_else(|| self.syntaxes.find_syntax_by_first_line(text))
            .unwrap_or_else(|| self.syntaxes.find_syntax_plain_text());
        let mut hl = HighlightLines::new(syntax, theme);
        let mut out = Vec::new();
        for line in LinesWithEndings::from(text) {
            let ranges: Vec<(SynStyle, &str)> =
                hl.highlight_line(line, &self.syntaxes).unwrap_or_default();
            let styled: StyledLine = ranges
                .into_iter()
                .map(|(s, t)| {
                    let c = s.foreground;
                    (
                        Color::Rgb(c.r, c.g, c.b),
                        t.trim_end_matches('\n').to_string(),
                    )
                })
                .collect();
            out.push(styled);
        }
        if out.is_empty() {
            out.push(vec![]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Highlighter, StyledLine};

    fn text(line: &StyledLine) -> String {
        line.iter().map(|(_, text)| text.as_str()).collect()
    }

    #[test]
    fn highlights_known_rust_extension_without_losing_lines() {
        let highlighted = Highlighter::new().highlight("fn main() {\n\tprintln!(\"hi\");\n}", "rs");

        assert_eq!(highlighted.len(), 3);
        assert_eq!(
            highlighted.iter().map(text).collect::<Vec<_>>(),
            ["fn main() {", "\tprintln!(\"hi\");", "}"]
        );
    }

    #[test]
    fn unknown_extension_preserves_plain_tabs_and_unicode() {
        let highlighted = Highlighter::new().highlight("plain\ttext λ", "unknown-extension");

        assert_eq!(highlighted.len(), 1);
        assert_eq!(highlighted[0].len(), 1);
        assert_eq!(text(&highlighted[0]), "plain\ttext λ");
    }

    #[test]
    fn empty_input_returns_one_empty_line() {
        assert_eq!(Highlighter::new().highlight("", "rs"), vec![vec![]]);
    }
}
