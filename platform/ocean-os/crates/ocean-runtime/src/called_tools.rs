//! Tool search on a tool list that never changes.
//!
//! A search result holds the definitions of the tools it found, and `call_tool`
//! runs them. Nothing is remembered beside the conversation: a tool can be called
//! for as long as its current definition stands in what the model is sent, in
//! this turn or a later one.

use std::collections::{HashMap, HashSet};

use ocean_protocol::{call_tool, Content, Message, Tool};
use serde_json::{json, Value};

use crate::agent_loop::{
    search_tool_def, FoundTools, DYNAMIC_SEARCH_TOOL, MAX_DYNAMIC_TOOL_SCHEMA_BYTES,
};

/// The definitions in one search result, so that it stays under 24 KiB with its
/// other fields. The best match alone may be longer: no other search would find
/// room for it.
const MAX_DEFINITION_BYTES: usize = 20 * 1024;

/// Added to the system prompt.
pub(crate) const HINT: &str = "[Ocean runtime: there are more tools than this request lists. Call \
     search_tools with a capability or domain keyword to get the definitions of matching tools, \
     then run one with call_tool, starting in the next round. A definition that is already in \
     this conversation needs no new search.]";

/// The two tools that stand for all those that are not listed.
pub(crate) fn listed(arguments_as_text: bool) -> [Tool; 2] {
    let search = Tool {
        description: "Search available Ocean tools by keyword. Each match marked loaded comes \
                      with its definition; run it with call_tool in the next round."
            .into(),
        ..search_tool_def()
    };
    [search, call_tool::definition(arguments_as_text)]
}

/// The names in `tools` whose definition, as it is now, a search result in
/// `messages` gives.
pub(crate) fn visible(messages: &[Message], tools: &HashMap<&str, &Tool>) -> HashSet<String> {
    let mut visible = HashSet::new();
    for message in messages {
        let Message::ToolResult(result) = message else {
            continue;
        };
        if result.tool_name != DYNAMIC_SEARCH_TOOL || result.is_error {
            continue;
        }
        let text: String = result.content.iter().filter_map(Content::as_text).collect();
        let result: Value = serde_json::from_str(&text).unwrap_or_default();
        for found in result["matches"].as_array().into_iter().flatten() {
            let (Some(name), Some(parameters)) = (found["name"].as_str(), found.get("parameters"))
            else {
                continue;
            };
            let current = tools.get(name).is_some_and(|tool| {
                found["description"] == tool.description.as_str()
                    && *parameters == as_read(&tool.parameters)
            });
            if current {
                visible.insert(name.to_owned());
            } else {
                visible.remove(name);
            }
        }
    }
    visible
}

/// `parameters` as a search result gives them back: a number can change in its last
/// digit when it is written as text and read again.
fn as_read(parameters: &Value) -> Value {
    serde_json::from_str(&parameters.to_string()).unwrap_or_default()
}

/// The result of a search. `visible` names the tools whose definition the model
/// has, which is not repeated, and gets the names of those that this result adds.
pub(crate) fn search_result(found: &FoundTools<'_>, visible: &mut HashSet<String>) -> String {
    let mut room = MAX_DEFINITION_BYTES;
    let mut matches = Vec::with_capacity(found.ranked.len());
    let mut excluded = Vec::new();
    for (place, (_, tool)) in found.ranked.iter().enumerate() {
        if visible.contains(&tool.name) {
            matches.push(json!({"name": tool.name, "loaded": true, "already_loaded": true}));
            continue;
        }
        let whole = json!({
            "name": tool.name,
            "loaded": true,
            "already_loaded": false,
            "description": tool.description,
            "parameters": tool.parameters,
        });
        let bytes = whole.to_string().len();
        let reason = if bytes > MAX_DYNAMIC_TOOL_SCHEMA_BYTES {
            "schema_too_large"
        } else if bytes > room && place > 0 {
            "result_budget"
        } else {
            room = room.saturating_sub(bytes);
            visible.insert(tool.name.clone());
            matches.push(whole);
            continue;
        };
        excluded.push(reason);
        matches.push(json!({"name": tool.name, "loaded": false, "excluded_reason": reason}));
    }
    let mut notes = Vec::new();
    if found.query.is_empty() {
        notes.push("`query` was missing, so the user's latest message was searched.");
    }
    if excluded.contains(&"result_budget") {
        notes.push("A match with `result_budget` did not fit; search for its exact name.");
    }
    let mut result = json!({
        "query": found.query,
        "matches": matches,
        "excluded_count": excluded.len(),
    });
    if !notes.is_empty() {
        result["note"] = notes.join(" ").into();
    }
    result.to_string()
}

/// The answer to `call_tool` on a route without it. A chat that comes from another
/// model is full of such calls.
pub(crate) const NO_CALL_TOOL: &str = "tool not run: there is no `call_tool` for you. Call the \
     tool that you want directly, by its own name. If it is not among your tools, find it with \
     search_tools first and call it in the next round.";

/// The answer to a call for a tool that is neither listed nor [`visible`].
pub(crate) fn not_visible(name: &str) -> String {
    format!(
        "tool `{name}` not run: its definition changed or is not visible in this conversation; \
         call search_tools again and use a match in the next round"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::ToolResultMessage;

    fn tool(name: &str, description_bytes: usize) -> Tool {
        Tool {
            name: name.into(),
            description: "d".repeat(description_bytes),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }
    }

    fn found<'a>(query: &str, tools: &'a [Tool]) -> FoundTools<'a> {
        FoundTools {
            query: query.into(),
            ranked: tools.iter().map(|tool| ((false, 1), tool)).collect(),
        }
    }

    fn row(text: String) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "id".into(),
            tool_name: DYNAMIC_SEARCH_TOOL.into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    fn names(visible: HashSet<String>) -> Vec<String> {
        let mut names = Vec::from_iter(visible);
        names.sort();
        names
    }

    #[test]
    fn a_result_stays_under_its_limit_and_says_what_did_not_fit() {
        let tools: Vec<Tool> = (0..8).map(|i| tool(&format!("tool_{i}"), 6_000)).collect();
        let mut visible = HashSet::new();
        // A query that JSON makes six times as long.
        let text = search_result(&found(&"\u{1}".repeat(256), &tools), &mut visible);
        assert!(text.len() < 24 * 1024, "{}", text.len());
        let result: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["excluded_count"], 5);
        for (index, entry) in result["matches"].as_array().unwrap().iter().enumerate() {
            if index < 3 {
                assert_eq!(entry["loaded"], true);
                assert_eq!(entry["parameters"], tools[index].parameters);
            } else {
                assert_eq!(entry["loaded"], false);
                assert_eq!(entry["excluded_reason"], "result_budget");
                assert!(entry.get("parameters").is_none());
            }
        }
        assert!(result["note"].as_str().unwrap().contains("exact name"));
        assert_eq!(names(visible), ["tool_0", "tool_1", "tool_2"]);
    }

    #[test]
    fn a_tool_over_the_limit_comes_whole_as_the_best_match() {
        let tools = [tool("small", 10), tool("large", 40_000)];
        let mut visible = HashSet::new();
        search_result(&found("both", &tools), &mut visible);
        assert_eq!(names(visible.clone()), ["small"]);
        let text = search_result(&found("large", &tools[1..]), &mut visible);
        assert_eq!(names(visible), ["large", "small"]);
        let defined = HashMap::from([("large", &tools[1])]);
        assert_eq!(names(super::visible(&[row(text)], &defined)), ["large"]);

        let endless = [tool("endless", MAX_DYNAMIC_TOOL_SCHEMA_BYTES)];
        let mut visible = HashSet::new();
        let text = search_result(&found("endless", &endless), &mut visible);
        assert!(text.contains("schema_too_large") && visible.is_empty());
    }

    #[test]
    fn a_definition_counts_while_it_is_the_current_one() {
        let old = tool("lsp", 10);
        let new = tool("lsp", 11);
        let result = |tool: &Tool| {
            let tools = std::slice::from_ref(tool);
            row(search_result(&found("lsp", tools), &mut HashSet::new()))
        };
        let visible = |rows: &[Message], tool| visible(rows, &HashMap::from([("lsp", tool)]));
        assert_eq!(names(visible(&[result(&old)], &old)), ["lsp"]);
        assert!(visible(&[result(&old)], &new).is_empty());
        assert_eq!(names(visible(&[result(&old), result(&new)], &new)), ["lsp"]);
        // The model last read another definition.
        assert!(visible(&[result(&old), result(&new)], &old).is_empty());

        // The largest f32, as a tool server writes it, is another f64 after it was
        // written as text and read again.
        let mut large = old.clone();
        large.parameters["properties"]["max"] =
            serde_json::from_str(r#"{"maximum": 3.4028234663852886e+38}"#).unwrap();
        assert_eq!(names(visible(&[result(&large)], &large)), ["lsp"]);

        // Neither a name alone, as other routes keep it, nor a cut text counts.
        let named = json!({"matches": [{"name": "lsp", "loaded": true}]}).to_string();
        let whole = search_result(
            &found("lsp", std::slice::from_ref(&old)),
            &mut HashSet::new(),
        );
        let cut = whole[..whole.len() - 1].to_owned();
        assert!(visible(&[row(named), row(cut)], &old).is_empty());
    }
}
