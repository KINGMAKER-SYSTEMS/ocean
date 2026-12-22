//! Advisory feedback for tool calls the model got wrong.
//!
//! Nothing here changes what runs. An unknown tool name is never rewritten to
//! a suggestion and never executed; a missing required argument is never filled
//! in. These helpers only build the text the model reads in the error result,
//! so a small model can correct itself on the next round instead of repeating
//! the same mistake.

use serde_json::Value;

/// Most suggestions or missing names listed in one message.
const MAX_LISTED: usize = 3;
const MAX_MISSING_LISTED: usize = 10;
/// Names longer than this are never compared (bounded work per call).
const MAX_NAME_CHARS: usize = 128;

/// Up to three offered tool names close to `name`, closest first.
/// Case-insensitive edit distance within `max(2, len / 4)`, or 1 for names
/// shorter than four characters (short names are otherwise near everything).
pub(crate) fn closest_tool_names<'a>(
    name: &str,
    offered: impl IntoIterator<Item = &'a str>,
) -> Vec<&'a str> {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Vec::new();
    }
    let wanted = name.to_lowercase();
    let length = wanted.chars().count();
    let limit = if length < 4 { 1 } else { (length / 4).max(2) };
    let mut scored: Vec<(usize, &str)> = offered
        .into_iter()
        .filter(|candidate| candidate.chars().count() <= MAX_NAME_CHARS)
        .filter_map(|candidate| {
            let distance = edit_distance(&wanted, &candidate.to_lowercase());
            (distance <= limit).then_some((distance, candidate))
        })
        .collect();
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    scored
        .into_iter()
        .take(MAX_LISTED)
        .map(|(_, n)| n)
        .collect()
}

/// Advisory line appended to the unknown-tool error, or `None` when nothing is
/// close. It never names a tool as having been run.
pub(crate) fn unknown_tool_hint<'a>(
    name: &str,
    offered: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let close = closest_tool_names(name, offered);
    if close.is_empty() {
        return None;
    }
    let list = close
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "Nothing was run. Did you mean {list}? Call again using one exact tool name that was offered."
    ))
}

/// Required top-level properties of `schema` that `args` does not contain.
/// `None` when the schema lists no `required` array or nothing is missing.
/// A non-object `args` is missing every required property.
pub(crate) fn missing_required_arguments(schema: &Value, args: &Value) -> Option<Vec<String>> {
    let required = schema.get("required")?.as_array()?;
    let present = args.as_object();
    let missing: Vec<String> = required
        .iter()
        .filter_map(Value::as_str)
        .filter(|key| present.is_none_or(|object| !object.contains_key(*key)))
        .map(str::to_string)
        .collect();
    (!missing.is_empty()).then_some(missing)
}

/// Error text for a call refused for missing required arguments. Lists only
/// schema property names, never argument values.
pub(crate) fn missing_required_message(name: &str, missing: &[String]) -> String {
    let mut list = missing
        .iter()
        .take(MAX_MISSING_LISTED)
        .map(|key| format!("`{key}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if missing.len() > MAX_MISSING_LISTED {
        list.push_str(&format!(" and {} more", missing.len() - MAX_MISSING_LISTED));
    }
    format!(
        "tool not run: `{name}` is missing required argument(s) {list}. \
         Nothing was filled in; call again with every required argument."
    )
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut current = vec![i + 1; b.len() + 1];
        for (j, &cb) in b.iter().enumerate() {
            let substitute = previous[j] + usize::from(ca != cb);
            current[j + 1] = substitute.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        previous = current;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_distance_empty_and_equal_strings() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(edit_distance("abc", "abc"), 0);
    }

    #[test]
    fn edit_distance_is_symmetric_and_counts_chars_not_bytes() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("sitting", "kitten"), 3);
        assert_eq!(edit_distance("café", "cafe"), 1);
    }

    #[test]
    fn short_names_only_match_one_edit_away() {
        let short = ["ls", "rm", "cd", "cat", "grep"];
        assert_eq!(closest_tool_names("lx", short), vec!["ls"]);
        assert_eq!(closest_tool_names("ct", short), vec!["cat", "cd"]);
        assert!(closest_tool_names("xy", short).is_empty());
    }

    const OFFERED: [&str; 6] = [
        "read",
        "write",
        "edit",
        "bash",
        "browser_click",
        "browser_type",
    ];

    #[test]
    fn close_names_are_suggested_closest_first() {
        assert_eq!(
            closest_tool_names("browser_clik", OFFERED),
            vec!["browser_click"]
        );
        assert_eq!(closest_tool_names("Bash", OFFERED), vec!["bash"]);
        assert_eq!(closest_tool_names("raed", OFFERED), vec!["read"]);
    }

    #[test]
    fn unrelated_or_huge_names_get_no_suggestion() {
        assert!(closest_tool_names("deploy_production", OFFERED).is_empty());
        assert!(closest_tool_names("", OFFERED).is_empty());
        assert!(closest_tool_names(&"a".repeat(10_000), OFFERED).is_empty());
        assert!(unknown_tool_hint("deploy_production", OFFERED).is_none());
        assert!(unknown_tool_hint("bash", std::iter::empty()).is_none());
    }

    #[test]
    fn at_most_three_suggestions() {
        let offered = ["aa", "ab", "ac", "ad", "ae"];
        assert_eq!(closest_tool_names("a", offered).len(), 3);
    }

    #[test]
    fn hint_is_advisory_and_says_nothing_ran() {
        let hint = unknown_tool_hint("browser_clik", OFFERED).unwrap();
        assert_eq!(
            hint,
            "Nothing was run. Did you mean `browser_click`? Call again using one exact tool name that was offered."
        );
    }

    #[test]
    fn missing_required_lists_only_absent_keys() {
        let schema = json!({"type": "object", "required": ["path", "content"], "properties": {}});
        assert_eq!(
            missing_required_arguments(&schema, &json!({"path": "a"})),
            Some(vec!["content".to_string()])
        );
        assert_eq!(
            missing_required_arguments(&schema, &json!({"path": "a", "content": null})),
            None
        );
        assert_eq!(
            missing_required_arguments(&schema, &json!("not an object")),
            Some(vec!["path".to_string(), "content".to_string()])
        );
        assert_eq!(
            missing_required_arguments(&json!({"type": "object"}), &json!({})),
            None
        );
        assert_eq!(
            missing_required_arguments(&json!({"required": "path"}), &json!({})),
            None
        );
    }

    #[test]
    fn missing_message_names_keys_never_values_and_is_bounded() {
        let missing: Vec<String> = (0..50).map(|i| format!("k{i}")).collect();
        let message = missing_required_message("write", &missing);
        assert!(message.starts_with("tool not run: `write` is missing required argument(s) `k0`"));
        assert!(message.contains("and 40 more"));
        assert!(!message.contains("k10`"));
        assert!(message.len() < 300, "{}", message.len());
    }
}
