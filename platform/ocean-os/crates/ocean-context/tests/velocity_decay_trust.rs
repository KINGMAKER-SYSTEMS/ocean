//! Pure unit tests of `VelocityDecayTrust`'s formula: `half_life_secs` and
//! `trust()` driven by hand-built claims and contexts. No git, no filesystem.

use ocean_context::claim::{Claim, ClaimEvent, ClaimStatus, KnowledgeTier, Provenance, Velocity};
use ocean_context::seams::{TrustContext, TrustModel, VelocityDecayTrust};

const WRITTEN: i64 = 1_780_980_000;
const HANDOFF: i64 = 1_700_000_000;

fn claim(confidence: f32, written_at: Option<i64>) -> Claim {
    Claim {
        id: "c1".into(),
        text: "a claim".into(),
        provenance: Provenance {
            anchors: vec![],
            tickets: vec![],
            commit_sha: "abc1234".into(),
        },
        status: ClaimStatus::Verified,
        knowledge_tier: KnowledgeTier::Individual,
        ps_anchor: None,
        confidence,
        borrowed_from: None,
        history: written_at
            .map(|at| ClaimEvent {
                at,
                event: "written".into(),
                by_session: "s".into(),
            })
            .into_iter()
            .collect(),
    }
}

fn close(got: f64, want: f64) {
    assert!(
        (got - want).abs() <= want.abs() * 1e-6,
        "got {got}, want {want}"
    );
}

#[test]
fn zero_velocity_gives_base_half_life() {
    let m = VelocityDecayTrust::default();
    close(m.half_life_secs(0.0), m.h0_secs);
}

#[test]
fn negative_velocity_is_clamped_and_never_lengthens_half_life() {
    let m = VelocityDecayTrust::default();
    close(m.half_life_secs(-3.0), m.h0_secs);
    close(m.half_life_secs(-1e6), m.h0_secs);
    assert!(m.half_life_secs(-3.0) <= m.h0_secs);
}

#[test]
fn inflection_velocity_halves_half_life() {
    let m = VelocityDecayTrust::default();
    close(m.half_life_secs(5.27), m.h0_secs / 2.0);
}

#[test]
fn trust_is_half_confidence_after_one_half_life() {
    let m = VelocityDecayTrust::default();
    let ctx = TrustContext::new(WRITTEN + m.h0_secs as i64, HANDOFF);
    close(f64::from(m.trust(&claim(0.8, Some(WRITTEN)), &ctx)), 0.4);
}

#[test]
fn velocity_shortens_the_half_life_seen_by_trust() {
    let m = VelocityDecayTrust::default();
    let v = Velocity {
        v_code: 0.0,
        v_sem: 5.27,
    };
    // One baseline half-life later, a molten claim has decayed two half-lives.
    let ctx = TrustContext::new(WRITTEN + m.h0_secs as i64, HANDOFF).with_velocity(v);
    close(f64::from(m.trust(&claim(1.0, Some(WRITTEN)), &ctx)), 0.25);
}

#[test]
fn future_written_at_clamps_age_to_zero() {
    let m = VelocityDecayTrust::default();
    let ctx = TrustContext::new(WRITTEN, HANDOFF);
    close(
        f64::from(m.trust(&claim(0.9, Some(WRITTEN + 10_000)), &ctx)),
        0.9,
    );
}

#[test]
fn missing_written_event_falls_back_to_handoff_written_at() {
    let m = VelocityDecayTrust::default();
    let ctx = TrustContext::new(HANDOFF + m.h0_secs as i64, HANDOFF);
    // Decays from the handoff's written_at, not from epoch 0 (~zero trust).
    close(f64::from(m.trust(&claim(0.6, None), &ctx)), 0.3);
}
