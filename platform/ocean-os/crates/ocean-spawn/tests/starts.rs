//! Every program that Ocean runs should come from [`ocean_spawn::command`] and start
//! with [`ocean_spawn::Group::start`], so that one place can decide what it may do
//! and what ends with it. These files do not do so yet.

use std::collections::BTreeMap;
use std::path::Path;

/// How many programs each file starts by itself. The list may only get shorter.
const BY_ITSELF: &[(&str, usize)] = &[
    ("ocean-agent/src/lib.rs", 1),
    ("ocean-agent/src/session/mod.rs", 1),
    ("ocean-browser/src/launch.rs", 1),
    ("ocean-cli/src/commands/doctor/jobs.rs", 1),
    ("ocean-cli/src/commands/notify.rs", 1),
    ("ocean-context/src/replay.rs", 1),
    ("ocean-context/src/seams.rs", 2),
    ("ocean-context/src/treesitter.rs", 1),
    ("ocean-daemon/src/debug_adapter.rs", 1),
    ("ocean-daemon/src/device_actions/ssh.rs", 1),
    ("ocean-daemon/src/devices/tailnet.rs", 1),
    ("ocean-daemon/src/extension_service.rs", 1),
    ("ocean-daemon/src/github.rs", 1),
    ("ocean-daemon/src/main.rs", 1),
    ("ocean-daemon/src/project_registry.rs", 1),
    ("ocean-daemon/src/room_profile.rs", 1),
    ("ocean-daemon/src/startup.rs", 2),
    ("ocean-daemon/src/voice_realtime_codex.rs", 2),
    ("ocean-daemon/src/watchdog.rs", 2),
    ("ocean-hooks/src/process.rs", 1),
    ("ocean-lsp/src/client.rs", 1),
    ("ocean-mcp/src/transport.rs", 1),
    ("ocean-plugin/src/transport.rs", 1),
    ("ocean-protocol/src/providers/native_cli.rs", 2),
    ("ocean-providers/src/native_claude.rs", 1),
    ("ocean-providers/src/native_cli.rs", 1),
    ("ocean-runtime/src/tools/delete_guard/program.rs", 1),
    ("ocean-runtime/src/tools/offshore/git.rs", 1),
    ("ocean-runtime/src/tools/offshore/mod.rs", 1),
    ("ocean-tui/src/shell/app.rs", 4),
    ("ocean-tui/src/shell/daemon_boot.rs", 6),
    ("ocean-tui/src/shell/git.rs", 1),
    ("ocean-tui/src/shell/herdr.rs", 1),
    ("ocean-tui/src/shell/mod.rs", 1),
];

#[test]
fn no_file_starts_more_programs_by_itself() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = BTreeMap::new();
    for entry in crates.read_dir().unwrap() {
        let folder = entry.unwrap().path();
        // The `Command` of ocean-hands is a line for a screen, not a program.
        let other = folder.ends_with("ocean-spawn") || folder.ends_with("ocean-hands");
        if !other && folder.join("Cargo.toml").exists() {
            count_in(&folder.join("src"), crates, &mut found);
        }
    }
    let listed: BTreeMap<String, usize> = BY_ITSELF
        .iter()
        .map(|(file, count)| (file.to_string(), *count))
        .collect();
    assert_eq!(
        found, listed,
        "Start new programs with ocean_spawn::command and Group::start. When a file \
         starts fewer by itself than before, correct the list."
    );
}

fn count_in(folder: &Path, crates: &Path, found: &mut BTreeMap<String, usize>) {
    for entry in folder.read_dir().unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                count_in(&path, crates, found);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            let count = starts(&std::fs::read_to_string(&path).unwrap());
            if count > 0 {
                let file = path.strip_prefix(crates).unwrap().components();
                let file: Vec<_> = file
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect();
                found.insert(file.join("/"), count);
            }
        }
    }
}

/// How often `source` has `Command::new`, without comments and without what is only
/// there for tests. rustfmt puts the end of an item at the indentation of its start.
fn starts(source: &str) -> usize {
    let mut lines = source.lines();
    let mut count = 0;
    while let Some(line) = lines.next() {
        let code = line.trim_start();
        if code.starts_with("#[cfg(test)]") || code.starts_with("#[cfg(all(test") {
            let indent = &line[..line.len() - code.len()];
            let mut open = false;
            lines.find(|line| {
                let first = line.strip_prefix(indent).unwrap_or(" ");
                open |= line.ends_with(['{', '(']);
                match open {
                    true => first.starts_with(['}', ')']) && line.ends_with(['}', ';', ',']),
                    false => line.ends_with([';', ',']),
                }
            });
        } else if !code.starts_with("//") {
            // `HookCommand::new` is something else.
            let start = |(at, _): &(usize, &str)| !code[..*at].ends_with(char::is_alphanumeric);
            count += code.match_indices("Command::new(").filter(start).count();
        }
    }
    count
}

#[test]
fn tests_and_comments_do_not_count() {
    let source = r#"
// Command::new("comment")
fn start() {
    Command::new("one");
    std::process::Command::new("two");
    HookCommand::new("not a program");
}
#[cfg(test)]
use std::process::Command;
#[cfg(test)]
mod tests {
    fn start() {
        Command::new("test");
let text = "a longer string;
) & done
    }
}
struct Later {
    #[cfg(test)]
    count: usize,
}
fn later() {
    #[cfg(test)]
    let start =
        Command::new("test");
    Command::new("three");
}
"#;
    assert_eq!(starts(source), 3);
}
