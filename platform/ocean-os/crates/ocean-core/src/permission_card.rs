//! The card of a call that waits for a person: what it does in one line, and
//! under that everything it would do. The terminal and the editor bridge show it.

use std::time::Duration;

use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use url::Url;

use crate::permission::{permission_details, visible, PermissionDetail, AGENT_SAYS};

/// After this time a comparison settles for more changed lines than needed.
const LONGEST_DIFF: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionCard {
    /// `None` for a tool that only its fields describe.
    pub title: Option<String>,
    pub lines: Vec<CardLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardLine {
    pub kind: CardLineKind,
    /// A line of a change starts with its sign.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardLineKind {
    Field,
    Kept,
    Removed,
    Added,
}

/// `folder` is where the turn runs, if the screen knows. The lines hold every
/// field of the call, and nothing is cut: the old and the new text of an edit are
/// one diff, and all that `write` writes is added.
pub fn permission_card(tool: &str, args: &Value, folder: Option<&str>) -> PermissionCard {
    let text = |name| args.get(name).and_then(Value::as_str);
    let (compared, change): (&[&str], _) = match tool {
        "edit" => (
            &["old_string", "new_string"],
            text("old_string").zip(text("new_string")),
        ),
        "write" => (&["content"], text("content").map(|content| ("", content))),
        _ => (&[], None),
    };
    let change = change.map(|(old, new)| diff(old, new));

    let mut details = permission_details(args);
    if change.is_some() {
        details.retain(|field| !compared.contains(&field.label.as_str()));
    }
    let reason = details.pop_if(|field| field.label == AGENT_SAYS);
    let field = |field: PermissionDetail| {
        let lines = field.lines().into_iter();
        lines.map(|text| CardLine {
            kind: CardLineKind::Field,
            text,
        })
    };
    let title = title(tool, args, change.as_deref(), folder);
    let lines = details.into_iter().flat_map(field);
    let lines = lines.chain(change.into_iter().flatten());
    let lines = lines.chain(reason.into_iter().flat_map(field)).collect();
    PermissionCard { title, lines }
}

/// What a yes for the rest of the run says. It names the tool, because it covers
/// every later call.
pub fn always_allow(tool: &str) -> String {
    format!("Allow every {} call until this run ends", visible(tool))
}

fn title(
    tool: &str,
    args: &Value,
    change: Option<&[CardLine]>,
    folder: Option<&str>,
) -> Option<String> {
    let text = |name| args.get(name).and_then(Value::as_str);
    let count = |kind| {
        let lines = change.unwrap_or_default().iter();
        lines.filter(|line| line.kind == kind).count()
    };
    let added = count(CardLineKind::Added);
    match tool {
        "bash" => Some(match folder {
            Some(folder) => format!("Run in {}", visible(folder)),
            None => "Run a command".into(),
        }),
        "edit" => {
            change?;
            let everywhere = args.get("replace_all").and_then(Value::as_bool) == Some(true);
            Some(format!(
                "Change {}, +{added} −{}{}",
                visible(text("path")?),
                count(CardLineKind::Removed),
                if everywhere { " at every match" } else { "" },
            ))
        }
        "write" => {
            change?;
            let lines = if added == 1 { "line" } else { "lines" };
            Some(format!("Write {}, {added} {lines}", visible(text("path")?)))
        }
        "hashline_edit" => {
            let files = hashline_files(text("patch")?);
            let first = visible(files.first()?);
            Some(match files.len() - 1 {
                0 => format!("Change {first}"),
                1 => format!("Change {first} and 1 more file"),
                more => format!("Change {first} and {more} more files"),
            })
        }
        "web_fetch" | "web_extract" | "browser_navigate" | "browser_open_tab" => {
            Some(format!("Open {}", host(text("url")?)?))
        }
        "wait_for url" => {
            let host = host(text("target")?)?;
            Some(format!("Ask {host} again and again until it answers"))
        }
        "wait_for checks" => Some(match text("target") {
            Some(commit) => format!(
                "Ask GitHub about the checks of {}, with the login of `gh`",
                visible(commit)
            ),
            None => "Ask GitHub about the checks of this commit, with the login of `gh`".into(),
        }),
        _ => lsp_title(tool.strip_prefix("lsp ")?, args),
    }
}

/// The computer that an address leads to, and its port if it names one.
fn host(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.into(),
    })
}

/// `asked` is what the tool `lsp` needs permission for in this call.
fn lsp_title(asked: &str, args: &Value) -> Option<String> {
    let text = |name| args.get(name).and_then(Value::as_str);
    let change = ["rename", "rename_file", "apply"]
        .into_iter()
        .find_map(|change| Some((asked.strip_suffix(change)?, change)));
    let servers = change.map_or(Some(asked), |(rest, _)| rest.strip_suffix(" and "));
    let start = servers.and_then(|servers| servers.strip_prefix("start "));
    let start = start.map(|servers| {
        let servers = visible(servers);
        format!("Start {servers}, which may run build scripts of the project")
    });
    let change = change.and_then(|(_, change)| match change {
        "rename" => {
            let (old, new) = (visible(text("symbol")?), visible(text("new_name")?));
            Some(format!("Rename {old} to {new} in every file that names it"))
        }
        "rename_file" => {
            let (old, new) = (visible(text("file")?), visible(text("new_file")?));
            Some(format!(
                "Move {old} to {new} and change the imports that name it"
            ))
        }
        _ => {
            let (number, file) = (args.get("number")?.as_u64()?, visible(text("file")?));
            Some(format!(
                "Write change {number} that the language server offered for {file}"
            ))
        }
    });
    match (start, change) {
        (Some(start), Some(change)) => Some(format!("{change}. {start}")),
        (start, change) => start.or(change),
    }
}

fn diff(old: &str, new: &str) -> Vec<CardLine> {
    let diff = TextDiff::configure()
        .timeout(LONGEST_DIFF)
        .diff_lines(old, new);
    let lines = diff.iter_all_changes().map(|change| {
        let (kind, sign) = match change.tag() {
            ChangeTag::Equal => (CardLineKind::Kept, ' '),
            ChangeTag::Delete => (CardLineKind::Removed, '-'),
            ChangeTag::Insert => (CardLineKind::Added, '+'),
        };
        let line = change.value();
        let line = line.strip_suffix('\n').unwrap_or(line);
        CardLine {
            kind,
            text: format!("{sign} {}", visible(line)),
        }
    });
    lines.collect()
}

/// The files that the `[path#HASH]` lines of a patch name.
fn hashline_files(patch: &str) -> Vec<&str> {
    let mut files = Vec::new();
    for line in patch.lines() {
        let section = line.trim_end().strip_prefix('[');
        let section = section.and_then(|section| section.strip_suffix(']'));
        let Some((path, hash)) = section.and_then(|section| section.rsplit_once('#')) else {
            continue;
        };
        let is_hash = hash.len() == 4 && hash.bytes().all(|digit| digit.is_ascii_hexdigit());
        if is_hash && !path.is_empty() && !files.contains(&path) {
            files.push(path);
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn title(tool: &str, args: Value) -> Option<String> {
        permission_card(tool, &args, None).title
    }

    fn lines(tool: &str, args: Value) -> Vec<String> {
        let card = permission_card(tool, &args, None);
        card.lines.into_iter().map(|line| line.text).collect()
    }

    #[test]
    fn a_command_is_shown_whole_with_its_folder() {
        let args = json!({ "command": "make \\\n  all\t# x\u{202e}", "timeout_ms": 5 });
        let card = permission_card("bash", &args, Some("~/dev/a\npp"));
        assert_eq!(card.title.as_deref(), Some(r"Run in ~/dev/a\u{a}pp"));
        assert_eq!(
            lines("bash", args),
            [
                r"command: make \",
                r"    all    # x\u{202e}",
                "timeout_ms: 5"
            ]
        );
        assert_eq!(
            title("bash", json!({})).as_deref(),
            Some("Run a command"),
            "a folder that nobody knows is not made up"
        );
    }

    #[test]
    fn an_edit_is_one_diff_beside_its_other_fields() {
        let args = json!({
            "path": "src/a.rs", "old_string": "one\ntwo\nthree\n",
            "new_string": "one\n2\n2b\nthree\n", "replace_all": true, "content": 1,
            "reason": "tidy\nup",
        });
        let card = permission_card("edit", &args, None);
        assert_eq!(
            card.title.as_deref(),
            Some("Change src/a.rs, +2 −1 at every match")
        );
        let kinds: Vec<_> = card.lines[3..8].iter().map(|line| line.kind).collect();
        use CardLineKind::{Added, Kept, Removed};
        assert_eq!(kinds, [Kept, Removed, Added, Added, Kept]);
        assert_eq!(
            lines("edit", args),
            [
                "content: 1",
                "path: src/a.rs",
                "replace_all: true",
                "  one",
                "- two",
                "+ 2",
                "+ 2b",
                "  three",
                "The agent says: tidy",
                "  up",
            ]
        );
    }

    /// An argument that the tool cannot use is still shown.
    #[test]
    fn a_change_that_cannot_be_read_keeps_its_fields() {
        let args = json!({ "path": "a", "old_string": "x", "new_string": 7 });
        assert_eq!(title("edit", args.clone()), None);
        assert_eq!(
            lines("edit", args),
            ["new_string: 7", "old_string: x", "path: a"]
        );
    }

    #[test]
    fn a_new_file_shows_every_line_that_it_gets() {
        let args = json!({ "path": "b.txt", "content": "a\r\n\n\u{1b}[2J" });
        assert_eq!(
            title("write", args.clone()).as_deref(),
            Some("Write b.txt, 3 lines")
        );
        assert_eq!(
            lines("write", args),
            ["path: b.txt", r"+ a\u{d}", "+ ", r"+ \u{1b}[2J"]
        );
    }

    #[test]
    fn a_patch_names_its_files() {
        let patch = "[src/a.rs#0A1b]\nSWAP 1.=1:\n+[b.rs#0000]\n[c.rs#1234]  \nDEL 4\n[a.rs#1234]";
        assert_eq!(
            title("hashline_edit", json!({ "patch": patch })).as_deref(),
            Some("Change src/a.rs and 2 more files")
        );
        assert_eq!(title("hashline_edit", json!({ "patch": "DEL 4" })), None);
        assert_eq!(lines("hashline_edit", json!({ "patch": patch })).len(), 6);
    }

    #[test]
    fn a_wait_says_whom_it_asks_and_with_whose_login() {
        let url = "http://localhost:3000/health?x=1";
        let args = json!({ "what": "url", "target": url, "pattern": "^v2" });
        let shown = title("wait_for url", args.clone());
        let expected = "Ask localhost:3000 again and again until it answers";
        assert_eq!(shown.as_deref(), Some(expected));
        let lines = lines("wait_for url", args);
        assert!(lines.contains(&format!("target: {url}")), "{lines:?}");

        let args = json!({ "what": "checks", "target": "main\u{202e}" });
        let shown = title("wait_for checks", args);
        let expected = r"Ask GitHub about the checks of main\u{202e}, with the login of `gh`";
        assert_eq!(shown.as_deref(), Some(expected));
        let shown = title("wait_for checks", json!({ "what": "checks" }));
        assert!(shown.unwrap().contains("the checks of this commit"));
    }

    /// The host is the one that is opened, whatever stands around it.
    #[test]
    fn an_address_shows_its_host() {
        for (url, shown) in [
            ("https://example.com/a?b", Some("Open example.com")),
            ("http://localhost:3000", Some("Open localhost:3000")),
            ("https://example.com@evil.test/", Some("Open evil.test")),
            ("https://evil.test\\@example.com/", Some("Open evil.test")),
            ("https://ex\u{430}mple.com", Some("Open xn--exmple-4nf.com")),
            ("example.com", None),
        ] {
            let args = json!({ "url": url });
            assert_eq!(title("web_fetch", args).as_deref(), shown, "{url}");
        }
        assert_eq!(title("land_pr", json!({ "url": "https://a.b" })), None);
    }

    #[test]
    fn a_language_server_says_what_its_start_can_do() {
        let args = json!({
            "symbol": "foo", "new_name": "bar", "file": "a.rs", "new_file": "b.rs", "number": 2
        });
        for (asked, shown) in [
            (
                "lsp start gopls",
                Some("Start gopls, which may run build scripts of the project"),
            ),
            (
                "lsp rename",
                Some("Rename foo to bar in every file that names it"),
            ),
            (
                "lsp start gopls and rename",
                Some(
                    "Rename foo to bar in every file that names it. \
                     Start gopls, which may run build scripts of the project",
                ),
            ),
            (
                "lsp rename_file",
                Some("Move a.rs to b.rs and change the imports that name it"),
            ),
            (
                "lsp start gopls and rust-analyzer and rename_file",
                Some(
                    "Move a.rs to b.rs and change the imports that name it. \
                     Start gopls and rust-analyzer, which may run build scripts of the project",
                ),
            ),
            (
                "lsp apply",
                Some("Write change 2 that the language server offered for a.rs"),
            ),
            ("lsp reload", None),
            ("lsp", None),
        ] {
            assert_eq!(title(asked, args.clone()).as_deref(), shown, "{asked}");
        }
    }

    #[test]
    fn a_yes_for_the_run_names_the_tool() {
        assert_eq!(
            always_allow("bash"),
            "Allow every bash call until this run ends"
        );
    }
}
