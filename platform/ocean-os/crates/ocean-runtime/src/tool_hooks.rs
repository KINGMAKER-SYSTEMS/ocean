//! What a run tells whoever wants to know about its tool calls, and how a call
//! reads in the words of Claude Code.

use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

use async_trait::async_trait;
use ocean_hashline::Patch;
use ocean_protocol::Content;
use serde_json::{json, Value};

use crate::{
    jobs::{Wait, What},
    tools::{
        path::resolve_against_cwd,
        resource_uri::{classify, Reference},
    },
};

/// The tools that Claude Code has too, by Ocean's name.
const CLAUDE_CODE: [(&str, &str); 10] = [
    ("bash", "Bash"),
    ("read", "Read"),
    ("write", "Write"),
    ("edit", "Edit"),
    ("hashline_edit", "Edit"),
    ("ast_edit_apply", "Edit"),
    ("glob", "Glob"),
    ("grep", "Grep"),
    ("web_fetch", "WebFetch"),
    ("web_search", "WebSearch"),
];

/// A call of a tool that exists and whose arguments are complete.
#[derive(Debug, Clone, Copy)]
pub struct HookedCall<'a> {
    pub id: &'a str,
    /// Ocean's name for the tool that runs, also when the model reached it through
    /// `call_tool`.
    pub name: &'a str,
    /// The arguments. For a tool that shows a person exactly what it will do, that
    /// as well.
    pub args: &'a Value,
}

/// What a finished tool gave back.
#[derive(Debug, Clone, Copy)]
pub struct HookedResult<'a> {
    pub content: &'a [Content],
    pub is_error: bool,
    pub took: Duration,
}

/// What the hooks say about a call before it runs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BeforeTool {
    /// Why it may not run.
    pub refusal: Option<String>,
    /// Why a person has to decide, whatever else would allow it.
    pub ask: Option<String>,
    /// A text for the model, beside the result.
    pub context: Option<String>,
}

/// Hears of every tool call of a run, once before it and once after it. Both have to
/// come back at once when the run is cancelled.
#[async_trait]
pub trait ToolHooks: Send + Sync {
    async fn before(&self, call: HookedCall<'_>) -> BeforeTool;

    /// The answer is a text for the model, beside the result.
    async fn after(&self, call: HookedCall<'_>, result: HookedResult<'_>) -> Option<String>;
}

/// What a call of `wait_for` waits for. It reads a file or an address again and again, so
/// the hooks hear of it as of a call that reads that once. What refuses one refuses both.
fn waited_for(name: &str, args: &Value, cwd: &Path) -> Option<Wait> {
    let is_wait = name == "wait_for";
    is_wait.then(|| Wait::parse(args, cwd).ok()).flatten()
}

/// Claude Code's name for a tool that is called with `args`, or the tool's own.
pub fn claude_code_name<'a>(name: &'a str, args: &Value) -> &'a str {
    let wait = waited_for(name, args, Path::new("/"));
    let name = match wait.as_ref().map(|wait| (wait.what, wait.path())) {
        Some((What::Line, Some(_))) => "read",
        Some((What::Url, _)) => "web_fetch",
        _ => name,
    };
    let mut names = CLAUDE_CODE.into_iter();
    names
        .find(|(own, _)| *own == name)
        .map_or(name, |(_, theirs)| theirs)
}

/// The arguments of a call with the fields that Claude Code has for them: a shell
/// command as `command`, and the file as an absolute `file_path`. An edit of several
/// files gives one for each, because Claude Code edits one file in a call.
pub fn claude_code_inputs(name: &str, args: &Value, cwd: &Path) -> Vec<Value> {
    let with = |field: &str, value: Value| {
        let mut input = args.clone();
        if let Some(fields) = input.as_object_mut() {
            fields.insert(field.to_owned(), value);
        }
        input
    };
    let files = match name {
        "bash" => {
            let given = args.get("command").and_then(Value::as_str);
            let words = args.get("argv").and_then(Value::as_array);
            return match (given.filter(|text| !text.trim().is_empty()), words) {
                (None, Some(words)) => {
                    let words = words.iter().filter_map(Value::as_str);
                    vec![with("command", json!(shell_words::join(words)))]
                }
                _ => vec![args.clone()],
            };
        }
        "read" | "write" | "edit" | "ast_edit_apply" => {
            let path = args.get("path").and_then(Value::as_str);
            path.map(str::to_owned).into_iter().collect()
        }
        "hashline_edit" => {
            let patch = args.get("patch").and_then(Value::as_str);
            let patch = patch.and_then(|patch| Patch::parse(patch).ok());
            let sections = patch.map(|patch| patch.sections).unwrap_or_default();
            let mut files: Vec<_> = sections.into_iter().map(|section| section.path).collect();
            files.sort();
            files.dedup();
            files
        }
        "wait_for" => match waited_for(name, args, cwd) {
            Some(wait) if wait.what == What::Line => {
                let path = wait.path().map(|path| path.to_string_lossy().into_owned());
                path.into_iter().collect()
            }
            Some(Wait {
                what: What::Url,
                target: Some(url),
                ..
            }) => return vec![with("url", json!(url))],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let inputs: Vec<_> = files
        .iter()
        // These three take `skill://x` for a name that is no file.
        .filter(|path| {
            !["read", "write", "edit"].contains(&name) || classify(path) == Reference::Path
        })
        .map(|path| {
            with(
                "file_path",
                json!(plain(resolve_against_cwd(Some(cwd), path))),
            )
        })
        .collect();
    if inputs.is_empty() {
        return vec![args.clone()];
    }
    inputs
}

/// `path` without `.` and `..`, so that one file has one spelling.
fn plain(path: PathBuf) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
    }
    plain
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn inputs(name: &str, args: Value) -> Vec<Value> {
        claude_code_inputs(name, &args, Path::new("/work/app"))
    }

    #[test]
    fn a_program_with_arguments_reads_as_a_command() {
        let list = json!({"command": "", "argv": ["rm", "-rf", "my files"]});
        assert_eq!(inputs("bash", list)[0]["command"], "rm -rf 'my files'");
        let shell = json!({"command": "rm -rf x", "argv": []});
        assert_eq!(inputs("bash", shell.clone()), [shell]);
        assert_eq!(claude_code_name("bash", &json!({})), "Bash");
        assert_eq!(
            claude_code_name("mcp__a__write", &json!({})),
            "mcp__a__write"
        );
    }

    /// Or an agent could wait for what a hook does not let it read.
    #[test]
    fn a_wait_reads_as_the_call_that_would_read_it_once() {
        for (args, name, field, value) in [
            (
                json!({"what": "line", "target": "../app/.env", "pattern": "x"}),
                "Read",
                "file_path",
                "/work/app/.env",
            ),
            (
                json!({"what": "url", "target": "https://a.test/x"}),
                "WebFetch",
                "url",
                "https://a.test/x",
            ),
            // Its own job, and what says nothing about what is in a file.
            (
                json!({"what": "line", "target": 12, "pattern": "x"}),
                "wait_for",
                "target",
                "12",
            ),
            (
                json!({"what": "file", "target": "/a"}),
                "wait_for",
                "target",
                "/a",
            ),
        ] {
            assert_eq!(claude_code_name("wait_for", &args), name, "{args}");
            let [input] = &inputs("wait_for", args)[..] else {
                panic!("one call");
            };
            let input = input[field].to_string();
            assert_eq!(input.trim_matches('"'), value);
        }
    }

    #[test]
    fn a_file_has_one_spelling() {
        for path in [
            "src/a.rs",
            "./src/a.rs",
            "../app/src/../src/a.rs",
            "/work/app/src/a.rs",
        ] {
            for name in ["read", "write", "edit", "ast_edit_apply"] {
                let [input] = &inputs(name, json!({"path": path}))[..] else {
                    panic!("one file");
                };
                assert_eq!(input["file_path"], "/work/app/src/a.rs");
                assert_eq!(input["path"], path);
            }
        }
        // The tools do not expand it either.
        let home = inputs("read", json!({"path": "~/a"}));
        assert_eq!(home[0]["file_path"], "/work/app/~/a");
        let stored = json!({"path": "artifact://a1-1"});
        assert_eq!(inputs("read", stored.clone()), [stored]);
        let other = json!({"path": "src"});
        assert_eq!(inputs("ls", other.clone()), [other]);
    }

    #[test]
    fn an_edit_of_several_files_gives_each_of_them() {
        let patch = "[src/a.rs#1A2B]\nDEL 1\n[.env#1A2B]\nDEL 1\n[src/a.rs#1A2B]\nDEL 2\n";
        let inputs = inputs("hashline_edit", json!({"patch": patch}));
        let files: Vec<_> = inputs.iter().map(|input| &input["file_path"]).collect();
        assert_eq!(files, ["/work/app/.env", "/work/app/src/a.rs"]);
        assert!(inputs.iter().all(|input| input["patch"] == patch));

        // This tool opens whatever the path leads to.
        let patch = json!({"patch": "[x://../.env#1A2B]\nDEL 1\n"});
        let input = &claude_code_inputs("hashline_edit", &patch, Path::new("/work"))[0];
        assert_eq!(input["file_path"], "/work/.env");
    }
}
