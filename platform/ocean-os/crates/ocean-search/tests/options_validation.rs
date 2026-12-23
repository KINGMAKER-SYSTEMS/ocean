//! `search_bytes` request validation: pattern, line rule, context and offset rejections.

use ocean_search::{search_bytes, LineRule, OutputMode, SearchError, SearchOptions};

fn assert_invalid(options: &SearchOptions, expected: &str) {
    match search_bytes(b"alpha\nbeta\n", options) {
        Err(SearchError::InvalidRequest(msg)) => {
            assert!(msg.contains(expected), "unexpected message: {msg}");
        }
        other => panic!("expected InvalidRequest containing {expected:?}, got {other:?}"),
    }
}

fn base() -> SearchOptions {
    SearchOptions {
        pattern: "alpha".into(),
        ..SearchOptions::default()
    }
}

#[test]
fn rejects_pattern_longer_than_limit() {
    let mut options = base();
    options.pattern = "a".repeat(options.limits.max_pattern_bytes + 1);
    assert_invalid(&options, "pattern byte limit exceeded");
}

#[test]
fn rejects_rust_lines_with_multiline() {
    let mut options = base();
    options.line_rule = LineRule::RustLines;
    options.multiline = true;
    assert_invalid(&options, "multiline");
}

#[test]
fn rejects_context_before_over_limit() {
    let mut options = base();
    options.context_before = options.limits.max_context_lines + 1;
    assert_invalid(&options, "context line limit exceeded");
}

#[test]
fn rejects_context_sum_over_limit_when_each_within_it() {
    let mut options = base();
    let max = options.limits.max_context_lines;
    options.context_before = max;
    options.context_after = 1;
    assert!(options.context_before <= max && options.context_after <= max);
    assert_invalid(&options, "context line limit exceeded");
}

#[test]
fn accepts_context_sum_equal_to_limit() {
    let mut options = base();
    // Count mode: content mode's staged-line cap is a separate check.
    options.output_mode = OutputMode::Count;
    let max = options.limits.max_context_lines;
    options.context_before = max / 2;
    options.context_after = max - max / 2;
    assert_eq!(options.context_before + options.context_after, max);
    let result = search_bytes(b"alpha\nbeta\n", &options).expect("boundary context is valid");
    assert_eq!(
        result.output,
        search_bytes(b"alpha\nbeta\n", &options).unwrap().output
    );
}

#[test]
fn rejects_offset_plus_limit_overflow() {
    let mut options = base();
    options.offset = u64::MAX;
    options.limit = 1;
    assert_invalid(&options, "offset plus limit overflow");
}
