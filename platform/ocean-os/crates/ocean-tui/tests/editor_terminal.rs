//! A file that an agent changes while it is open in the editor of the real program,
//! in a terminal.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

mod terminal;
use terminal::Terminal;

struct Daemon;

impl terminal::Daemon for Daemon {
    fn answer(&mut self, route: &str, _body: Value) -> Option<Value> {
        (route == "GET /health")
            .then(|| json!({"ok": true, "service": "ocean", "version": "1", "backend": "native"}))
    }
}

#[test]
fn the_editor_asks_before_it_writes_over_a_change() {
    let daemon = Arc::new(Mutex::new(Daemon));
    let mut file = None;
    let mut terminal = Terminal::open(&daemon, (30, 120), |config| {
        let project = config.join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("notes.txt");
        std::fs::write(&path, "first line\n").unwrap();
        file = Some(path);
        vec!["--project".into(), project.display().to_string()]
    });
    let file = file.unwrap();
    terminal.until("resume session");
    terminal.press("\r");
    terminal.press("/files");
    terminal.press("\r");
    terminal.until("open/toggle");
    terminal.press("\r");
    terminal.until("edit  esc close");
    // Nothing was typed yet, so a change is simply shown.
    std::fs::write(&file, "line of an agent\n").unwrap();
    terminal.until("line of an agent");
    terminal.press("\rmy ");
    terminal.until("my line of an agent");

    std::fs::write(&file, "another line of an agent\n").unwrap();
    terminal.send("\x13");
    let screen = terminal.until("(k) keep mine");
    assert!(screen.contains("changed this file"), "{screen}");
    let on_disk = || std::fs::read_to_string(&file).unwrap();
    assert_eq!(on_disk(), "another line of an agent\n");
    terminal.press("d");
    let screen = terminal.until("on the disk  + yours");
    assert!(screen.contains("- another line of an agent"), "{screen}");
    terminal.press("k");
    terminal.until("1:4 · wrap");
    assert_eq!(on_disk(), "my line of an agent\n");
}
