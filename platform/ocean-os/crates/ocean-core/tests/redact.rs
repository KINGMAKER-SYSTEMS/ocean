//! Keys and tokens never survive `redact`.
//!
//! `tests/fixtures/redact_cases.json` holds inputs with the answers Freefall's
//! Python gives: `[text, redact, redact_provider_text]`, the last one only when
//! it differs. Every key in it is made up. A `¦` splits each one, so that no
//! line looks like a real key to a secret scanner; the test takes it out.

use std::time::{Duration, Instant};

use ocean_core::redact::{hide_long_tokens, redact, redact_provider_text, MARK, MAX_SCAN};

#[test]
fn every_recorded_answer_is_the_same() {
    let secrets = ["zz9plural", "zz9plural-synthetic-777", "short"];
    let cases: Vec<Vec<String>> =
        serde_json::from_str(include_str!("fixtures/redact_cases.json")).unwrap();
    assert!(cases.len() > 600, "fixture too small: {}", cases.len());
    let mut wrong = vec![];
    for case in &cases {
        let case: Vec<String> = case.iter().map(|text| text.replace('¦', "")).collect();
        let provider = case.get(2).unwrap_or(&case[1]);
        if redact(&case[0], &secrets) != case[1]
            || redact_provider_text(&case[0], &secrets) != *provider
        {
            wrong.push((case[0].clone(), redact(&case[0], &secrets), case[1].clone()));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ (text, got, want): {wrong:#?}",
        wrong.len()
    );
}

#[test]
fn the_longest_secret_goes_first() {
    let long = format!("secret{}", "1234567890");
    assert_eq!(
        redact(&format!("a {long} b"), &[&long[..9], &long]),
        format!("a {MARK} b")
    );
}

#[test]
fn only_the_first_part_of_a_long_text_is_kept() {
    let out = redact(&format!("{}tail", "é".repeat(MAX_SCAN)), &[]);
    assert_eq!(out.chars().count(), MAX_SCAN);
    assert!(!out.contains("tail"));
}

/// A server can return a huge error body. The bound is loose: it only has to
/// catch time that grows with the square of the length.
#[test]
fn long_text_without_spaces_stays_fast() {
    for unit in [
        "http://a/",
        "://",
        "a@",
        "http://u:p@h/",
        "authorization:",
        "aB3+",
        "trace ",
    ] {
        let text = unit.repeat(200_000 / unit.len());
        let start = Instant::now();
        hide_long_tokens(&redact(&text, &[]));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{unit:?} took {:?}",
            start.elapsed()
        );
    }
}
