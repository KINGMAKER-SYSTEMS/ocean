//! Ranks the display text kept by the session index against one search.

use super::index::decoded;
use crate::{HistoryMatchKind, HistorySearchHit};
use ocean_core::{SessionId, SessionSummary};
use rusqlite::Connection;
use std::{cmp::Ordering, ops::Range};

const EXCERPT_CHARS: usize = 240;

/// `text` with every run of whitespace replaced by one space.
pub(super) fn single_spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The best `limit` entries for `query`, best first.
///
/// Every entry is read, but only the kept ones are held: memory follows `limit`,
/// not the number of matches.
pub(super) fn search(
    index: &Connection,
    query: &str,
    limit: usize,
) -> rusqlite::Result<Vec<HistorySearchHit>> {
    let query = Query::new(query);
    let mut best = Vec::<Found>::new();
    // CROSS JOIN keeps `sessions` the outer table, so each session is resolved
    // to its current copy once instead of once per entry.
    let mut statement = index.prepare_cached(
        "SELECT entries.id, session, message, timestamp_ms, text
         FROM sessions CROSS JOIN entries ON entries.file = sessions.id",
    )?;
    let mut entries = statement.query([])?;
    while let Some(entry) = entries.next()? {
        let text = entry.get_ref(4)?.as_str()?.to_lowercase();
        // Scattered letters cannot displace a full list of phrases and words.
        let fuzzy = best.len() < limit
            || best
                .last()
                .is_some_and(|worst| worst.kind == HistoryMatchKind::Fuzzy);
        let Some(matched) = query.find(&text, fuzzy) else {
            continue;
        };
        let found = Found {
            entry: entry.get(0)?,
            session: entry.get(1)?,
            message: entry.get(2)?,
            timestamp_ms: entry.get(3)?,
            kind: matched.kind,
            score: matched.score,
            place: char_range(&text, matched.place),
        };
        let rank = best.partition_point(|kept| kept.compare(&found).is_lt());
        if rank < limit {
            best.insert(rank, found);
            best.truncate(limit);
        }
    }
    best.into_iter().map(|found| found.hit(index)).collect()
}

struct Found {
    entry: i64,
    session: SessionId,
    message: u32,
    timestamp_ms: Option<i64>,
    kind: HistoryMatchKind,
    score: f64,
    place: Range<usize>,
}

impl Found {
    /// Best first: the kind of match, its score, then the newest entry. The
    /// entry's own place decides between equals, so an order never flickers.
    fn compare(&self, other: &Self) -> Ordering {
        self.kind
            .cmp(&other.kind)
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| other.timestamp_ms.cmp(&self.timestamp_ms))
            .then_with(|| (self.session, self.message).cmp(&(other.session, other.message)))
    }

    fn hit(self, index: &Connection) -> rusqlite::Result<HistorySearchHit> {
        index
            .prepare_cached(
                "SELECT role, text, summary
                 FROM entries JOIN files ON files.id = entries.file
                 WHERE entries.id = ?1",
            )?
            .query_row([self.entry], |row| {
                let session: SessionSummary = decoded(row, 2)?;
                Ok(HistorySearchHit {
                    hit_id: format!("{}:{}", self.session, self.message),
                    session_id: self.session,
                    session_title: session.title,
                    role: row.get(0)?,
                    excerpt: excerpt(row.get_ref(1)?.as_str()?, &self.place),
                    timestamp_ms: self.timestamp_ms,
                    workspace_root: session.workspace_root,
                    score: self.score,
                    match_kind: self.kind,
                })
            })
    }
}

/// A search in lowercase: the phrase, its words, and its letters and digits.
struct Query {
    phrase: String,
    words: Vec<String>,
    letters: Vec<char>,
}

struct Match {
    kind: HistoryMatchKind,
    score: f64,
    /// Bytes of the lowercase text.
    place: Range<usize>,
}

impl Query {
    fn new(query: &str) -> Self {
        let phrase = single_spaced(query).to_lowercase();
        Self {
            words: words(&phrase).map(|(_, word)| word.to_owned()).collect(),
            letters: phrase.chars().filter(|c| c.is_alphanumeric()).collect(),
            phrase,
        }
    }

    /// Find the query in lowercase `text`: the phrase as it stands, else all of
    /// its words, else (when `fuzzy`) its letters in order.
    fn find(&self, text: &str, fuzzy: bool) -> Option<Match> {
        self.exact(text)
            .or_else(|| self.lexical(text))
            .or_else(|| fuzzy.then(|| self.fuzzy(text)).flatten())
    }

    fn exact(&self, text: &str) -> Option<Match> {
        let start = text.find(&self.phrase)?;
        let share = self.phrase.chars().count() as f64 / text.chars().count() as f64;
        Some(Match {
            kind: HistoryMatchKind::Exact,
            score: 3.0 + share * 0.5,
            place: start..start + self.phrase.len(),
        })
    }

    fn lexical(&self, text: &str) -> Option<Match> {
        if self.words.is_empty() || !self.words.iter().all(|word| text.contains(word)) {
            return None;
        }
        let text_words = words(text).collect::<Vec<_>>();
        let mut place = text.len()..0;
        for word in &self.words {
            let (start, _) = text_words.iter().find(|(_, found)| found == word)?;
            place = place.start.min(*start)..place.end.max(start + word.len());
        }
        let share = self.words.len() as f64 / text_words.len() as f64;
        Some(Match {
            kind: HistoryMatchKind::Lexical,
            score: 2.0 + share.min(1.0) * 0.5,
            place,
        })
    }

    fn fuzzy(&self, text: &str) -> Option<Match> {
        let (first, rest) = self.letters.split_first()?;
        let start = text.find(*first)?;
        let mut end = start + first.len_utf8();
        for letter in rest {
            end += text[end..].find(*letter)? + letter.len_utf8();
        }
        let wanted = self.letters.len() as f64;
        let compactness = wanted / letters_in(&text[start..end]);
        let coverage = wanted / letters_in(text);
        Some(Match {
            kind: HistoryMatchKind::Fuzzy,
            score: 1.0 + compactness * 0.75 + coverage * 0.24,
            place: start..end,
        })
    }
}

/// The runs of letters and digits in `text`, each with the byte it starts at.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let is_gap = |c: char| !c.is_alphanumeric();
    let mut next = 0;
    text.split_inclusive(is_gap).filter_map(move |run| {
        let start = next;
        next += run.len();
        let word = run.trim_end_matches(is_gap);
        (!word.is_empty()).then_some((start, word))
    })
}

fn letters_in(text: &str) -> f64 {
    text.chars().filter(|c| c.is_alphanumeric()).count() as f64
}

fn char_range(text: &str, bytes: Range<usize>) -> Range<usize> {
    let start = text[..bytes.start].chars().count();
    start..start + text[bytes].chars().count()
}

/// At most [`EXCERPT_CHARS`] of `text` with the match in the middle.
fn excerpt(text: &str, place: &Range<usize>) -> String {
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() <= EXCERPT_CHARS {
        return text.to_owned();
    }
    let shown = EXCERPT_CHARS - 2;
    let start = place
        .start
        .midpoint(place.end)
        .saturating_sub(shown / 2)
        .min(chars.len() - shown);
    let end = start + shown;
    let mut excerpt = String::new();
    if start > 0 {
        excerpt.push('…');
    }
    excerpt.extend(&chars[start..end]);
    if end < chars.len() {
        excerpt.push('…');
    }
    excerpt
}

#[cfg(test)]
mod tests {
    use super::*;
    use HistoryMatchKind::{Exact, Fuzzy, Lexical};

    fn find(query: &str, text: &str) -> Option<(HistoryMatchKind, String)> {
        let text = text.to_lowercase();
        Query::new(query)
            .find(&text, true)
            .map(|found| (found.kind, text[found.place].to_owned()))
    }

    #[test]
    fn a_phrase_beats_its_words_and_words_beat_their_letters() {
        for (text, expected) in [
            ("The Blue Ocean rolls.", Some((Exact, "blue ocean"))),
            (
                "Ocean, calm and blue",
                Some((Lexical, "ocean, calm and blue")),
            ),
            ("Bluer oceans", Some((Fuzzy, "bluer ocean"))),
            ("ocean", None),
        ] {
            assert_eq!(
                find("  blue \n OCEAN ", text),
                expected.map(|(kind, place)| (kind, place.to_owned())),
                "{text:?}"
            );
        }
    }

    /// Words match whole, wherever punctuation puts their edges.
    #[test]
    fn words_match_whole_and_across_punctuation() {
        assert_eq!(find("fix parser", "parser_fix").unwrap().0, Lexical);
        assert_eq!(find("fix parser", "prefixed parsers").unwrap().0, Fuzzy);
        assert_eq!(find("ÉCOLE été", "été à l'école").unwrap().0, Lexical);
    }

    #[test]
    fn closer_matches_score_higher_within_a_kind() {
        let score = |query: &str, text: &str| {
            Query::new(query)
                .find(&text.to_lowercase(), true)
                .unwrap()
                .score
        };
        assert_eq!(score("ocean", "ocean"), 3.5);
        assert!(score("ocean", "ocean view") > score("ocean", "ocean view from the pier"));
        assert_eq!(score("b a", "a b"), 2.5);
        assert!(score("b a", "a b") > score("b a", "a c b"));
        assert_eq!(score("ab c", "a-bc"), 1.99);
        assert!(score("abc", "a b c") > score("abc", "a x b x c"));
        assert!(score("abc", "abzc") > score("abc", "abzc and more"));
    }

    #[test]
    fn a_query_without_letters_matches_only_as_a_phrase() {
        assert_eq!(find("->", "a -> b").unwrap().0, Exact);
        assert_eq!(find("->", "a - > b"), None);
    }

    #[test]
    fn excerpts_are_bounded_and_centred_on_the_match() {
        let text = format!("{}needle{}", "🌊".repeat(300), "é".repeat(300));
        let at = 300..306;
        let shown = excerpt(&text, &at);
        assert_eq!(shown.chars().count(), EXCERPT_CHARS);
        assert!(shown.starts_with("…🌊") && shown.ends_with("é…"), "{shown}");
        assert!(shown.contains("🌊needleé"));
        assert!(excerpt(&text, &(0..1)).starts_with('🌊'));
        assert!(excerpt(&text, &(605..606)).ends_with('é'));
        assert_eq!(excerpt("short", &(0..5)), "short");
    }
}
