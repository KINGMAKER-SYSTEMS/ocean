//! What an answer of a provider says about the limits of the login.
//!
//! [`read`] keeps the names and the numbers of the limit headers, and nothing else of
//! them. [`limit_windows`] says what they mean. They are apart so that a header that
//! Ocean does not understand yet is already in `usage.db`.
//!
//! Where the names come from:
//! - <https://platform.claude.com/docs/en/api/rate-limits#response-headers> for an API
//!   key. For a plan, <https://code.claude.com/docs/en/llm-gateway-protocol> names only
//!   the family `anthropic-ratelimit-unified-*`; its members are as they arrive.
//! - <https://developers.openai.com/api/docs/guides/rate-limits> for an API key. For a
//!   ChatGPT plan, `codex-rs/codex-api/src/rate_limits.rs` in `openai/codex`.

use chrono::DateTime;
use ocean_core::usage::LimitReading;
use ocean_core::usage_answers::LimitWindow;
use reqwest::header::HeaderMap;

use crate::now_ms;

const MOST_HEADERS: usize = 64;
const LONGEST_NAME: usize = 100;
/// A login can go a little over a limit. More than this is not a share.
const MOST_PERCENT: f64 = 200.0;
/// A bare number is a Unix time only from here on (2001); a smaller one could be
/// seconds, minutes or anything else.
const FIRST_UNIX_TIME: f64 = 1e9;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// The limit headers of an answer that has just come. `None` when it has none.
pub(crate) fn read(headers: &HeaderMap) -> Option<LimitReading> {
    let at_ms = now_ms();
    let numbers = headers.iter().filter_map(|(name, value)| {
        let name = name.as_str();
        let value = value.to_str().ok()?.trim();
        let kept = is_limit(name).then(|| number(name, value, at_ms))??;
        Some((name.to_owned(), kept))
    });
    let numbers: Vec<_> = numbers.take(MOST_HEADERS).collect();
    (!numbers.is_empty()).then_some(LimitReading { at_ms, numbers })
}

fn is_limit(name: &str) -> bool {
    let family = name.starts_with("anthropic-ratelimit-") || name.starts_with("x-ratelimit-");
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
    (family || plan_window(name).is_some()) && name.len() <= LONGEST_NAME && name.bytes().all(plain)
}

/// The limit, the window and what is said of it, in a header of a ChatGPT plan such as
/// `x-codex-primary-used-percent`.
fn plan_window(name: &str) -> Option<(&str, &str, &str)> {
    let name = name.strip_prefix("x-")?;
    ["primary", "secondary"].into_iter().find_map(|window| {
        let (limit, said) = name.rsplit_once(&format!("-{window}-"))?;
        let known = ["used-percent", "window-minutes", "reset-at"].contains(&said);
        known.then_some((limit, window, said))
    })
}

fn number(name: &str, value: &str, at_ms: i64) -> Option<f64> {
    if name.split('-').any(|part| part == "reset") {
        return unix_time(value, at_ms);
    }
    let number: f64 = value.parse().ok()?;
    (number.is_finite() && number >= 0.0).then_some(number)
}

/// The moment that `value` names: a date, a Unix time, or a time from now on.
fn unix_time(value: &str, at_ms: i64) -> Option<f64> {
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Some(date.timestamp_millis() as f64 / 1_000.0);
    }
    match value.parse::<f64>() {
        Ok(time) => (time.is_finite() && time >= FIRST_UNIX_TIME).then_some(time),
        Err(_) => Some(at_ms as f64 / 1_000.0 + time_span(value)?),
    }
}

/// The seconds of a time such as `6m0s` or `12ms`.
fn time_span(text: &str) -> Option<f64> {
    let mut rest = text;
    let mut seconds = 0.0;
    loop {
        let (count, tail) = rest.split_at(rest.find(|it: char| it.is_ascii_alphabetic())?);
        let end = tail.find(|it: char| !it.is_ascii_alphabetic());
        let (unit, next) = tail.split_at(end.unwrap_or(tail.len()));
        let unit = match unit {
            "ms" => 0.001,
            "s" => 1.0,
            "m" => MINUTE as f64,
            "h" => HOUR as f64,
            "d" => DAY as f64,
            _ => return None,
        };
        seconds += count.parse::<f64>().ok().filter(|count| *count >= 0.0)? * unit;
        if next.is_empty() {
            return Some(seconds);
        }
        rest = next;
    }
}

/// The windows that `reading` describes. One that lacks a number is left out.
pub fn limit_windows(reading: &LimitReading) -> Vec<LimitWindow> {
    let number = |wanted: String| {
        let mut numbers = reading.numbers.iter();
        numbers.find(|(name, _)| *name == wanted).map(|it| it.1)
    };
    let windows = reading.numbers.iter().filter_map(|(name, value)| {
        let window = window(name, *value, number)?;
        (window.used_percent <= MOST_PERCENT).then_some(LimitWindow {
            name: window.name,
            used_percent: window.used_percent,
            resets_at_ms: Some((window.resets_at * 1_000.0) as i64),
            seconds: window.seconds,
            read_at_ms: reading.at_ms,
        })
    });
    windows.collect()
}

struct Window {
    name: String,
    used_percent: f64,
    resets_at: f64,
    seconds: Option<u64>,
}

/// The window whose use the header `name` gives as `value`. `None` for a header that
/// gives something else, or when one that belongs to it is missing.
fn window(name: &str, value: f64, number: impl Fn(String) -> Option<f64>) -> Option<Window> {
    if let Some((limit, slot, "used-percent")) = plan_window(name) {
        let said = |what| number(format!("x-{limit}-{slot}-{what}"));
        let minutes = said("window-minutes").map(|minutes| minutes as u64);
        let seconds = minutes.and_then(|minutes| minutes.checked_mul(MINUTE));
        let seconds = seconds.filter(|seconds| *seconds > 0);
        let length = seconds.map_or_else(|| slot.to_owned(), length_name);
        return Some(Window {
            name: match limit {
                "codex" => length,
                _ => format!("{limit} {length}"),
            },
            used_percent: value,
            resets_at: said("reset-at")?,
            seconds,
        });
    }
    if let Some(what) = name.strip_prefix("x-ratelimit-remaining-") {
        return Some(Window {
            name: what.replace('-', " "),
            used_percent: used(value, number(format!("x-ratelimit-limit-{what}"))?)?,
            resets_at: number(format!("x-ratelimit-reset-{what}"))?,
            seconds: None,
        });
    }
    let name = name.strip_prefix("anthropic-ratelimit-")?;
    let said = |of: &str, what| number(format!("anthropic-ratelimit-{of}-{what}"));
    if let Some(of) = name.strip_suffix("-utilization") {
        let name = of.strip_prefix("unified-")?;
        return Some(Window {
            name: name.to_owned(),
            used_percent: value * 100.0,
            resets_at: said(of, "reset")?,
            seconds: window_seconds(name),
        });
    }
    let of = name.strip_suffix("-remaining")?;
    Some(Window {
        name: of.replace('-', " "),
        used_percent: used(value, said(of, "limit")?)?,
        resets_at: said(of, "reset")?,
        seconds: None,
    })
}

fn used(remaining: f64, limit: f64) -> Option<f64> {
    (limit > 0.0 && remaining <= limit).then(|| (1.0 - remaining / limit) * 100.0)
}

/// The length of a window whose name begins with it, such as `5h` or `7d`.
pub fn window_seconds(name: &str) -> Option<u64> {
    if name == "weekly" {
        return Some(7 * DAY);
    }
    let length = name.split(|it: char| !it.is_ascii_alphanumeric()).next()?;
    let (count, unit) = length.split_at_checked(length.len().checked_sub(1)?)?;
    let unit = match unit {
        "h" => HOUR,
        "d" => DAY,
        _ => return None,
    };
    count.parse::<u64>().ok()?.checked_mul(unit)
}

fn length_name(seconds: u64) -> String {
    match seconds {
        _ if seconds.is_multiple_of(DAY) => format!("{}d", seconds / DAY),
        _ if seconds.is_multiple_of(HOUR) => format!("{}h", seconds / HOUR),
        _ => format!("{}m", seconds / MINUTE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn read_from(headers: &[(&'static str, &str)]) -> Option<LimitReading> {
        let headers = headers.iter().map(|(name, value)| {
            let value = HeaderValue::from_str(value).unwrap();
            (HeaderName::from_static(name), value)
        });
        read(&headers.collect())
    }

    /// Name, share used, reset and length.
    type Window<'a> = (&'a str, f64, i64, Option<u64>);

    fn check(headers: &[(&'static str, &str)], expected: &[Window]) {
        let windows = read_from(headers).map(|it| limit_windows(&it));
        let windows = windows.unwrap_or_default();
        let mut found: Vec<Window> = windows
            .iter()
            .map(|it| {
                // Undoes the rounding of `1.0 - remaining / limit`.
                let percent = (it.used_percent * 1e6).round() / 1e6;
                let reset = it.resets_at_ms.unwrap();
                (it.name.as_str(), percent, reset, it.seconds)
            })
            .collect();
        found.sort_by(|a, b| a.0.cmp(b.0));
        assert_eq!(found, expected, "{headers:?}");
    }

    #[test]
    fn a_claude_plan_says_the_share_of_each_window() {
        check(
            &[
                ("anthropic-ratelimit-unified-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-representative-claim",
                    "five_hour",
                ),
                ("anthropic-ratelimit-unified-fallback-percentage", "0.5"),
                ("anthropic-ratelimit-unified-reset", "1798203600"),
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-reset", "1798203600"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.25"),
                ("anthropic-ratelimit-unified-7d-reset", "1798700400"),
                ("anthropic-ratelimit-unified-7d-utilization", "1.02"),
                ("anthropic-ratelimit-unified-7d_opus-reset", "1798700400"),
                ("anthropic-ratelimit-unified-7d_opus-utilization", "0"),
            ],
            &[
                ("5h", 25.0, 1_798_203_600_000, Some(18_000)),
                ("7d", 102.0, 1_798_700_400_000, Some(604_800)),
                ("7d_opus", 0.0, 1_798_700_400_000, Some(604_800)),
            ],
        );
    }

    #[test]
    fn an_api_key_has_a_limit_and_what_remains_of_it() {
        check(
            &[
                ("anthropic-ratelimit-input-tokens-limit", "2000000"),
                ("anthropic-ratelimit-input-tokens-remaining", "500000"),
                (
                    "anthropic-ratelimit-input-tokens-reset",
                    "2026-12-25T12:00:30Z",
                ),
                ("anthropic-ratelimit-requests-limit", "50"),
                ("anthropic-ratelimit-requests-remaining", "49"),
                (
                    "anthropic-ratelimit-requests-reset",
                    "2026-12-25T12:00:01.5Z",
                ),
            ],
            &[
                ("input tokens", 75.0, 1_798_200_030_000, None),
                ("requests", 2.0, 1_798_200_001_500, None),
            ],
        );
    }

    #[test]
    fn openai_says_how_long_until_the_reset() {
        let before = now_ms();
        let reading = read_from(&[
            ("x-ratelimit-limit-tokens", "150000"),
            ("x-ratelimit-remaining-tokens", "37500"),
            ("x-ratelimit-reset-tokens", "6m0s"),
        ]);
        let windows = limit_windows(&reading.unwrap());
        let [window] = &windows[..] else {
            panic!("{windows:?}");
        };
        assert_eq!(
            (window.name.as_str(), window.used_percent),
            ("tokens", 75.0)
        );
        let six_minutes = 360_000;
        let reset = window.resets_at_ms.unwrap();
        assert!((before + six_minutes..=now_ms() + six_minutes).contains(&reset));

        for (text, seconds) in [
            ("12ms", Some(0.012)),
            ("1h2m3.5s", Some(3_723.5)),
            ("1d", Some(86_400.0)),
            ("", None),
            ("s", None),
            ("-1s", None),
            ("5 parsecs", None),
            ("3s4", None),
        ] {
            assert_eq!(time_span(text), seconds, "{text}");
        }
    }

    #[test]
    fn a_chatgpt_plan_names_its_windows_by_their_length() {
        check(
            &[
                ("x-codex-plan-type", "pro"),
                ("x-codex-credits-balance", "12.5"),
                ("x-codex-primary-used-percent", "12.5"),
                ("x-codex-primary-window-minutes", "300"),
                ("x-codex-primary-reset-at", "1798203600"),
                ("x-codex-secondary-used-percent", "80"),
                ("x-codex-secondary-window-minutes", "10080"),
                ("x-codex-secondary-reset-at", "1798700400"),
                ("x-codex-other-primary-used-percent", "1"),
                ("x-codex-other-primary-reset-at", "1798203600"),
            ],
            &[
                ("5h", 12.5, 1_798_203_600_000, Some(18_000)),
                ("7d", 80.0, 1_798_700_400_000, Some(604_800)),
                ("codex-other primary", 1.0, 1_798_203_600_000, None),
            ],
        );
    }

    #[test]
    fn a_missing_or_odd_header_is_no_reading() {
        for headers in [
            // Without a reset, and with one that names no moment.
            &[("anthropic-ratelimit-unified-5h-utilization", "0.5")][..],
            &[
                ("anthropic-ratelimit-unified-5h-utilization", "0.5"),
                ("anthropic-ratelimit-unified-5h-reset", "soon"),
            ],
            &[
                ("x-ratelimit-limit-requests", "60"),
                ("x-ratelimit-remaining-requests", "59"),
                ("x-ratelimit-reset-requests", "17"),
            ],
            // Not a share.
            &[
                ("anthropic-ratelimit-unified-5h-utilization", "42"),
                ("anthropic-ratelimit-unified-5h-reset", "1798203600"),
            ],
            &[
                ("x-codex-primary-used-percent", "NaN"),
                ("x-codex-primary-reset-at", "1798203600"),
            ],
            &[
                ("x-codex-primary-used-percent", "-1"),
                ("x-codex-primary-reset-at", "1798203600"),
            ],
            // More remains than there is, or there is no limit.
            &[
                ("x-ratelimit-limit-requests", "0"),
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "1s"),
            ],
            &[
                ("x-ratelimit-limit-requests", "1"),
                ("x-ratelimit-remaining-requests", "2"),
                ("x-ratelimit-reset-requests", "1s"),
            ],
        ] {
            check(headers, &[]);
        }
    }

    #[test]
    fn only_numbers_of_limits_are_kept() {
        let reading = read_from(&[
            ("request-id", "17"),
            ("retry-after", "3"),
            ("x-codex-credits-balance", "12.5"),
            ("x-codex-plan-type", "pro"),
            ("anthropic-organization-id", "1234"),
            (
                "anthropic-ratelimit-unified-status",
                "allowed for ana@example.com",
            ),
            ("anthropic-ratelimit-unified-new-thing", "7"),
        ]);
        let new_thing = "anthropic-ratelimit-unified-new-thing".to_owned();
        assert_eq!(reading.unwrap().numbers, [(new_thing, 7.0)]);
        assert_eq!(read_from(&[("request-id", "17")]), None);
    }
}
