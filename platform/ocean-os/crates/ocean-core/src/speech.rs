//! Turns a written reply into one that is fit to be read aloud.
//!
//! Standard library only, and no `use crate::`, so a client outside this
//! workspace can include the file as it is.

/// Longest reply read aloud, in characters: a bit over a minute of speech.
pub const SPEAKABLE_MAX_CHARS: usize = 1_200;

const CODE: &str = "I put the code on screen.";
const TABLE: &str = "I put the table on screen.";
const SECRET: &str = "a hidden secret";
/// How a reply that is cut short ends.
pub const REST_ON_SCREEN: &str = "The rest is on screen.";

/// The spoken version of `text`: no code, tables, markdown marks or long
/// links, and no longer than [`SPEAKABLE_MAX_CHARS`].
///
/// Keys and tokens of a known shape are hidden too. That is best effort: it
/// cannot spot a secret that looks like an ordinary word.
pub fn speakable(text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    // A note is said once, however many code blocks follow each other.
    let note = |parts: &mut Vec<String>, line: &str| {
        if parts.last().map(String::as_str) != Some(line) {
            parts.push(line.to_owned());
        }
    };
    let mut fence = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(mark) = fence {
            if line.starts_with(mark) {
                fence = None;
            }
        } else if let Some(mark) = opening_fence(line) {
            fence = Some(mark);
            note(&mut parts, CODE);
        } else if line.starts_with('|') {
            note(&mut parts, TABLE);
        } else {
            let spoken = speakable_line(line);
            if !spoken.is_empty() {
                parts.push(spoken);
            }
        }
    }
    cap(parts.join(" "))
}

fn opening_fence(line: &str) -> Option<&'static str> {
    let mark = ["```", "~~~"].into_iter().find(|m| line.starts_with(m))?;
    // "```x``` and more" is code inside a sentence, not a block.
    let info = line.trim_start_matches(&mark[..1]);
    (!info.contains('`')).then_some(mark)
}

fn speakable_line(line: &str) -> String {
    // A line of only dashes, stars or equal signs is a drawn rule.
    if line.len() >= 3 && line.chars().all(|c| matches!(c, '-' | '*' | '_' | '=')) {
        return String::new();
    }
    let words: Vec<String> = unlink(line)
        .split_whitespace()
        .map(|word| {
            let word = hosts_only(word);
            if has_secret(&word) {
                SECRET.to_owned()
            } else {
                without_marks(&word)
            }
        })
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    let spoken = without_prefix(&line);
    // A list item or a heading ends like a sentence, so the voice pauses.
    if spoken.len() < line.len() && spoken.ends_with(char::is_alphanumeric) {
        format!("{spoken}.")
    } else {
        spoken.to_owned()
    }
}

/// `[label](url)` and `![label](url)` become `label`.
fn unlink(line: &str) -> String {
    let (mut out, mut rest) = (String::new(), line);
    while let Some(middle) = rest.find("](") {
        let (open, close) = (rest[..middle].rfind('['), rest[middle..].find(')'));
        let (Some(open), Some(close)) = (open, close) else {
            out.push_str(&rest[..middle + 2]);
            rest = &rest[middle + 2..];
            continue;
        };
        let before = &rest[..open];
        out.push_str(before.strip_suffix('!').unwrap_or(before));
        out.push_str(&rest[open + 1..middle]);
        rest = &rest[middle + close + 1..];
    }
    out + rest
}

/// Every web address in `word` becomes its host, without a login, port, path
/// or query.
fn hosts_only(word: &str) -> String {
    let (mut out, mut rest) = (String::new(), word);
    while let Some(at) = rest.find("://") {
        let scheme = rest[..at]
            .rfind(|c: char| !c.is_ascii_alphanumeric())
            .map_or(0, |i| {
                i + rest[i..].chars().next().map_or(1, char::len_utf8)
            });
        out.push_str(&rest[..scheme]);
        let address = &rest[at + 3..];
        let end = address
            .find([')', '>', ']', '"', '\'', '`', '|'])
            .unwrap_or(address.len());
        let url = &address[..end];
        let bare = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_']);
        let authority = bare.split(['/', '?', '#']).next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or_default();
        out.push_str(host.split(':').next().unwrap_or_default());
        out.push_str(&url[bare.len()..]);
        rest = &address[end..];
    }
    out + rest
}

/// Drop emphasis and code marks, but keep `snake_case` and `2*3`.
fn without_marks(word: &str) -> String {
    if word == "*" {
        return word.to_owned();
    }
    let word = word.replace("**", "").replace("~~", "").replace('`', "");
    let chars: Vec<char> = word.chars().collect();
    let inside = |i: usize| {
        i > 0
            && chars[i - 1].is_alphanumeric()
            && chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())
    };
    chars
        .iter()
        .enumerate()
        .filter(|(i, c)| !matches!(c, '*' | '_') || inside(*i))
        .map(|(_, c)| c)
        .collect()
}

/// `line` without its heading, quote and list marks.
fn without_prefix(mut line: &str) -> &str {
    loop {
        let (mark, rest) = line.split_once(' ').unwrap_or((line, ""));
        let number = mark.strip_suffix(['.', ')']).unwrap_or_default();
        let listed = (1..=2).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
        let drawn = !mark.is_empty() && mark.chars().all(|c| matches!(c, '#' | '>'));
        if !(listed && !rest.is_empty() || drawn || matches!(mark, "-" | "+" | "*" | "•")) {
            return line;
        }
        line = rest;
    }
}

/// Cut a long reply after a whole sentence and say there is more.
fn cap(text: String) -> String {
    if text.chars().count() <= SPEAKABLE_MAX_CHARS {
        return text;
    }
    let room = SPEAKABLE_MAX_CHARS - REST_ON_SCREEN.len() - 1;
    let end = text.char_indices().nth(room).map_or(text.len(), |(i, _)| i);
    let head = &text[..end];
    let sentence = head
        .char_indices()
        .zip(head.chars().skip(1))
        .filter(|((_, c), next)| matches!(c, '.' | '!' | '?') && next.is_whitespace())
        .last()
        .map(|((i, _), _)| i + 1);
    let cut = sentence.or_else(|| head.rfind(' ')).unwrap_or(end);
    format!("{} {REST_ON_SCREEN}", head[..cut].trim_end())
}

fn has_secret(word: &str) -> bool {
    word.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .any(looks_like_secret_token)
}

/// Whether one token (ASCII letters, digits, `_`, `-` and `.`) has the shape of
/// a well-known kind of key.
pub fn looks_like_secret_token(token: &str) -> bool {
    let token = token.trim_matches('.');
    token.len() >= 12
        && [
            "sk-",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "AIza",
        ]
        .iter()
        .any(|prefix| token.starts_with(prefix))
        || (token.len() == 20
            && (token.starts_with("AKIA") || token.starts_with("ASIA"))
            && token
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        || (token.starts_with("eyJ") && token.split('.').count() == 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_cleaned_for_speech() {
        for (written, spoken) in [
            ("All good, see you at 5.", "All good, see you at 5."),
            // Code and tables stay on screen.
            (
                "Run this:\n```sh\nrm -r x\n```\n\n~~~\nmore\n~~~\nThen wait.",
                "Run this: I put the code on screen. Then wait.",
            ),
            (
                "Here:\n```rust\nfn never_closed() {",
                "Here: I put the code on screen.",
            ),
            ("```ls``` lists files.", "ls lists files."),
            (
                "Prices:\n| a | b |\n|---|---|\n| 1 | 2 |\nDone.",
                "Prices: I put the table on screen. Done.",
            ),
            // Links say their name, or only the site.
            (
                "Read [the guide](https://example.com/a?b=c), then ![a cat](cat.png).",
                "Read the guide, then a cat.",
            ),
            (
                "Open https://me:pw@example.com:8080/very/long?token=1. Or (http://a.test/x)!",
                "Open example.com. Or (a.test)!",
            ),
            ("**https://example.com/x**", "example.com"),
            ("See [1] and a](b.", "See [1] and a](b."),
            // Marks go, words stay.
            (
                "## Plan\n> - **First** thing\n* _second_: `cargo test`\n1. third!\n\n---\nEnd",
                "Plan. First thing. second: cargo test. third! End",
            ),
            (
                "Keep snake_case, 2*3 and 2 * 3.",
                "Keep snake_case, 2*3 and 2 * 3.",
            ),
            ("In 1999. Then 5 more", "In 1999. Then 5 more"),
            // Made-up keys.
            (
                "Use key=sk-abcdefghijklmnopqrst, or `ghp_aaaaaaaaaaaaaaaaaaaa`.",
                "Use a hidden secret or a hidden secret",
            ),
            ("  \n\n ", ""),
        ] {
            assert_eq!(speakable(written), spoken, "{written:?}");
            assert_eq!(speakable(spoken), spoken, "again: {spoken:?}");
        }
    }

    #[test]
    fn a_long_reply_stops_after_a_sentence() {
        for word in ["Čau there you. ", "word ", "é"] {
            let spoken = speakable(&word.repeat(2_000));
            let length = spoken.chars().count();
            assert!((1_100..=SPEAKABLE_MAX_CHARS).contains(&length), "{length}");
            assert!(spoken.ends_with(REST_ON_SCREEN));
            assert_eq!(speakable(&spoken), spoken);
        }
        let spoken = speakable(&"One two three. ".repeat(200));
        assert!(spoken.ends_with("three. The rest is on screen."));
        let fits = "a".repeat(SPEAKABLE_MAX_CHARS);
        assert_eq!(speakable(&fits), fits);
    }

    #[test]
    fn odd_input_does_not_panic() {
        for text in [
            "](", "[](", "[]()", "://", "é://é", "*", "_", "`", "#", "- ", "|", "```", "1.",
        ] {
            let _ = speakable(text);
        }
    }
}
