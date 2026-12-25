//! What a server changes in a project: imports when a file gets another name, and the
//! changes that it offers. Everything happens or nothing, and only on the text that the
//! server or the model has seen.

use std::path::Path;

use ocean_lsp::{ServerDef, Servers};
use serde_json::{json, Value};

mod common;
use common::{call, project, receipt, server, tool, HOUR, ONE, RECEIPT};

static PLAIN: [ServerDef; 1] = [server("plain", &["plain", RECEIPT], &["one.toml"])];

const FIRST: &str = "use a;\nfn b() {}\n";
const SECOND: &str = "// é\nuse a;\n";

fn write(root: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap()
}

fn rename_file(to: &str, apply: bool) -> Value {
    json!({ "action": "rename_file", "file": "a.rs", "new_file": to, "apply": apply })
}

fn fixes(line: Option<u32>) -> Value {
    json!({ "action": "fixes", "file": "a.rs", "line": line })
}

fn apply(number: u32) -> Value {
    json!({ "action": "apply", "number": number })
}

#[tokio::test]
async fn a_file_moves_together_with_its_imports() {
    let (_folder, root) = project();
    write(&root, &[("b.rs", FIRST), ("c.rs", SECOND)]);
    let servers = Servers::new(&ONE, HOUR);
    let tool = tool(&servers, &root);

    let (asked, preview) = call(&tool, rename_file("z.rs", false)).await;
    assert_eq!(asked.as_deref(), Some("lsp start one"));
    let preview = preview.unwrap();
    assert!(preview.contains("b.rs: 1 edit(s)\n"), "{preview}");
    assert_eq!(read(&root, "b.rs"), FIRST);

    let (asked, answer) = call(&tool, rename_file("z.rs", true)).await;
    assert_eq!(asked.as_deref(), Some("lsp rename_file"));
    let (at, answer) = (root.display(), answer.unwrap());
    let expected = format!(
        "renamed {at}/a.rs → {at}/z.rs\n{at}/z.rs: moved from {at}/a.rs\n\
         {at}/b.rs: 1 edit(s) applied\n{at}/c.rs: 1 edit(s) applied"
    );
    assert_eq!(answer, expected);
    assert!(!root.join("a.rs").exists());
    assert_eq!(read(&root, "z.rs"), "fn foo() {}\n");
    assert_eq!(read(&root, "b.rs"), "use z;\nfn b() {}\n");
    assert_eq!(read(&root, "c.rs"), "// é\nuse z;\n");

    // The server has heard of all of it by its next answer.
    let look = json!({ "action": "hover", "file": "z.rs", "line": 1, "symbol": "foo" });
    call(&tool, look).await.1.unwrap();
    let mut heard = receipt(&root).split_off(1);
    heard.sort_unstable();
    let expected = [
        "didRename /a.rs /z.rs",
        "didSave b.rs",
        "didSave c.rs",
        "didSave z.rs",
    ];
    assert_eq!(heard, expected);
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_does_not_move_when_one_import_cannot_be_changed() {
    use std::os::unix::fs::PermissionsExt;
    let (_folder, root) = project();
    write(&root, &[("b.rs", FIRST), ("c.rs", SECOND)]);
    let read_only = std::fs::Permissions::from_mode(0o444);
    std::fs::set_permissions(root.join("c.rs"), read_only).unwrap();
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let error = call(&tool, rename_file("z.rs", true)).await.1.unwrap_err();
    assert!(
        error.ends_with("c.rs: it is read-only; nothing was written"),
        "{error}"
    );
    assert_eq!(read(&root, "b.rs"), FIRST);
    assert!(root.join("a.rs").exists() && !root.join("z.rs").exists());
}

/// The server has read the file at its start, and nobody told it of the new text.
#[tokio::test]
async fn places_are_counted_in_the_texts_that_are_on_the_disk() {
    let (_folder, root) = project();
    write(&root, &[("b.rs", FIRST)]);
    let servers = Servers::new(&ONE, HOUR);
    let tool = tool(&servers, &root);
    servers.get_or_start(&ONE[0], &root).await.unwrap();
    write(&root, &[("b.rs", "// new line\nuse a;\n")]);
    call(&tool, rename_file("z.rs", true)).await.1.unwrap();
    assert_eq!(read(&root, "b.rs"), "// new line\nuse z;\n");
}

#[tokio::test]
async fn a_move_that_the_server_cannot_help_with_says_so() {
    let (_folder, root) = project();
    write(&root, &[("b.rs", FIRST)]);
    let one = tool(&Servers::new(&ONE, HOUR), &root);
    for (to, why) in [
        ("b.rs", "there is a file with this name"),
        ("a.py", "no language server available for"),
        ("../z.rs", "is outside of the project"),
    ] {
        let error = call(&one, rename_file(to, true)).await.1.unwrap_err();
        assert!(error.contains(why), "{error}");
    }

    let plain = tool(&Servers::new(&PLAIN, HOUR), &root);
    let error = call(&plain, rename_file("z.rs", true)).await.1.unwrap_err();
    assert!(error.contains("nothing was moved: plain cannot"), "{error}");
    let error = call(&plain, fixes(Some(1))).await.1.unwrap_err();
    assert_eq!(error, "plain offers no repairs");
    assert!(root.join("a.rs").exists());

    // No import names it, or the server cannot tell.
    write(&root, &[("b.rs", "")]);
    let answer = call(&one, rename_file("sub/z.rs", true)).await.1.unwrap();
    assert!(answer.contains("one names no import to change"), "{answer}");
    assert_eq!(read(&root, "sub/z.rs"), "fn foo() {}\n");
}

#[tokio::test]
async fn a_repair_is_chosen_by_its_number_and_no_command_is_run() {
    let (_folder, root) = project();
    write(&root, &[("a.rs", "one\nBUG\nthree\n")]);
    let tool = tool(&Servers::new(&ONE, HOUR), &root);

    let (asked, list) = call(&tool, fixes(Some(2))).await;
    assert_eq!(asked.as_deref(), Some("lsp start one"));
    let list = list.unwrap();
    let (_, list) = list.split_once("\n\n").unwrap();
    let diff = |text| format!("--- a.rs\n+++ a.rs\n@@ -1,3 +1,3 @@\n one\n-BUG\n+{text}\n three");
    let expected = format!(
        "1. Replace BUG\n{}\n\n2. Replace BUG\n{}\n\n\
         Not offered here: Run a script (it needs a command of the server)",
        diff("fixed"),
        diff("FIXED")
    );
    assert_eq!(list, expected);
    assert_eq!(read(&root, "a.rs"), "one\nBUG\nthree\n");

    let (asked, answer) = call(&tool, apply(2)).await;
    assert_eq!(asked.as_deref(), Some("lsp apply"));
    let file = root.join("a.rs");
    let expected = format!(
        "applied 2. Replace BUG\n{}: 1 edit(s) applied",
        file.display()
    );
    assert_eq!(answer.unwrap(), expected);
    assert_eq!(read(&root, "a.rs"), "one\nFIXED\nthree\n");

    // The other one was made for the text before that.
    let error = call(&tool, apply(1)).await.1.unwrap_err();
    assert!(error.contains("nothing was written"), "{error}");
    assert_eq!(read(&root, "a.rs"), "one\nFIXED\nthree\n");
    assert!(!receipt(&root).contains(&"executeCommand".into()));
}

#[tokio::test]
async fn a_number_never_means_a_change_of_another_list() {
    let (_folder, root) = project();
    write(&root, &[("a.rs", "BUG\nfine\n")]);
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let error = call(&tool, apply(1)).await.1.unwrap_err();
    assert!(error.starts_with("there is no change 1"), "{error}");

    call(&tool, fixes(Some(1))).await.1.unwrap();
    let mut at_a_symbol = fixes(Some(1));
    at_a_symbol["symbol"] = json!("BUG");
    let list = call(&tool, at_a_symbol).await.1.unwrap();
    assert!(list.contains("\n3. Replace BUG\n"), "{list}");
    let error = call(&tool, apply(1)).await.1.unwrap_err();
    assert!(error.starts_with("there is no change 1"), "{error}");

    // Somebody else changes the file.
    write(&root, &[("a.rs", "BUG\ntheirs\n")]);
    let error = call(&tool, apply(3)).await.1.unwrap_err();
    assert!(error.contains("nothing was written"), "{error}");
    assert_eq!(read(&root, "a.rs"), "BUG\ntheirs\n");

    let nothing = call(&tool, fixes(Some(2))).await.1.unwrap();
    assert!(nothing.contains("pass symbol too"), "{nothing}");
}

#[tokio::test]
async fn a_long_list_is_cut_and_says_so() {
    let (_folder, root) = project();
    write(&root, &[("a.rs", "BUG BUG BUG BUG BUG BUG\n")]);
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let list = call(&tool, fixes(Some(1))).await.1.unwrap();
    assert!(list.contains("\n10. "), "{list}");
    assert!(!list.contains("\n11. "), "{list}");
    assert!(list.contains("\n[+3 more;"), "{list}");
}

#[tokio::test]
async fn a_whole_file_can_be_sorted_or_formatted() {
    let (_folder, root) = project();
    write(&root, &[("a.rs", "b  \na\n")]);
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let list = call(&tool, fixes(None)).await.1.unwrap();
    assert!(list.contains("\n1. Sort the lines\n"), "{list}");
    assert!(list.contains("\n2. Format the file\n"), "{list}");
    assert!(!list.contains("Remove everything"), "{list}");
    call(&tool, apply(2)).await.1.unwrap();
    assert_eq!(read(&root, "a.rs"), "b\na\n");

    call(&tool, fixes(None)).await.1.unwrap();
    call(&tool, apply(3)).await.1.unwrap();
    assert_eq!(read(&root, "a.rs"), "a\nb\n");
    let list = call(&tool, fixes(None)).await.1.unwrap();
    assert_eq!(list, "one offers no change here");
}
