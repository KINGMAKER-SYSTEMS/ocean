use std::fs;
use std::path::PathBuf;

use ocean_minimizer::{
    minimize, Disposition, Invocation, Minimization, PassthroughReason, Program, MAX_CAPTURE_BYTES,
};

fn fixture(path: &str) -> String {
    fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(path),
    )
    .unwrap_or_else(|error| panic!("read fixture {path}: {error}"))
}

fn assert_method_matches_free(inv: &Invocation, capture: &str, code: i32) -> Minimization {
    let via_method = inv.minimize(capture, code);
    let via_free = minimize(inv, capture, code);
    assert_eq!(via_method.text, via_free.text);
    assert_eq!(via_method.disposition, via_free.disposition);
    assert_eq!(via_method, via_free);
    via_method
}

#[test]
fn method_matches_free_function_for_supported_git_status() {
    let inv = Invocation::new(Program::Git, ["status"]);
    let raw = fixture("git/status-long.raw");
    let out = assert_method_matches_free(&inv, &raw, 0);
    assert_eq!(out.disposition, Disposition::Minimized);
    assert_eq!(out.text, fixture("git/status-long.min"));
    assert_eq!(out.original_text.as_deref(), Some(raw.as_str()));
}

#[test]
fn method_matches_free_function_for_unsupported_passthrough() {
    let inv = Invocation::new(Program::Cargo, ["metadata"]);
    let capture = "{\"packages\":[]}";
    let out = assert_method_matches_free(&inv, capture, 0);
    assert_eq!(
        out.disposition,
        Disposition::Passthrough(PassthroughReason::UnsupportedInvocation)
    );
    assert_eq!(out.text, capture);
    assert!(out.original_text.is_none());
}

#[test]
fn method_matches_free_function_for_oversized_capture() {
    let inv = Invocation::new(Program::Git, ["status"]);
    let capture = "x".repeat(MAX_CAPTURE_BYTES + 1);
    let out = assert_method_matches_free(&inv, &capture, 0);
    assert_eq!(
        out.disposition,
        Disposition::Passthrough(PassthroughReason::CaptureTooLarge)
    );
    assert_eq!(out.text, capture);
}

#[test]
fn method_forwards_exit_code_like_free_function() {
    let inv = Invocation::new(Program::Cargo, ["test", "--workspace"]);
    let raw = fixture("cargo/test-pass.raw");
    for code in [0, 1, 101, -1] {
        assert_method_matches_free(&inv, &raw, code);
    }
}
