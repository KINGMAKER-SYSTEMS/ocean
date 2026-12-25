//! Hides keys and tokens in text before it is shown, logged or saved.
//!
//! Ported from Freefall's `freefall/redact.py` (MIT, see `NOTICE.md`). A server's error can echo the
//! request back: the key in a `?key=` query, an `Authorization` header, or the
//! raw key. [`redact`] replaces the values it is given and common token shapes
//! with [`MARK`] and keeps the rest, so an error stays useful.
//!
//! The caller passes the secret values it holds; this module reads no settings
//! and no environment. When a pattern cannot finish, the rest of the text is
//! hidden, never shown.

use std::sync::LazyLock;

use fancy_regex::{Captures, Regex, RegexBuilder};

pub const MARK: &str = "[redacted]";

/// Shorter values are not keys, and hiding them would hide ordinary words.
const MIN_SECRET_CHARS: usize = 8;

/// Only this many characters are looked at; the rest is dropped.
pub const MAX_SCAN: usize = 64 * 1024;

/// Auth schemes besides Bearer and Basic. The token is the word after the
/// scheme, not the scheme itself.
const AUTH_SCHEMES: &str = r"(?:Token|ApiKey|API-Key|OAuth|Digest|Negotiate|Hawk|Mutual|HOBA|MAC|HMAC|AWS4-HMAC-SHA256|SCRAM-SHA-[0-9]+)";

fn regex(pattern: &str, ignore_case: bool) -> Regex {
    RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .unwrap_or_else(|e| panic!("pattern {pattern:?}: {e}"))
}

/// Each pattern, and what stands between a kept group 1 and [`MARK`]; `None`
/// keeps nothing.
static PATTERNS: LazyLock<Vec<(Regex, Option<&str>)>> = LazyLock::new(|| {
    let any_case = |pattern: &str| (regex(pattern, true), Some(""));
    let shape = |pattern: &str| (regex(pattern, false), None);
    vec![
        // Authorization: Bearer <token>, Basic <token>
        (
            regex(r"\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=\-]{6,}", true),
            Some(" "),
        ),
        // Authorization: <known scheme> <token>
        any_case(&format!(
            r#"(authorization"?\s*[:=]\s*"?{AUTH_SCHEMES}\s+)[^\s"',;&}}]{{6,}}"#
        )),
        // An unknown scheme cannot be told from its token, so nothing of the value stays.
        any_case(&format!(
            r#"(authorization"?\s*[:=]\s*"?)(?!\s*(?:(?:Bearer|Basic)|{AUTH_SCHEMES})\b)[^\r\n"']+"#
        )),
        // ?key=..., &access_token=..., and the signature of a signed URL
        any_case(
            r#"([?&;](?:key|api[_-]?key|apikey|access[_-]?token|token|secret|sig|signature|x-amz-signature|x-amz-security-token|x-amz-credential|x-goog-signature|x-goog-credential)=)[^&\s"'<>]+"#,
        ),
        // api-key: ..., x-api-key=..., "api_key": "...", Authorization: <raw token>
        any_case(&format!(
            r#"((?:x-goog-api-key|x-api-key|api[_-]?key|access[_-]?token|authorization)"?\s*[:=]\s*"?)(?!Bearer\b|Basic\b|{AUTH_SCHEMES}\b)[^\s"',;&}}]{{6,}}"#
        )),
        // Signature=... in a message, and Azure connection-string secrets
        any_case(
            r#"(\b(?:signature|accountkey|sharedaccesskey|sharedaccesssignature)"?\s*=\s*"?)[^\s"',;&}]{6,}"#,
        ),
        // OpenAI, OpenRouter and Anthropic keys
        shape(r"\bsk-[A-Za-z0-9_\-]{8,}"),
        // Slack tokens
        shape(r"\bxox[abposr]-[A-Za-z0-9\-]{8,}"),
        // Vercel AI Gateway keys
        shape(r"\bvck_[A-Za-z0-9_\-]{16,}"),
        // Google API keys
        shape(r"\bAIza[0-9A-Za-z_\-]{30,}"),
        // JWTs: three base64url parts, the first a {"alg"... header
        shape(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}"),
    ]
});

static WORD: LazyLock<Regex> = LazyLock::new(|| regex(r"\S+", false));

/// A run of key characters, or one with a `****` mask in it. `+`, `/` and `=`
/// belong to it, so a base64 secret is hidden whole.
static KEYISH_RUN: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?<![A-Za-z0-9_\-*+/=])[A-Za-z0-9_\-*+/=]{12,}(?![A-Za-z0-9_\-*+/=])",
        false,
    )
});

/// Request ids a person quotes to a provider's support: never secret.
static SUPPORT_ID: LazyLock<Regex> = LazyLock::new(|| regex(r"\A(?:req_|gen-)[A-Za-z0-9]", true));

/// The value after one of these labels is a request or trace id.
static ID_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"\b(?:request[\s_-]?id|cf[\s_-]?ray|trace[\s_-]?id|trace|correlation[\s_-]?id)["']?\s*(?:[:=]|is)?\s*["'`(]?\s*$"#,
        true,
    )
});

/// Every match replaced by `replace`. An engine error hides the rest of the text.
fn sub(pattern: &Regex, text: &str, replace: impl Fn(&Captures<'_, str>) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in pattern.captures_iter(text) {
        let Ok(found) = found else {
            out.push_str(MARK);
            return out;
        };
        let whole = found.get(0).expect("group 0 is the match");
        out.push_str(&text[last..whole.start()]);
        out.push_str(&replace(&found));
        last = whole.end();
    }
    out.push_str(&text[last..]);
    out
}

fn first_chars(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or(text, |(end, _)| &text[..end])
}

/// `user:password@` in a URL. The password may hold `/` or `@`, so this hides
/// from the first `://` to the last `@` of the word.
fn hide_url_credentials(word: &str) -> String {
    match (word.find("://"), word.rfind('@')) {
        (Some(start), Some(at)) if at >= start + 3 => {
            format!("{}://{MARK}{}", &word[..start], &word[at..])
        }
        _ => word.to_string(),
    }
}

/// `text` with every value of `secrets`, URL passwords and token shapes hidden.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    let mut text = first_chars(text, MAX_SCAN).to_string();
    // Longest first: hiding a value that starts a longer one first would leave
    // the longer one's end in view.
    let mut secrets: Vec<&str> = secrets
        .iter()
        .copied()
        .filter(|secret| secret.chars().count() >= MIN_SECRET_CHARS)
        .collect();
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in secrets {
        text = text.replace(secret, MARK);
    }
    if text.contains("://") {
        text = sub(&WORD, &text, |word| hide_url_credentials(&word[0]));
    }
    for (pattern, gap) in PATTERNS.iter() {
        text = sub(pattern, &text, |found| match (gap, found.get(1)) {
            (Some(gap), Some(label)) => format!("{}{gap}{MARK}", label.as_str()),
            _ => MARK.to_string(),
        });
    }
    text
}

/// Long, with letters and digits mixed and many different characters: the
/// random part of a key. Words, numbers, dates and UUID groups never are.
fn looks_random(piece: &str) -> bool {
    let distinct: std::collections::BTreeSet<char> = piece.chars().collect();
    piece.len() >= 16
        && piece.chars().filter(char::is_ascii_digit).count() >= 2
        && piece.chars().filter(char::is_ascii_alphabetic).count() >= 2
        && distinct.len() >= 10
}

/// One base64 secret, and not a path of words: the kind of character (lower,
/// upper, digit) changes often in random text.
fn looks_base64(run: &str) -> bool {
    let compact: String = run.chars().filter(char::is_ascii_alphanumeric).collect();
    if compact.len() < 20 || !looks_random(&compact) {
        return false;
    }
    let kinds: Vec<u8> = compact
        .chars()
        .map(|c| {
            if c.is_ascii_digit() {
                0
            } else {
                1 + u8::from(c.is_ascii_uppercase())
            }
        })
        .collect();
    let switches = kinds.windows(2).filter(|pair| pair[0] != pair[1]).count();
    switches as f64 >= 0.3 * compact.len() as f64
}

/// `text` with key-like words of no known shape hidden: a long random-looking
/// piece, a base64 secret, or a key with a `****` mask. Request and trace ids
/// stay, and so do words, paths, hosts, model ids and UUIDs.
pub fn hide_long_tokens(text: &str) -> String {
    let text = first_chars(text, MAX_SCAN);
    sub(&KEYISH_RUN, text, |found| {
        let whole = found.get(0).expect("group 0 is the match");
        let run = whole.as_str();
        let before = &text[..whole.start()];
        let label_from = before.char_indices().rev().nth(39).map_or(0, |(at, _)| at);
        // An engine error here means "not an id", so the run can still be hidden.
        let is_id = SUPPORT_ID.is_match(run).unwrap_or(false)
            || ID_LABEL.is_match(&before[label_from..]).unwrap_or(false);
        let masked = run.contains("****") && run.contains(|c: char| c.is_ascii_alphanumeric());
        let secret = masked
            || run.split(['-', '_', '*', '+', '/', '=']).any(looks_random)
            || (run.contains(['+', '/', '=']) && looks_base64(run));
        if secret && !is_id {
            MARK.to_string()
        } else {
            run.to_string()
        }
    })
}

/// [`redact`], then [`hide_long_tokens`]: for a model server's error message.
pub fn redact_provider_text(text: &str, secrets: &[&str]) -> String {
    hide_long_tokens(&redact(text, secrets))
}
