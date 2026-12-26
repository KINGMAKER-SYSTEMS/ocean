//! ocean-context — the handoff as a context primitive.
//!
//! A handoff is a set of claims, each with provenance, that the receiving
//! session distrusts by default and reverifies against ground truth.
//! Spec: docs/specs/ocean-context-handoff-engine.md

pub mod claim;
pub mod extract;
pub mod replay;
pub mod seams;
pub mod store;
pub mod treesitter;

pub use claim::*;
pub use extract::{extract_claims, ExtractCtx};
pub use seams::{
    is_repo_relative, Baseline, Borrowed, Borrower, ConfidenceRecencyTrust, FileExistsResolver,
    NoBorrow, Resolution, Resolver, Retriever, SubstringRetriever, TrustContext, TrustModel,
    VelocityDecayTrust, VelocityMeter, VELOCITY_WINDOW_DAYS, WORKTREE,
};
pub use treesitter::TreeSitterResolver;

use anyhow::Result;
use std::path::{Path, PathBuf};

/// Write a codified handoff into `dir`. Returns the path written.
pub fn write_handoff(dir: &Path, handoff: &Handoff) -> Result<PathBuf> {
    store::write_handoff(dir, handoff)
}

/// Most recent handoff for (repo, branch), claims sorted most-trusted-first
/// by the stub TrustModel. `now` is unix seconds (passed in, never computed).
pub fn read_freshest(dir: &Path, repo: &str, branch: &str, now: i64) -> Result<Option<Handoff>> {
    let Some(mut h) = store::read_freshest(dir, repo, branch)? else {
        return Ok(None);
    };
    let trust = ConfidenceRecencyTrust::default();
    let ctx = TrustContext::new(now, h.written_at);
    h.claims
        .sort_by(|a, b| trust.trust(b, &ctx).total_cmp(&trust.trust(a, &ctx)));
    Ok(Some(h))
}

/// Re-resolve every anchored claim at `at_commit` (or [`WORKTREE`]); update
/// statuses and append history events. Anchorless claims are left untouched —
/// there is nothing to check. Returns (claim id, resolution) per checked claim.
///
/// **The first reverify stamps baselines.** Every symbol-bearing anchor that
/// arrived without a `sig_hash` (everything `extract_claims` and hand-written
/// handoffs produce) gets its write-time shape hash computed at the claim's
/// anchor commit via [`Resolver::baseline_at`] and stamped onto the in-memory
/// handoff — the caller persists it (the store round-trips `sig_hash`), so
/// the SECOND reverify can flag a shape change. Resolvers without baseline
/// support (the v1 file-exists stub) return `Unsupported` and behave exactly
/// as before. When the baseline CANNOT be computed at the anchor commit, the
/// claim was never attestable — the birth-check analog: absent-at-birth is
/// `Dead`, an unparseable birth revision is `Unresolvable`. It must never
/// fall back to verified-by-name.
pub fn reverify(
    handoff: &mut Handoff,
    resolver: &dyn Resolver,
    at_commit: &str,
    now: i64,
    by_session: &str,
) -> Vec<(String, Resolution)> {
    // Evidence-first ranking: any CHECKABLE resolution — positive (Resolves)
    // or negative (Dead) — outranks Unresolvable, so an uncheckable sibling
    // anchor can never mask a dead one. Unresolvable wins only when NO anchor
    // produced evidence at all (schema friction #2). Among checkable
    // resolutions, most-alive wins: a claim with one resolving anchor still
    // holds, matching the replay harness's any-resolves semantics.
    fn rank(r: Resolution) -> u8 {
        match r {
            Resolution::Resolves(_) => 4,
            Resolution::Renamed => 3,
            Resolution::Stale => 2,
            Resolution::Dead => 1,
            Resolution::Unresolvable => 0,
        }
    }
    let mut out = Vec::new();
    for claim in &mut handoff.claims {
        if claim.provenance.anchors.is_empty() {
            continue;
        }
        let birth_commit = claim.provenance.commit_sha.clone();
        let outcomes: Vec<AnchorOutcome> = claim
            .provenance
            .anchors
            .iter_mut()
            .map(|anchor| resolve_stamping_baseline(resolver, anchor, &birth_commit, at_commit))
            .collect();
        // Does the claim have an anchor that genuinely ATTESTED at birth (the
        // real subject)? If so, anchors that were unattestable at birth are
        // non-attesting in either direction — excluded to Unresolvable, exactly
        // as the replay walk does — so a ghost neither holds the claim nor lets
        // its `Dead` become the verdict. If NO anchor attested at birth, none
        // is excluded: birth verdicts stand, so a lone never-true anchor is
        // still Dead. Note: an Unsupported/uncheckable anchor (e.g. a B1 anchor
        // on a language it can't parse) attested nothing and does NOT count.
        let has_attestable_sibling = outcomes.iter().any(|o| o.attested_at_birth);
        let mut best = Resolution::Unresolvable;
        for o in &outcomes {
            let r = if o.birth_unattestable && has_attestable_sibling {
                Resolution::Unresolvable
            } else {
                o.resolution
            };
            if rank(r) > rank(best) {
                best = r;
            }
        }
        claim.status = match best {
            Resolution::Resolves(_) => ClaimStatus::Verified,
            Resolution::Renamed => ClaimStatus::Reverify,
            Resolution::Stale => ClaimStatus::Stale,
            // No anchor this resolver can check: flag for attention — the
            // machine neither confirmed nor refuted anything.
            Resolution::Unresolvable => ClaimStatus::Reverify,
            Resolution::Dead => ClaimStatus::Dead,
        };
        // Event vocabulary: "reverified" when the claim still stands in some
        // form, "killed" when its anchors are gone, "unresolvable" when the
        // resolver could not check it (an honest non-verdict; never recorded
        // as a reverification).
        let event = match best {
            Resolution::Dead => "killed".to_string(),
            Resolution::Unresolvable => "unresolvable".to_string(),
            _ => "reverified".to_string(),
        };
        claim.history.push(ClaimEvent {
            at: now,
            event,
            by_session: by_session.to_string(),
        });
        out.push((claim.id.clone(), best));
    }
    out
}

/// One anchor's reverify outcome.
///
/// - `resolution`: its resolution at `at_commit`.
/// - `birth_unattestable`: the anchor was NOT attestable at its own birth
///   commit (absent symbol, or unreadable/unparseable birth blob). Its later
///   `resolve` is a ghost and its `Dead` is not the claim's death — but only
///   when a SIBLING genuinely attested at birth (see below).
/// - `attested_at_birth`: the anchor genuinely had evidence at birth — a
///   stamped symbol baseline, or a non-symbol/Unsupported anchor that still
///   resolves to a CHECKABLE result now. This is the "real subject" test: an
///   `Unsupported` anchor that only resolves `Unresolvable` (e.g. a
///   `TreeSitterResolver` anchor on a language B1 can't parse) attested
///   nothing and must NOT license suppressing a sibling's real `Dead`.
struct AnchorOutcome {
    resolution: Resolution,
    birth_unattestable: bool,
    attested_at_birth: bool,
}

/// Resolve one anchor, stamping its write-time baseline first when it is
/// symbol-bearing and unseeded. An empty/unknown birth commit cannot be
/// probed — skip seeding and resolve as before (never guess a baseline).
fn resolve_stamping_baseline(
    resolver: &dyn Resolver,
    anchor: &mut claim::Anchor,
    birth_commit: &str,
    at_commit: &str,
) -> AnchorOutcome {
    // `stamped_baseline` is true when this anchor got a real write-time shape
    // hash at birth — it attested regardless of how it resolves now.
    let mut stamped_baseline = false;
    if anchor.symbol.is_some() && anchor.sig_hash.is_none() && !birth_commit.is_empty() {
        match resolver.baseline_at(anchor, birth_commit) {
            Baseline::Unsupported => {}
            Baseline::Stamped(hash) => {
                anchor.sig_hash = Some(hash);
                stamped_baseline = true;
            }
            // Never attestable at its own anchor commit. The birth verdict
            // (Dead / Unresolvable) holds if this is the claim's only kind of
            // anchor, but a sibling that DID attest must not be dragged down by
            // it — the caller decides, using `birth_unattestable`.
            Baseline::Unattestable => {
                return AnchorOutcome {
                    resolution: Resolution::Dead,
                    birth_unattestable: true,
                    attested_at_birth: false,
                }
            }
            Baseline::Unparseable => {
                return AnchorOutcome {
                    resolution: Resolution::Unresolvable,
                    birth_unattestable: true,
                    attested_at_birth: false,
                }
            }
        }
    }
    let resolution = resolver.resolve(anchor, at_commit);
    // Attested at birth iff: a symbol baseline was stamped (B1), OR this is a
    // non-symbol / Unsupported anchor that still produces CHECKABLE evidence
    // now (a live file-only anchor). An Unsupported anchor that only resolves
    // Unresolvable attested nothing and is not the claim's "real subject".
    let attested_at_birth = stamped_baseline || !matches!(resolution, Resolution::Unresolvable);
    AnchorOutcome {
        resolution,
        birth_unattestable: false,
        attested_at_birth,
    }
}

#[cfg(test)]
mod tests {
    //! Network-free, git-free tests of the per-branch rules in
    //! `resolve_stamping_baseline` and the ranking in `reverify`, driven by an
    //! in-memory [`Resolver`] with fixed answers per anchor.
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// Fixed answers keyed by the anchor's symbol (or file when symbol-less).
    #[derive(Default)]
    struct FakeResolver {
        answers: HashMap<String, (Baseline, Resolution)>,
        baseline_calls: RefCell<Vec<(String, String)>>,
        resolve_calls: RefCell<Vec<String>>,
    }

    fn key(anchor: &Anchor) -> String {
        anchor
            .symbol
            .clone()
            .or_else(|| anchor.file.clone())
            .expect("test anchor has a symbol or file")
    }

    impl FakeResolver {
        fn with(mut self, k: &str, baseline: Baseline, resolution: Resolution) -> Self {
            self.answers.insert(k.to_string(), (baseline, resolution));
            self
        }
    }

    impl Resolver for FakeResolver {
        fn resolve(&self, anchor: &Anchor, _at_commit: &str) -> Resolution {
            let k = key(anchor);
            self.resolve_calls.borrow_mut().push(k.clone());
            self.answers[&k].1
        }

        fn baseline_at(&self, anchor: &Anchor, at_commit: &str) -> Baseline {
            let k = key(anchor);
            self.baseline_calls
                .borrow_mut()
                .push((k.clone(), at_commit.to_string()));
            self.answers[&k].0.clone()
        }
    }

    fn sym(name: &str) -> Anchor {
        Anchor {
            file: Some("src/a.rs".to_string()),
            symbol: Some(name.to_string()),
            lines: vec![],
            sig_hash: None,
        }
    }

    fn file_only(path: &str) -> Anchor {
        Anchor {
            file: Some(path.to_string()),
            symbol: None,
            lines: vec![],
            sig_hash: None,
        }
    }

    fn claim(id: &str, birth: &str, anchors: Vec<Anchor>) -> Claim {
        Claim {
            id: id.to_string(),
            text: format!("claim {id}"),
            provenance: Provenance {
                anchors,
                tickets: vec![],
                commit_sha: birth.to_string(),
            },
            status: ClaimStatus::Asserted,
            knowledge_tier: KnowledgeTier::Individual,
            ps_anchor: None,
            confidence: 0.5,
            borrowed_from: None,
            history: vec![],
        }
    }

    fn handoff(claims: Vec<Claim>) -> Handoff {
        Handoff {
            session_id: "s1".to_string(),
            parent_session: None,
            repo: "r".to_string(),
            branch: "b".to_string(),
            commit_anchor: "abc".to_string(),
            scope_ring: ScopeRing::Branch,
            velocity_at_write: Velocity {
                v_code: 0.0,
                v_sem: 0.0,
            },
            written_at: 0,
            narrative: String::new(),
            claims,
        }
    }

    /// Reverify a single claim and return its (resolution, status, last event).
    fn verdict(resolver: &FakeResolver, anchors: Vec<Anchor>) -> (Resolution, ClaimStatus, String) {
        let mut h = handoff(vec![claim("c1", "birth", anchors)]);
        let out = reverify(&mut h, resolver, "head", 10, "sess");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "c1");
        let c = &h.claims[0];
        (out[0].1, c.status, c.history.last().unwrap().event.clone())
    }

    // ---- resolve_stamping_baseline: one test per Baseline variant ----

    #[test]
    fn unsupported_baseline_resolves_without_stamping() {
        let r = FakeResolver::default().with("f", Baseline::Unsupported, Resolution::Stale);
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert_eq!(a.sig_hash, None);
        assert_eq!(o.resolution, Resolution::Stale);
        assert!(!o.birth_unattestable);
        // Checkable result now => attested, even without a stamped baseline.
        assert!(o.attested_at_birth);
        assert_eq!(
            *r.baseline_calls.borrow(),
            vec![("f".to_string(), "birth".to_string())]
        );
    }

    #[test]
    fn unsupported_baseline_unresolvable_attests_nothing() {
        let r = FakeResolver::default().with("f", Baseline::Unsupported, Resolution::Unresolvable);
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert_eq!(o.resolution, Resolution::Unresolvable);
        assert!(!o.birth_unattestable);
        assert!(!o.attested_at_birth);
    }

    #[test]
    fn stamped_baseline_sets_sig_hash_and_attests() {
        // Even when the anchor cannot be checked now, a stamped birth baseline
        // means it attested at birth.
        let r = FakeResolver::default().with(
            "f",
            Baseline::Stamped("h1".to_string()),
            Resolution::Unresolvable,
        );
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert_eq!(a.sig_hash.as_deref(), Some("h1"));
        assert_eq!(o.resolution, Resolution::Unresolvable);
        assert!(!o.birth_unattestable);
        assert!(o.attested_at_birth);
        assert_eq!(*r.resolve_calls.borrow(), vec!["f".to_string()]);
    }

    #[test]
    fn unattestable_baseline_is_dead_and_birth_unattestable() {
        // The fake would resolve it as live; the birth verdict must win and
        // resolve must not be consulted.
        let r =
            FakeResolver::default().with("f", Baseline::Unattestable, Resolution::Resolves(1.0));
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert_eq!(a.sig_hash, None);
        assert_eq!(o.resolution, Resolution::Dead);
        assert!(o.birth_unattestable);
        assert!(!o.attested_at_birth);
        assert!(r.resolve_calls.borrow().is_empty());
    }

    #[test]
    fn unparseable_baseline_is_unresolvable_and_birth_unattestable() {
        let r = FakeResolver::default().with("f", Baseline::Unparseable, Resolution::Resolves(1.0));
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert_eq!(a.sig_hash, None);
        assert_eq!(o.resolution, Resolution::Unresolvable);
        assert!(o.birth_unattestable);
        assert!(!o.attested_at_birth);
        assert!(r.resolve_calls.borrow().is_empty());
    }

    // ---- when baseline_at is never called ----

    #[test]
    fn empty_birth_commit_skips_baseline_probe() {
        let r =
            FakeResolver::default().with("f", Baseline::Unattestable, Resolution::Resolves(0.9));
        let mut a = sym("f");
        let o = resolve_stamping_baseline(&r, &mut a, "", "head");
        assert!(r.baseline_calls.borrow().is_empty());
        assert_eq!(a.sig_hash, None);
        assert_eq!(o.resolution, Resolution::Resolves(0.9));
        assert!(!o.birth_unattestable);
        assert!(o.attested_at_birth);
    }

    #[test]
    fn non_symbol_anchor_skips_baseline_probe() {
        let r = FakeResolver::default().with(
            "src/b.rs",
            Baseline::Stamped("h".to_string()),
            Resolution::Resolves(1.0),
        );
        let mut a = file_only("src/b.rs");
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert!(r.baseline_calls.borrow().is_empty());
        assert_eq!(a.sig_hash, None);
        assert_eq!(o.resolution, Resolution::Resolves(1.0));
    }

    #[test]
    fn already_seeded_anchor_skips_baseline_probe() {
        let r = FakeResolver::default().with(
            "f",
            Baseline::Stamped("new".to_string()),
            Resolution::Stale,
        );
        let mut a = sym("f");
        a.sig_hash = Some("old".to_string());
        let o = resolve_stamping_baseline(&r, &mut a, "birth", "head");
        assert!(r.baseline_calls.borrow().is_empty());
        assert_eq!(a.sig_hash.as_deref(), Some("old"));
        assert_eq!(o.resolution, Resolution::Stale);
    }

    // ---- reverify ranking and sibling exclusion ----

    #[test]
    fn reverify_ranks_most_alive_resolution_first() {
        let order = [
            Resolution::Resolves(1.0),
            Resolution::Renamed,
            Resolution::Stale,
            Resolution::Dead,
            Resolution::Unresolvable,
        ];
        for (i, hi) in order.iter().enumerate() {
            for lo in &order[i + 1..] {
                // Both anchor orders, so the result is not position-dependent.
                for (first, second) in [(*hi, *lo), (*lo, *hi)] {
                    let r = FakeResolver::default()
                        .with("x", Baseline::Unsupported, first)
                        .with("y", Baseline::Unsupported, second);
                    let (res, _, _) = verdict(&r, vec![sym("x"), sym("y")]);
                    assert_eq!(res, *hi, "{hi:?} should beat {lo:?}");
                }
            }
        }
    }

    #[test]
    fn reverify_maps_resolution_to_status_and_event() {
        let cases = [
            (
                Resolution::Resolves(1.0),
                ClaimStatus::Verified,
                "reverified",
            ),
            (Resolution::Renamed, ClaimStatus::Reverify, "reverified"),
            (Resolution::Stale, ClaimStatus::Stale, "reverified"),
            (Resolution::Dead, ClaimStatus::Dead, "killed"),
            (
                Resolution::Unresolvable,
                ClaimStatus::Reverify,
                "unresolvable",
            ),
        ];
        for (res, status, event) in cases {
            let r = FakeResolver::default().with("x", Baseline::Unsupported, res);
            let (got, st, ev) = verdict(&r, vec![sym("x")]);
            assert_eq!(got, res);
            assert_eq!(st, status);
            assert_eq!(ev, event);
        }
    }

    #[test]
    fn attesting_anchor_keeps_verdict_over_unattestable_sibling() {
        let r = FakeResolver::default()
            .with(
                "real",
                Baseline::Stamped("h".to_string()),
                Resolution::Resolves(1.0),
            )
            .with("ghost", Baseline::Unattestable, Resolution::Resolves(1.0));
        let (res, status, event) = verdict(&r, vec![sym("ghost"), sym("real")]);
        assert_eq!(res, Resolution::Resolves(1.0));
        assert_eq!(status, ClaimStatus::Verified);
        assert_eq!(event, "reverified");
    }

    #[test]
    fn unattestable_sibling_does_not_make_attesting_claim_dead() {
        // The attesting anchor can't be checked now; the ghost's birth `Dead`
        // must be excluded rather than become the claim's verdict.
        let r = FakeResolver::default()
            .with(
                "real",
                Baseline::Stamped("h".to_string()),
                Resolution::Unresolvable,
            )
            .with("ghost", Baseline::Unattestable, Resolution::Dead);
        let (res, status, event) = verdict(&r, vec![sym("real"), sym("ghost")]);
        assert_eq!(res, Resolution::Unresolvable);
        assert_eq!(status, ClaimStatus::Reverify);
        assert_eq!(event, "unresolvable");
    }

    #[test]
    fn attesting_dead_anchor_still_kills_claim_next_to_unattestable_sibling() {
        let r = FakeResolver::default()
            .with("real", Baseline::Stamped("h".to_string()), Resolution::Dead)
            .with("ghost", Baseline::Unattestable, Resolution::Dead);
        let (res, status, _) = verdict(&r, vec![sym("ghost"), sym("real")]);
        assert_eq!(res, Resolution::Dead);
        assert_eq!(status, ClaimStatus::Dead);
    }

    #[test]
    fn lone_unattestable_anchor_stays_dead() {
        let r = FakeResolver::default().with(
            "ghost",
            Baseline::Unattestable,
            Resolution::Resolves(1.0),
        );
        let (res, status, event) = verdict(&r, vec![sym("ghost")]);
        assert_eq!(res, Resolution::Dead);
        assert_eq!(status, ClaimStatus::Dead);
        assert_eq!(event, "killed");
    }

    #[test]
    fn unparseable_sibling_does_not_count_as_attesting() {
        // Unparseable + Unattestable: nobody attested, so no exclusion; the
        // birth Dead stands over the birth Unresolvable.
        let r = FakeResolver::default()
            .with("a", Baseline::Unparseable, Resolution::Resolves(1.0))
            .with("b", Baseline::Unattestable, Resolution::Resolves(1.0));
        let (res, _, _) = verdict(&r, vec![sym("a"), sym("b")]);
        assert_eq!(res, Resolution::Dead);
    }

    #[test]
    fn lone_unparseable_anchor_is_unresolvable() {
        let r = FakeResolver::default().with("a", Baseline::Unparseable, Resolution::Resolves(1.0));
        let (res, status, event) = verdict(&r, vec![sym("a")]);
        assert_eq!(res, Resolution::Unresolvable);
        assert_eq!(status, ClaimStatus::Reverify);
        assert_eq!(event, "unresolvable");
    }

    #[test]
    fn dead_anchor_beats_unresolvable_sibling() {
        // An unsupported anchor that only resolves Unresolvable attested
        // nothing, so it neither masks the Dead nor licenses excluding it.
        let r = FakeResolver::default()
            .with("dead", Baseline::Unsupported, Resolution::Dead)
            .with("opaque", Baseline::Unsupported, Resolution::Unresolvable);
        let (res, status, _) = verdict(&r, vec![sym("opaque"), sym("dead")]);
        assert_eq!(res, Resolution::Dead);
        assert_eq!(status, ClaimStatus::Dead);
    }

    #[test]
    fn reverify_stamps_baseline_and_skips_anchorless_claims() {
        let r = FakeResolver::default().with(
            "f",
            Baseline::Stamped("h1".to_string()),
            Resolution::Resolves(1.0),
        );
        let mut h = handoff(vec![
            claim("c1", "birth", vec![sym("f")]),
            claim("c2", "birth", vec![]),
        ]);
        let out = reverify(&mut h, &r, "head", 10, "sess");
        assert_eq!(out, vec![("c1".to_string(), Resolution::Resolves(1.0))]);
        assert_eq!(
            h.claims[0].provenance.anchors[0].sig_hash.as_deref(),
            Some("h1")
        );
        assert_eq!(h.claims[1].status, ClaimStatus::Asserted);
        assert!(h.claims[1].history.is_empty());
        assert_eq!(h.claims[0].history.len(), 1);
        assert_eq!(h.claims[0].history[0].at, 10);
        assert_eq!(h.claims[0].history[0].by_session, "sess");
    }
}
