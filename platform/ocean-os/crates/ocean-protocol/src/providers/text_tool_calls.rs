//! Tool calls a local model wrote as plain text instead of structured calls.
//!
//! Small models behind a local server often print a call in the markup they were
//! trained on, and the server passes it through as ordinary text. Without this
//! the turn ends with the markup on screen and nothing run. Three forms are read:
//!
//! - `hermes`: `<tool_call>{"name": …, "arguments": …}</tool_call>`
//! - `llama`: `<function=NAME>{…}</function>`
//! - `mistral`: `[TOOL_CALLS][{"name": …, "arguments": …}]`
//!
//! Nothing is guessed. A broken wrapper stays visible text. A good wrapper
//! around broken arguments becomes a call carrying the invalid-arguments marker
//! (see [`crate::tool_args`]), which the runtime refuses and asks to be re-sent.

use serde_json::{Map, Value};

use crate::tool_args::finalize_tool_arguments;

type Calls = Vec<(String, Value)>;

/// Returns the text without the recognized markup, the calls in order, and the
/// name of the form found. `None` leaves the text exactly as the model wrote it.
pub(crate) fn salvage_local_text_tool_calls(text: &str) -> Option<(String, Calls, &'static str)> {
    [
        ("hermes", next_hermes as Next),
        ("llama", next_llama),
        ("mistral", next_mistral),
    ]
    .into_iter()
    .find_map(|(format, next)| {
        let (cleaned, calls) = lift(text, next)?;
        Some((cleaned, calls, format))
    })
}

/// Finds the next opening tag in `text`: its start, the end of the whole block,
/// and the calls inside (`None` when the block is broken, in which case the end
/// is just past the opening tag).
type Next = fn(&str) -> Option<(usize, usize, Option<Calls>)>;

fn lift(text: &str, next: Next) -> Option<(String, Calls)> {
    let mut calls = Calls::new();
    let mut kept = vec![String::new()];
    let mut rest = text;
    while let Some((start, end, found)) = next(rest) {
        match found {
            Some(found) => {
                kept.last_mut()?.push_str(&rest[..start]);
                kept.push(String::new());
                calls.extend(found);
            }
            None => kept.last_mut()?.push_str(&rest[..end]),
        }
        rest = &rest[end..];
    }
    kept.last_mut()?.push_str(rest);
    if calls.is_empty() {
        return None;
    }
    let cleaned = kept
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some((cleaned, calls))
}

/// One `{"name": string, "arguments": object | string}` wrapper object.
fn named_call(value: &Value) -> Option<(String, Value)> {
    let name = value.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let arguments = match value.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::String(raw)) => finalize_tool_arguments(raw),
        Some(object @ Value::Object(_)) => object.clone(),
        // A number, list or boolean: the marker for "not an object".
        Some(other) => finalize_tool_arguments(&other.to_string()),
    };
    Some((name.to_string(), arguments))
}

fn next_hermes(text: &str) -> Option<(usize, usize, Option<Calls>)> {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let start = text.find(OPEN)?;
    let body_start = start + OPEN.len();
    // Read the JSON value first, so a closing tag quoted inside an argument
    // does not cut the call short. A missing closing tag is accepted only when
    // nothing follows the complete object.
    let mut stream = serde_json::Deserializer::from_str(&text[body_start..]).into_iter::<Value>();
    let block = match stream.next() {
        Some(Ok(value)) => {
            let after = body_start + stream.byte_offset();
            let tail = text[after..].trim_start();
            let end = if tail.starts_with(CLOSE) {
                Some(text.len() - tail.len() + CLOSE.len())
            } else {
                tail.is_empty().then_some(text.len())
            };
            named_call(&value).zip(end)
        }
        _ => None,
    };
    Some(match block {
        Some((call, end)) => (start, end, Some(vec![call])),
        None => (start, body_start, None),
    })
}

fn next_llama(text: &str) -> Option<(usize, usize, Option<Calls>)> {
    const OPEN: &str = "<function=";
    const CLOSE: &str = "</function>";
    let start = text.find(OPEN)?;
    let name_start = start + OPEN.len();
    let block = (|| {
        let name_end = name_start + text[name_start..].find('>')?;
        let name = &text[name_start..name_end];
        let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
        if name.is_empty() || !name.chars().all(valid) {
            return None;
        }
        let body_start = name_end + 1;
        // As above: a closing tag inside a complete object is argument text.
        let mut stream =
            serde_json::Deserializer::from_str(&text[body_start..]).into_iter::<Value>();
        let scan_from = match stream.next() {
            Some(Ok(_)) => body_start + stream.byte_offset(),
            _ => body_start,
        };
        let body_end = scan_from + text[scan_from..].find(CLOSE)?;
        let body = text[body_start..body_end].trim();
        // Only JSON bodies are this form; other markup is left as text.
        if !body.is_empty() && !body.starts_with('{') {
            return None;
        }
        let call = (name.to_string(), finalize_tool_arguments(body));
        Some((call, body_end + CLOSE.len()))
    })();
    Some(match block {
        Some((call, end)) => (start, end, Some(vec![call])),
        None => (start, name_start, None),
    })
}

fn next_mistral(text: &str) -> Option<(usize, usize, Option<Calls>)> {
    const OPEN: &str = "[TOOL_CALLS]";
    let start = text.find(OPEN)?;
    let body_start = start + OPEN.len();
    let mut stream = serde_json::Deserializer::from_str(&text[body_start..]).into_iter::<Value>();
    let calls = match stream.next() {
        Some(Ok(Value::Array(items))) => items.iter().map(named_call).collect::<Option<Calls>>(),
        _ => None,
    }
    .filter(|calls| !calls.is_empty());
    Some(match calls {
        Some(calls) => (start, body_start + stream.byte_offset(), Some(calls)),
        None => (start, body_start, None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_args::invalid_tool_arguments_message;
    use serde_json::json;

    fn salvage(text: &str) -> (String, Calls, &'static str) {
        salvage_local_text_tool_calls(text).unwrap_or_else(|| panic!("no call found in {text:?}"))
    }

    fn call(name: &str, arguments: Value) -> (String, Value) {
        (name.to_string(), arguments)
    }

    #[test]
    fn each_form_yields_its_calls_in_order_and_keeps_the_prose() {
        let expected = vec![
            call("read", json!({"path": "a.txt"})),
            call("ls", json!({"path": "."})),
        ];
        for (format, text) in [
            (
                "hermes",
                "First.\n<tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"a.txt\"}}\n</tool_call>\nThen.\n<tool_call>{\"name\":\"ls\",\"arguments\":\"{\\\"path\\\":\\\".\\\"}\"}</tool_call> Done.",
            ),
            (
                "llama",
                "First.\n<function=read>{\"path\": \"a.txt\"}</function>\nThen.\n<function=ls>{\"path\": \".\"}</function>\nDone.",
            ),
        ] {
            let (cleaned, calls, found) = salvage(text);
            assert_eq!(found, format);
            assert_eq!(calls, expected, "{format}");
            assert_eq!(cleaned, "First.\n\nThen.\n\nDone.", "{format}");
        }
        let (cleaned, calls, found) = salvage(
            "First.\n[TOOL_CALLS] [{\"name\":\"read\",\"arguments\":{\"path\":\"a.txt\"}},{\"name\":\"ls\",\"arguments\":{\"path\":\".\"}}]\nDone [1].",
        );
        assert_eq!((found, calls), ("mistral", expected));
        assert_eq!(cleaned, "First.\n\nDone [1].");
    }

    #[test]
    fn a_broken_wrapper_leaves_the_text_alone() {
        for text in [
            "no markup at all",
            "<tool_call>{\"name\": \"read\", \"arguments\": {\"path\": \"a",
            "<tool_call>{\"arguments\": {}}</tool_call>",
            "<tool_call>{\"name\": \"\"}</tool_call>",
            "<tool_call>{\"name\": \"read\"} and more prose",
            "<function=read>{\"path\": \"a.txt\"}",
            "<function=not a name>{}</function>",
            "<function=read><parameter=path>a.txt</parameter></function>",
            "[TOOL_CALLS] not json",
            "[TOOL_CALLS] []",
            "[TOOL_CALLS] [{\"name\":\"read\",\"arguments\":{}},{\"arguments\":{}}]",
        ] {
            assert_eq!(salvage_local_text_tool_calls(text), None, "{text}");
        }
    }

    #[test]
    fn broken_arguments_become_the_refusal_marker() {
        for text in [
            "<tool_call>{\"name\":\"read\",\"arguments\":\"{\\\"path\\\": \\\"a\"}</tool_call>",
            "<tool_call>{\"name\":\"read\",\"arguments\":[1]}</tool_call>",
            "<function=read>{\"path\": \"a</function>",
            "[TOOL_CALLS][{\"name\":\"read\",\"arguments\":\"{\\\"path\\\"\"}]",
        ] {
            let (cleaned, calls, _) = salvage(text);
            assert_eq!(cleaned, "", "{text}");
            assert_eq!(calls.len(), 1, "{text}");
            assert_eq!(calls[0].0, "read");
            assert!(
                invalid_tool_arguments_message(&calls[0].1).is_some(),
                "{text}: {:?}",
                calls[0].1
            );
        }
    }

    #[test]
    fn edge_cases_are_read_exactly() {
        // The last block may miss its closing tag if its object is complete.
        let (_, calls, _) = salvage("<tool_call>{\"name\":\"ls\"}\n");
        assert_eq!(calls, vec![call("ls", json!({}))]);
        // Closing tags quoted inside an argument do not end the call.
        let (_, calls, _) = salvage(
            "<tool_call>{\"name\":\"write\",\"arguments\":{\"content\":\"a</tool_call>b\"}}</tool_call>",
        );
        assert_eq!(
            calls,
            vec![call("write", json!({"content": "a</tool_call>b"}))]
        );
        let (_, calls, _) = salvage("<function=write>{\"content\":\"a</function>b\"}</function>");
        assert_eq!(
            calls,
            vec![call("write", json!({"content": "a</function>b"}))]
        );
        // A broken block before a good one stays visible.
        let (cleaned, calls, _) =
            salvage("<tool_call>oops</tool_call>\n<tool_call>{\"name\":\"ls\"}</tool_call>");
        assert_eq!(cleaned, "<tool_call>oops</tool_call>");
        assert_eq!(calls, vec![call("ls", json!({}))]);
    }

    #[test]
    fn next_hermes_reads_one_block_with_its_offsets() {
        assert_eq!(next_hermes("no tag at all"), None);

        let block = "<tool_call>{\"name\":\"ls\",\"arguments\":{\"path\":\".\"}}</tool_call>";
        let text = format!("Hi. {block} bye");
        assert_eq!(
            next_hermes(&text),
            Some((
                4,
                4 + block.len(),
                Some(vec![call("ls", json!({"path": "."}))])
            ))
        );

        // Broken: the end is just past the opening tag.
        let text = "Hi. <tool_call>{\"name\": \"read\", \"arguments\": {\"path\": \"a";
        assert_eq!(next_hermes(text), Some((4, 4 + "<tool_call>".len(), None)));
    }

    #[test]
    fn next_hermes_takes_quoted_closing_tags_and_a_bare_object() {
        let text =
            "<tool_call>{\"name\":\"write\",\"arguments\":{\"content\":\"a</tool_call>b\"}}</tool_call>";
        assert_eq!(
            next_hermes(text),
            Some((
                0,
                text.len(),
                Some(vec![call("write", json!({"content": "a</tool_call>b"}))])
            ))
        );

        // No closing tag and nothing after the object: the call is accepted.
        let text = "<tool_call>{\"name\":\"ls\"}";
        assert_eq!(
            next_hermes(text),
            Some((0, text.len(), Some(vec![call("ls", json!({}))])))
        );

        // No closing tag and prose after the object: broken.
        let text = "<tool_call>{\"name\":\"ls\"} and more";
        assert_eq!(next_hermes(text), Some((0, "<tool_call>".len(), None)));
    }

    #[test]
    fn next_llama_reads_one_block_with_its_offsets() {
        assert_eq!(next_llama("no tag at all"), None);

        let block = "<function=ls>{\"path\": \".\"}</function>";
        let text = format!("Hi. {block} bye");
        assert_eq!(
            next_llama(&text),
            Some((
                4,
                4 + block.len(),
                Some(vec![call("ls", json!({"path": "."}))])
            ))
        );

        // Broken: no closing tag, so the end is just past "<function=".
        let text = "Hi. <function=read>{\"path\": \"a.txt\"}";
        assert_eq!(next_llama(text), Some((4, 4 + "<function=".len(), None)));
    }

    #[test]
    fn next_mistral_reads_one_block_with_its_offsets() {
        assert_eq!(next_mistral("no tag at all"), None);

        let body = r#"[{"name":"ls","arguments":{"path":"."}}]"#;
        let text = format!("Hi [TOOL_CALLS]{body} bye");
        let start = 3;
        let end = start + "[TOOL_CALLS]".len() + body.len();
        assert_eq!(
            next_mistral(&text),
            Some((start, end, Some(vec![call("ls", json!({"path": "."}))])))
        );

        // Broken: an entry without a name, so the end is just past the tag.
        let text = "Hi [TOOL_CALLS] [{\"arguments\":{}}] bye";
        assert_eq!(
            next_mistral(text),
            Some((3, 3 + "[TOOL_CALLS]".len(), None))
        );
    }

    #[test]
    fn named_call_normalises_the_name_and_arguments() {
        assert_eq!(named_call(&json!({"name": "  ", "arguments": {}})), None);
        assert_eq!(named_call(&json!({"name": ""})), None);
        assert_eq!(named_call(&json!({"arguments": {}})), None);

        assert_eq!(
            named_call(&json!({"name": " ls "})),
            Some(call("ls", json!({})))
        );
        assert_eq!(
            named_call(&json!({"name": "ls", "arguments": null})),
            Some(call("ls", json!({})))
        );

        assert_eq!(
            named_call(&json!({"name": "read", "arguments": "{\"path\": \"a.txt\"}"})),
            Some(call("read", json!({"path": "a.txt"})))
        );

        let object = json!({"path": "a.txt", "lines": 2});
        assert_eq!(
            named_call(&json!({"name": "read", "arguments": object.clone()})),
            Some(call("read", object))
        );
    }
}
