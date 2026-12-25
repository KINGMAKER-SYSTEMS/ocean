//! Rules that hold for the output of any program.

use crate::filters::push_line;

/// A line with one of these is never left out.
const TROUBLE: [&str; 4] = ["error", "warn", "fail", "panic"];

/// Fewer lines are not worth a marker.
const MIN_ELIDED: usize = 3;

pub(crate) fn minimize(capture: &str) -> String {
    let text = without_escapes(capture);
    let lines: Vec<&str> = text.lines().map(last_state).collect();
    let mut out = String::with_capacity(text.len());
    for alike in lines.chunk_by(|a, b| are_alike(a, b)) {
        match alike {
            [first, between @ .., last] if between.len() >= MIN_ELIDED => {
                push_line(&mut out, first);
                push_line(
                    &mut out,
                    &format!("[…{} similar lines elided…]", between.len()),
                );
                push_line(&mut out, last);
            }
            _ => alike.iter().for_each(|line| push_line(&mut out, line)),
        }
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    out
}

/// What a terminal shows of a line that a program wrote over, as progress bars do.
fn last_state(line: &str) -> &str {
    let line = line.trim_end_matches('\r');
    line.rsplit('\r').next().unwrap_or(line)
}

/// Whether two lines differ at most in digits and may be left out. Lines without a
/// letter are numbers, and those can be the result.
fn are_alike(a: &str, b: &str) -> bool {
    let rest = |line: &str| -> String { line.chars().filter(|c| !c.is_ascii_digit()).collect() };
    let rest_of_a = rest(a);
    rest_of_a == rest(b) && rest_of_a.contains(char::is_alphabetic) && {
        let lower = rest_of_a.to_lowercase();
        !TROUBLE.iter().any(|word| lower.contains(word))
    }
}

fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut parts = text.split('\x1b');
    out.push_str(parts.next().unwrap_or_default());
    for part in parts {
        out.push_str(after_escape(part));
    }
    out
}

/// What follows the escape sequence at the start of `part`, which begins after the
/// escape character. A sequence that is not complete loses only that character.
fn after_escape(part: &str) -> &str {
    let (parameters, last) = match part.chars().next() {
        // Colours and cursor moves.
        Some('[') => (' '..='?', '@'..='~'),
        // Titles and links end with a bell, or with an escape character of their own.
        Some(']') => {
            let line = part.lines().next().unwrap_or(part);
            return match line.find('\x07') {
                Some(end) => &part[end + 1..],
                None => &part[line.len()..],
            };
        }
        // Character sets, such as `(B`, and single letters.
        _ => (' '..='/', '0'..='~'),
    };
    let body = part.strip_prefix('[').unwrap_or(part);
    let rest = body.trim_start_matches(|c| parameters.contains(&c));
    rest.strip_prefix(|c| last.contains(&c)).unwrap_or(part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{general, Disposition, PassthroughReason, MAX_CAPTURE_BYTES};

    #[test]
    fn terminal_sequences_are_dropped() {
        for (raw, plain) in [
            ("\x1b[1;32mok\x1b[0m done", "ok done"),
            ("\x1b[2K\x1b[1Gok", "ok"),
            ("\x1b[?25lok\x1b[?25h", "ok"),
            ("ok\x1b(B\x1b[m", "ok"),
            ("\x1b]0;title\x07ok", "ok"),
            (
                "\x1b]8;;https://a.test\x1b\\link\x1b]8;;\x1b\\ ok",
                "link ok",
            ),
            ("\x1b]0;title\nok", "\nok"),
            ("\x1b7ok\x1b8", "ok"),
            ("\x1b[31", "[31"),
            ("\x1b[31\nok", "[31\nok"),
            ("\x1b\u{e9}", "\u{e9}"),
            ("ok\x1b", "ok"),
        ] {
            assert_eq!(minimize(raw), plain, "{raw:?}");
        }
    }

    #[test]
    fn only_the_last_state_of_a_line_stays() {
        for (raw, plain) in [
            ("  1%\r 50%\r100%\nok\n", "100%\nok\n"),
            ("  1%\r 50%\r100%\r\nok", "100%\nok"),
            ("  1%\r 50%\r", " 50%"),
            ("a\r\nb\r\n", "a\nb\n"),
            ("\r", ""),
            ("\r\n", "\n"),
        ] {
            assert_eq!(minimize(raw), plain, "{raw:?}");
        }
    }

    #[test]
    fn lines_that_differ_only_in_digits_become_one_marker() {
        let lines = |text: &str, count: usize| -> String {
            (1..=count).map(|n| format!("{text} {n}\n")).collect()
        };
        let steps = lines("step", 12);
        let folded = "step 1\n[…10 similar lines elided…]\nstep 12\n";
        assert_eq!(minimize(&steps), folded);
        assert_eq!(minimize(steps.trim_end()), folded.trim_end());
        assert_eq!(
            minimize(&format!("a\n{steps}b\n")),
            format!("a\n{folded}b\n")
        );
        assert_eq!(minimize(&format!("{steps}{}", lines("job", 4))), {
            format!("{folded}job 1\njob 2\njob 3\njob 4\n")
        });
        for kept in [
            lines("step", 4),
            // Numbers can be the result.
            lines("", 12),
            lines("3,", 12),
            // Something else differs.
            "step 1a\nstep 1b\nstep 1c\nstep 1d\nstep 1e\nstep 1f\n".to_owned(),
            lines("Error: line", 12),
            lines("WARNING:", 12),
            lines("test failed", 12),
            lines("thread panicked at", 12),
        ] {
            assert_eq!(minimize(&kept), kept);
        }
    }

    #[test]
    fn general_accounts_for_what_it_left_out_and_fails_open() {
        let raw: String = (1..=100).map(|n| format!("step {n}\n")).collect();
        let short = general(&raw);
        assert_eq!(short.disposition, Disposition::Minimized);
        assert_eq!(short.accounting.input_lines, 100);
        assert_eq!(short.accounting.output_lines, 3);
        assert_eq!(short.original_text.as_deref(), Some(&*raw));

        let long = "step 1\n".repeat(MAX_CAPTURE_BYTES / 7 + 1);
        for (raw, reason) in [
            ("hello\n", PassthroughReason::NoChange),
            ("", PassthroughReason::NoChange),
            ("a\0b", PassthroughReason::MachineReadableMode),
            (&*long, PassthroughReason::CaptureTooLarge),
        ] {
            let same = general(raw);
            assert_eq!(same.disposition, Disposition::Passthrough(reason));
            assert!(same.text == raw && same.original_text.is_none());
        }
    }
}
