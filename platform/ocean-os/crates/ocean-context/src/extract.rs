//! Pass-1 claim extraction: deterministically pull anchored claims out of
//! prose HANDOFF.md docs. Zero LLM. Faithful port of the validated Python
//! prototype (51-claim corpus); the regression tests freeze its behavior.

use crate::claim::{Anchor, Claim, ClaimEvent, ClaimStatus, KnowledgeTier, Provenance};
use regex::Regex;
use std::sync::OnceLock;

pub struct ExtractCtx<'a> {
    /// Commit the claims are dated against.
    pub commit_sha: &'a str,
    /// Unix seconds for the `written` history event.
    pub now: i64,
    pub by_session: &'a str,
}

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"([A-Za-z0-9_./-]+\.(?:rs|ts|tsx|js|jsx|py|go|toml|md|sql|json))(?::(\d+(?:[,\-–]\d+)*))?",
        )
        .expect("anchor regex")
    })
}

fn ticket_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b([A-Z]{2,}-\d+)\b").expect("ticket regex"))
}

fn symbol_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"`([a-zA-Z_][a-zA-Z0-9_]*(?:::[a-zA-Z0-9_]+)*)\(?\)?`").expect("symbol regex")
    })
}

fn verified_hdr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(verified|ground truth|already done|current state|don.?t re-?verify)")
            .expect("verified header regex")
    })
}

pub fn extract_claims(text: &str, ctx: &ExtractCtx) -> Vec<Claim> {
    let mut claims = Vec::new();
    let mut in_verified = false;
    for raw in text.lines() {
        if raw.starts_with('#') {
            in_verified = verified_hdr_re().is_match(raw);
        }
        let l = raw
            .trim_matches(|c: char| matches!(c, ' ' | '\t' | '-' | '*' | '•'))
            .trim();
        if l.chars().count() < 12 {
            continue;
        }
        let mut anchors = Vec::new();
        let mut anchor_spans: Vec<(usize, usize)> = Vec::new();
        for cap in anchor_re().captures_iter(l) {
            let mut lines = Vec::new();
            if let Some(ls) = cap.get(2) {
                for part in ls.as_str().split(',') {
                    let part = part.replace('–', "-");
                    if part.contains('-') {
                        // Faithful to the prototype: a range contributes its
                        // first two dash-separated endpoints ("10-20-30" → 10, 20).
                        for end in part.split('-').take(2) {
                            if let Ok(n) = end.parse::<u32>() {
                                lines.push(n);
                            }
                        }
                    } else if let Ok(n) = part.parse::<u32>() {
                        lines.push(n);
                    }
                }
            }
            let whole = cap.get(0).expect("capture 0");
            anchor_spans.push((whole.start(), whole.end()));
            anchors.push(Anchor {
                file: Some(cap[1].to_string()),
                symbol: None,
                lines,
                sig_hash: None,
            });
        }
        if anchors.is_empty() {
            continue; // pass-1: only structurally-anchored claims
        }
        pair_symbols(l, &mut anchors, &anchor_spans);
        // A line can carry several tickets — keep them all, first-seen order,
        // deduped (schema friction #3).
        let mut tickets: Vec<String> = Vec::new();
        for cap in ticket_re().captures_iter(l) {
            let t = cap[1].to_string();
            if !tickets.contains(&t) {
                tickets.push(t);
            }
        }
        // F3: confidence is DERIVED from anchor richness, never free-typed.
        let confidence = Claim::derive_confidence(&anchors, in_verified);
        claims.push(Claim {
            id: format!("c{}", claims.len() + 1),
            text: l.chars().take(280).collect(),
            provenance: Provenance {
                anchors,
                tickets,
                commit_sha: ctx.commit_sha.to_string(),
            },
            status: if in_verified {
                ClaimStatus::Verified
            } else {
                ClaimStatus::Asserted
            },
            knowledge_tier: KnowledgeTier::Individual,
            ps_anchor: None,
            confidence,
            borrowed_from: None,
            history: vec![ClaimEvent {
                at: ctx.now,
                event: "written".to_string(),
                by_session: ctx.by_session.to_string(),
            }],
        });
    }
    claims
}

/// Pair backticked symbols with anchors by PROXIMITY in the source line, not
/// by blind index-zipping (schema friction #4: zip-pairing mispairs as soon as
/// symbol and anchor counts diverge — e.g. `nav.rs` + `input.rs` with five
/// symbols). Each symbol attaches to the nearest anchor span; when several
/// symbols compete for one anchor, the closest wins; anchors with no nearby
/// symbol stay symbol-less. Caps at 6 symbols like the prototype's
/// claim-level list.
fn pair_symbols(line: &str, anchors: &mut [Anchor], anchor_spans: &[(usize, usize)]) {
    debug_assert_eq!(anchors.len(), anchor_spans.len());
    // Gap between two half-open spans; 0 when they overlap.
    let gap = |a: (usize, usize), b: (usize, usize)| -> usize {
        if a.1 <= b.0 {
            b.0 - a.1
        } else {
            a.0.saturating_sub(b.1)
        }
    };
    // distance of the symbol currently held by each anchor
    let mut held: Vec<Option<usize>> = vec![None; anchors.len()];
    for cap in symbol_re().captures_iter(line).take(6) {
        let whole = cap.get(0).expect("capture 0");
        let span = (whole.start(), whole.end());
        let Some((idx, dist)) = anchor_spans
            .iter()
            .enumerate()
            .map(|(i, &a)| (i, gap(span, a)))
            .min_by_key(|&(_, d)| d)
        else {
            return; // no anchors (callers guarantee otherwise)
        };
        if held[idx].is_none_or(|d| dist < d) {
            held[idx] = Some(dist);
            anchors[idx].symbol = Some(cap[1].to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-built anchor as it leaves pass 1's file scan: file set, symbol
    /// still `None`, no line pins.
    fn anchor(file: &str) -> Anchor {
        Anchor {
            file: Some(file.to_string()),
            symbol: None,
            lines: Vec::new(),
            sig_hash: None,
        }
    }

    /// Half-open byte span of `needle` in `line`, matching what anchor_re
    /// reports for the same text.
    fn span_of(line: &str, needle: &str) -> (usize, usize) {
        let start = line
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} not on line"));
        (start, start + needle.len())
    }

    #[test]
    fn pair_symbols_attaches_symbol_right_after_one_anchor() {
        let line = "routing now lives in src/nav.rs `resolve_route` per the handoff";
        let mut anchors = vec![anchor("src/nav.rs")];
        let spans = vec![span_of(line, "src/nav.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol.as_deref(), Some("resolve_route"));
    }

    #[test]
    fn pair_symbols_pairs_each_symbol_with_its_nearest_anchor_not_by_index() {
        // `a` trails nav.rs on the left, `b` trails input.rs on the right;
        // each must land on the anchor it sits beside.
        let line = "`a` src/nav.rs handles entry while src/input.rs `b` normalizes";
        let mut anchors = vec![anchor("src/nav.rs"), anchor("src/input.rs")];
        let spans = vec![span_of(line, "src/nav.rs"), span_of(line, "src/input.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol.as_deref(), Some("a"));
        assert_eq!(anchors[1].symbol.as_deref(), Some("b"));
    }

    #[test]
    fn pair_symbols_closer_symbol_wins_farther_does_not_overwrite() {
        // Far symbol attaches first; the closer one seen later displaces it.
        let line = "`far` `close` src/a.rs keeps one symbol";
        let mut anchors = vec![anchor("src/a.rs")];
        let spans = vec![span_of(line, "src/a.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol.as_deref(), Some("close"));

        // Close symbol attaches first; a farther one seen later must not
        // overwrite it.
        let line = "`close` src/a.rs then a long tail `far`";
        let mut anchors = vec![anchor("src/a.rs")];
        let spans = vec![span_of(line, "src/a.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol.as_deref(), Some("close"));
    }

    #[test]
    fn pair_symbols_anchor_with_no_symbols_stays_none() {
        let line = "src/a.rs owns the routing table and nothing symbol-shaped";
        let mut anchors = vec![anchor("src/a.rs")];
        let spans = vec![span_of(line, "src/a.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol, None);
    }

    #[test]
    fn pair_symbols_caps_at_six_symbols_per_line() {
        // Seven symbols, each strictly nearest its own anchor (gap 1 vs the
        // comma-space gap 2 to the next): the 6-symbol cap drops `s7`, so
        // f7.rs keeps symbol None even though `s7` sits right beside it.
        let line =
            "f1.rs `s1`, f2.rs `s2`, f3.rs `s3`, f4.rs `s4`, f5.rs `s5`, f6.rs `s6`, f7.rs `s7`";
        let mut anchors: Vec<Anchor> = (1..=7).map(|i| anchor(&format!("f{i}.rs"))).collect();
        let spans: Vec<(usize, usize)> = (1..=7)
            .map(|i| span_of(line, &format!("f{i}.rs")))
            .collect();
        pair_symbols(line, &mut anchors, &spans);
        for (i, expected) in ["s1", "s2", "s3", "s4", "s5", "s6"].into_iter().enumerate() {
            assert_eq!(anchors[i].symbol.as_deref(), Some(expected));
        }
        assert_eq!(anchors[6].symbol, None);
    }

    #[test]
    fn pair_symbols_captures_call_and_path_forms_ignores_unbackticked() {
        // `foo()` captures "foo" (parens stripped by the regex), `a::b` keeps
        // its path form. plainword is CLOSER to src/b.rs than `a::b` is, so
        // b holding "a::b" proves un-backticked words never enter the race.
        let line = "src/a.rs `foo()` then src/b.rs plainword `a::b` last";
        let mut anchors = vec![anchor("src/a.rs"), anchor("src/b.rs")];
        let spans = vec![span_of(line, "src/a.rs"), span_of(line, "src/b.rs")];
        pair_symbols(line, &mut anchors, &spans);
        assert_eq!(anchors[0].symbol.as_deref(), Some("foo"));
        assert_eq!(anchors[1].symbol.as_deref(), Some("a::b"));
    }
}
