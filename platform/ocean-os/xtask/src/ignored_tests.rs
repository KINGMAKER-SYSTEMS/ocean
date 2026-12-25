//! `docs/ignored-tests.txt` names every test that `cargo test` skips, and why.

use std::collections::BTreeSet;

use crate::docs_check::compare_sets;

pub const LIST: &str = "docs/ignored-tests.txt";

/// How many broken tests may wait for their repair at the same time.
const MAX_BROKEN: usize = 10;

/// The tests in `source` that carry an `ignore` attribute, also one that only
/// counts in some builds (`#[cfg_attr(debug_assertions, ignore)]`).
pub fn ignored_in(source: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut attribute = String::new();
    let mut ignored = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with("//") {
            continue;
        }
        if attribute.is_empty() && !line.starts_with("#[") {
            if let Some((_, function)) = line.split_once("fn ") {
                if std::mem::take(&mut ignored) {
                    names.extend(function.split(['(', '<']).next());
                }
            }
            continue;
        }
        attribute.push_str(line);
        // A reason between quotes may hold brackets and the word itself.
        let code: String = attribute.split('"').step_by(2).collect();
        let closed = attribute.matches('"').count().is_multiple_of(2)
            && code.matches('[').count() == code.matches(']').count();
        if closed {
            ignored |= code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == "ignore");
            attribute.clear();
        }
    }
    names
}

/// Compare the text of [`LIST`] with `ignored`, the `file::test` names found in
/// the code.
pub fn check(list: &str, ignored: &BTreeSet<String>, errors: &mut Vec<String>) {
    let mut listed = BTreeSet::new();
    let mut broken = 0;
    for line in list.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (test, reason) = line.split_once(' ').unwrap_or((line, ""));
        if reason.is_empty() {
            errors.push(format!("{LIST} gives no reason for {test}"));
        }
        broken += usize::from(reason.trim_start().starts_with('#'));
        listed.insert(test.to_string());
    }
    if broken > MAX_BROKEN {
        errors.push(format!(
            "{LIST} has {broken} broken tests; repair some, {MAX_BROKEN} at most may wait"
        ));
    }
    compare_sets(LIST, ignored, &listed, errors);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each source is one literal: docs-check reads this file too, and must not
    // take a line in here for an attribute.
    #[test]
    fn finds_every_shape_of_an_ignored_test() {
        let cases: [(&str, &[&str]); 7] = [
            ("/// Not `#[ignore]`d.\n#[test]\nfn runs() {}", &[]),
            ("#[test]\n#[ignore]\nfn bare() {}", &["bare"]),
            (
                "#[ignore = \"needs [one] \\\n thing\"]\n// Why.\npub(crate) async fn split() {}",
                &["split"],
            ),
            (
                "#[ignore] // slow\n#[test]\nfn first() {}\n#[test]\nfn next() {}",
                &["first"],
            ),
            (
                "#[cfg_attr(feature = \"tap\", ignore)]\nfn one_line() {}",
                &["one_line"],
            ),
            (
                "#[cfg_attr(\n    windows,\n    ignore = \"slow\"\n)]\nfn many_lines() {}",
                &["many_lines"],
            ),
            (
                "#[should_panic(expected = \"ignore\")]\nfn a_word_in_a_reason() {}",
                &[],
            ),
        ];
        for (source, names) in cases {
            assert_eq!(ignored_in(source), names, "{source}");
        }
    }

    fn errors(list: &str, ignored: &[&str]) -> Vec<String> {
        let mut errors = Vec::new();
        let ignored = ignored.iter().map(ToString::to_string).collect();
        check(list, &ignored, &mut errors);
        errors
    }

    #[test]
    fn the_list_and_the_code_must_agree() {
        let list = "# A comment.\n\na.rs::one Needs a screen.\n";
        assert!(errors(list, &["a.rs::one"]).is_empty());
        assert_eq!(
            errors(list, &["a.rs::one", "b.rs::two"]),
            [format!("{LIST} missing: b.rs::two")]
        );
        assert_eq!(
            errors(list, &[]),
            [format!("{LIST} has unknown entries: a.rs::one")]
        );
        assert_eq!(
            errors("a.rs::one\n", &["a.rs::one"]),
            [format!("{LIST} gives no reason for a.rs::one")]
        );
    }

    #[test]
    fn only_a_few_broken_tests_may_wait() {
        let names: Vec<String> = (0..=MAX_BROKEN).map(|n| format!("a.rs::t{n}")).collect();
        let list = |broken: usize| -> String {
            (names.iter().enumerate())
                .map(|(n, name)| match n < broken {
                    true => format!("{name} #{n}\n"),
                    false => format!("{name} Needs a screen.\n"),
                })
                .collect()
        };
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        assert!(errors(&list(MAX_BROKEN), &names).is_empty());
        assert!(errors(&list(MAX_BROKEN + 1), &names)[0].contains("11 broken tests"));
    }
}
