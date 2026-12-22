//! Finalizing streamed tool-call argument text into a JSON value, failing closed.
//!
//! Models (small local ones most often) sometimes stream argument text that is
//! not a valid JSON object. Turning that into `{}` hides the mistake: the tool
//! then runs with no arguments or fails with an unrelated "missing field" error,
//! and the model never learns why.
//!
//! [`finalize_tool_arguments`] instead:
//! 1. parses strictly and accepts only a JSON object;
//! 2. repairs one unambiguous slip — a trailing comma before `}` or `]` outside
//!    a string — and parses again (still object-only);
//! 3. otherwise returns a marker object ([`INVALID_TOOL_ARGUMENTS_KEY`]). The
//!    runtime answers a marked call with an error result before the permission
//!    gate, so the tool never runs.
//!
//! Nothing is guessed: truncated text is never "completed", single quotes are
//! never rewritten, and a JSON string holding an object is never unwrapped.
//! The marker and the error text carry only the error category, line, column
//! and input length — never any of the argument text, which can hold file
//! contents, commands or secrets and is persisted and shown in clients.

use serde_json::{json, Map, Value};

/// Key of the marker object returned for argument text that is not a JSON object.
pub const INVALID_TOOL_ARGUMENTS_KEY: &str = "__ocean_invalid_tool_arguments";

/// Parse a tool call's streamed argument text. Empty text is `{}`.
pub fn finalize_tool_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return Value::Object(Map::new());
    }
    let first_error = match serde_json::from_str::<Value>(raw) {
        Ok(value) => return object_or_marker(value, raw),
        Err(error) => error,
    };
    if let Some(repaired) = strip_trailing_commas(raw) {
        if let Ok(value) = serde_json::from_str::<Value>(&repaired) {
            return object_or_marker(value, raw);
        }
    }
    marker(
        category(&first_error),
        Some((first_error.line(), first_error.column())),
        raw,
    )
}

/// The error text to hand back to the model when `args` is the invalid marker.
/// Bounded, and built only from the marker's non-content fields.
pub fn invalid_tool_arguments_message(args: &Value) -> Option<String> {
    let detail = args.as_object()?.get(INVALID_TOOL_ARGUMENTS_KEY)?;
    let kind = match detail.get("error").and_then(Value::as_str) {
        Some("truncated") => "the JSON ended early (truncated)",
        Some("syntax") => "the JSON has a syntax error",
        Some("not_an_object") => "the arguments are valid JSON but not an object",
        _ => "the arguments could not be read",
    };
    let at = match (
        detail.get("line").and_then(Value::as_u64),
        detail.get("column").and_then(Value::as_u64),
    ) {
        (Some(line), Some(column)) => format!(" at line {line}, column {column}"),
        _ => String::new(),
    };
    let chars = detail
        .get("received_chars")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(format!(
        "tool not run: {kind}{at} ({chars} chars received). \
         Send the call again with the arguments as one complete JSON object."
    ))
}

fn object_or_marker(value: Value, raw: &str) -> Value {
    if value.is_object() {
        value
    } else {
        marker("not_an_object", None, raw)
    }
}

fn marker(kind: &str, position: Option<(usize, usize)>, raw: &str) -> Value {
    let mut detail = json!({ "error": kind, "received_chars": raw.chars().count() });
    if let Some((line, column)) = position {
        detail["line"] = json!(line);
        detail["column"] = json!(column);
    }
    json!({ INVALID_TOOL_ARGUMENTS_KEY: detail })
}

fn category(error: &serde_json::Error) -> &'static str {
    match error.classify() {
        serde_json::error::Category::Eof => "truncated",
        _ => "syntax",
    }
}

/// Drop a comma that follows a value and directly precedes `}` or `]`
/// (ignoring whitespace), outside string literals. A comma right after `{`,
/// `[` or another comma is not a trailing comma and is left for the parser to
/// reject, so `{,}` never becomes `{}`. String contents are copied verbatim.
/// `None` when there is nothing to drop.
fn strip_trailing_commas(raw: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let (mut in_string, mut escaped, mut changed) = (false, false, false);
    // Last non-whitespace character emitted outside a string ('"' after one).
    let mut last = None;
    for (i, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
                last = Some('"');
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|ch| !ch.is_whitespace());
            let follows_value = !matches!(last, None | Some('{') | Some('[') | Some(','));
            if follows_value && matches!(next, Some('}') | Some(']')) {
                changed = true;
                continue;
            }
        }
        if !c.is_whitespace() {
            last = Some(c);
        }
        out.push(c);
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "sk-live-DO-NOT-ECHO";

    fn is_marked(args: &Value) -> bool {
        invalid_tool_arguments_message(args).is_some()
    }

    #[test]
    fn empty_text_is_an_empty_object() {
        assert_eq!(finalize_tool_arguments(""), json!({}));
        assert_eq!(finalize_tool_arguments("  \n"), json!({}));
    }

    #[test]
    fn valid_object_is_unchanged() {
        let args = finalize_tool_arguments(r#"{"q":"a,}"}"#);
        assert_eq!(args, json!({"q": "a,}"}));
        assert!(!is_marked(&args));
    }

    #[test]
    fn trailing_commas_are_repaired() {
        assert_eq!(
            finalize_tool_arguments("{\"a\": [1, 2,], \"b\": 3,\n}"),
            json!({"a": [1, 2], "b": 3})
        );
    }

    #[test]
    fn commas_inside_strings_are_kept() {
        assert_eq!(
            finalize_tool_arguments(r#"{"text": "x,}\",]", }"#),
            json!({"text": "x,}\",]"})
        );
    }

    #[test]
    fn truncated_text_is_marked_never_completed_or_coerced_to_empty() {
        let args = finalize_tool_arguments("{\"path\": \"a.txt\", \"content\": \"hel");
        assert_ne!(args, json!({}));
        assert_eq!(args[INVALID_TOOL_ARGUMENTS_KEY]["error"], "truncated");
        let message = invalid_tool_arguments_message(&args).unwrap();
        assert!(message.starts_with("tool not run: the JSON ended early (truncated) at line 1"));
    }

    #[test]
    fn ambiguous_inputs_are_marked_not_guessed() {
        // Single quotes, a double-encoded object, an array, a bare scalar, and
        // trailing garbage after an object are all refused.
        for raw in [
            "{'q': 'x'}",
            r#""{\"q\": \"x\"}""#,
            "[1, 2]",
            "42",
            r#"{"q": "x"} trailing"#,
            "{\"q\": \"x\",,}",
        ] {
            let args = finalize_tool_arguments(raw);
            assert!(is_marked(&args), "{raw:?} must be refused, got {args}");
        }
    }

    #[test]
    fn marker_and_message_never_contain_argument_text() {
        for raw in [
            format!("{{\"cmd\": \"curl -H 'Authorization: {SECRET}'"),
            format!("{{'token': '{SECRET}'}}"),
            format!("\"{SECRET}\""),
        ] {
            let args = finalize_tool_arguments(&raw);
            let marker_text = args.to_string();
            let message = invalid_tool_arguments_message(&args).unwrap();
            assert!(!marker_text.contains(SECRET), "marker leaks: {marker_text}");
            assert!(!message.contains(SECRET), "message leaks: {message}");
            assert!(!message.contains("curl"), "message leaks: {message}");
        }
    }

    #[test]
    fn message_is_bounded_regardless_of_input_size() {
        let raw = format!("{{\"q\": \"{}", "é".repeat(100_000));
        let message = invalid_tool_arguments_message(&finalize_tool_arguments(&raw)).unwrap();
        assert!(message.contains("(100007 chars received)"), "{message}");
        assert!(message.len() < 256, "bounded: {} bytes", message.len());
    }

    #[test]
    fn repair_keeps_string_contents_verbatim() {
        // Each pair: text with trailing commas outside strings, and the same text
        // with only those commas removed by hand. The repair must equal a strict
        // parse of the hand-cleaned text — so no value inside a string changes.
        let cases = [
            (r#"{"s": ",}", }"#, r#"{"s": ",}" }"#),
            (r#"{"s": ",]", }"#, r#"{"s": ",]" }"#),
            (r#"{"s": ", }  ,  ]", }"#, r#"{"s": ", }  ,  ]" }"#),
            (r#"{"s": "say \",}\" ok", }"#, r#"{"s": "say \",}\" ok" }"#),
            (
                r#"{"s": "ends with backslash \\", }"#,
                r#"{"s": "ends with backslash \\" }"#,
            ),
            (
                r#"{"s": "\\\",]", "t": [1, 2,], }"#,
                r#"{"s": "\\\",]", "t": [1, 2] }"#,
            ),
            (
                r#"{"a": {"b": [{"c": "x,}",},], "d": null,},}"#,
                r#"{"a": {"b": [{"c": "x,}"}], "d": null}}"#,
            ),
            (
                r#"{"cmd": "echo '{a,}' \"[b,]\"",}"#,
                r#"{"cmd": "echo '{a,}' \"[b,]\""}"#,
            ),
            (r#"{"u": "é,}☃",}"#, r#"{"u": "é,}☃"}"#),
        ];
        for (sloppy, clean) in cases {
            let expected: Value = serde_json::from_str(clean).expect(clean);
            assert_eq!(finalize_tool_arguments(sloppy), expected, "{sloppy}");
        }
    }

    #[test]
    fn repair_does_not_touch_already_valid_strings_with_comma_brackets() {
        for raw in [
            r#"{"s": ",}"}"#,
            r#"{"s": "a\",]"}"#,
            r#"{"s": "\\", "t": ", ]"}"#,
        ] {
            let strict: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(finalize_tool_arguments(raw), strict, "{raw}");
        }
    }

    #[test]
    fn truncation_and_ambiguous_syntax_stay_rejected() {
        for raw in [
            "{,}",
            "{ , }",
            "{\"a\": [,]}",
            "{\"a\": [1,,]}",
            "{\"a\": 1,,}",
            "{,\"a\": 1}",
            "{\"a\": 1,",
            "{\"a\": 1, ",
            "{\"a\": [1, 2,",
            "{\"s\": \",}\",",
            "{\"s\": \"open string ,}",
            "{\"s\": \"escaped quote \\\",}",
            "{\"a\": 1,} extra",
            "{\"a\": 1,}{\"b\": 2}",
            "{a: 1,}",
            "{\"a\": 1 \"b\": 2,}",
        ] {
            let args = finalize_tool_arguments(raw);
            assert!(is_marked(&args), "{raw:?} must be refused, got {args}");
            assert_ne!(args, json!({}), "{raw:?} must not become an empty object");
        }
    }

    #[test]
    fn ordinary_objects_are_not_mistaken_for_the_marker() {
        assert!(!is_marked(&json!({"error": "truncated"})));
        assert!(!is_marked(&json!("x")));
    }

    #[test]
    fn strip_trailing_commas_returns_none_when_nothing_changes() {
        for raw in [
            "",
            "{}",
            "[]",
            r#"{"a":1,"b":[1,2]}"#,
            r#"{"s":"a,}"}"#,
            "{,}",
            "[,,]",
        ] {
            assert_eq!(strip_trailing_commas(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn strip_trailing_commas_drops_commas_before_closers() {
        let strip = |raw: &str| strip_trailing_commas(raw);
        assert_eq!(strip(r#"{"a":1,}"#).as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(strip("[1,]").as_deref(), Some("[1]"));
        assert_eq!(strip("[1 , \n\t ]").as_deref(), Some("[1  \n\t ]"));
        assert_eq!(strip(r#"{"a":[1,],}"#).as_deref(), Some(r#"{"a":[1]}"#));
    }

    #[test]
    fn strip_trailing_commas_keeps_commas_inside_strings() {
        assert_eq!(strip_trailing_commas(r#"{"s":"a,}","t":"b,]"}"#), None);
        // Escaped quote does not end the string, so the later `,}` stays text.
        assert_eq!(
            strip_trailing_commas(r#"{"s":"q\",}","a":1,}"#).as_deref(),
            Some(r#"{"s":"q\",}","a":1}"#)
        );
    }

    #[test]
    fn strip_trailing_commas_leaves_leading_and_repeated_commas() {
        assert_eq!(strip_trailing_commas("{,}"), None);
        assert_eq!(strip_trailing_commas("[,,]"), None);
        // A comma after another comma is not a trailing comma either.
        assert_eq!(strip_trailing_commas("[1,,]"), None);
    }

    #[test]
    fn category_separates_truncated_from_syntax() {
        let eof = serde_json::from_str::<Value>(r#"{"a":"#).unwrap_err();
        assert_eq!(category(&eof), "truncated");
        let syntax = serde_json::from_str::<Value>("{a: 1}").unwrap_err();
        assert_eq!(category(&syntax), "syntax");
    }

    #[test]
    fn object_or_marker_passes_objects_and_marks_other_values() {
        let object = json!({"a": 1});
        assert_eq!(object_or_marker(object.clone(), "{\"a\":1}"), object);

        let marked = object_or_marker(json!([1, 2]), "[1, 2]");
        let detail = &marked[INVALID_TOOL_ARGUMENTS_KEY];
        assert_eq!(detail["error"], "not_an_object");
        assert_eq!(detail["received_chars"], 6);
        assert!(detail.get("line").is_none());
    }
}
