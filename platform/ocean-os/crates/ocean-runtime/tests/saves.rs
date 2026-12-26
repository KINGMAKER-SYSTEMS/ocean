//! A process that is killed while it saves leaves the whole old text or the whole new
//! one.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ocean_runtime::tools::save::{save_all, Found};
use ocean_runtime::ToolProgress;

const FOLDER: &str = "OCEAN_TEST_SAVES_IN";
/// Each round starts a process.
const ROUNDS: u64 = if cfg!(target_os = "linux") { 100 } else { 5 };

/// The text number `n`: long, and with `n` in every line.
fn text(n: usize) -> String {
    format!("{n}\n").repeat(20_000)
}

fn is_whole(text: &str) -> bool {
    let mut lines = text.lines();
    let first = lines.next();
    text.ends_with('\n') && lines.clone().count() == 19_999 && lines.all(|l| Some(l) == first)
}

#[tokio::test]
async fn a_killed_process_leaves_only_whole_files() {
    if let Some(folder) = std::env::var_os(FOLDER) {
        return save_until_killed(Path::new(&folder)).await;
    }
    let folder = tempfile::tempdir().unwrap();
    let names = ["a.txt", "b.txt"];
    let mut killed_while_saving = 0;
    for round in 0..ROUNDS {
        for name in names {
            std::fs::write(folder.path().join(name), text(0)).unwrap();
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_killed_process_leaves_only_whole_files"])
            .env(FOLDER, folder.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let read = |name| std::fs::read_to_string(folder.path().join(name)).unwrap();
        let limit = Instant::now() + Duration::from_secs(60);
        while read("a.txt").starts_with("0\n") {
            assert!(Instant::now() < limit, "the process saves nothing");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_micros(round * 7919 % 20_000));
        child.kill().unwrap();
        child.wait().unwrap();
        for name in names {
            let text = read(name);
            assert!(is_whole(&text), "round {round}: {} bytes", text.len());
        }
        for entry in std::fs::read_dir(folder.path()).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if !names.contains(&name.as_str()) {
                assert!(name.starts_with(".ocean-save-"), "{name}");
                std::fs::remove_file(folder.path().join(name)).unwrap();
                killed_while_saving += 1;
            }
        }
    }
    if ROUNDS > 50 {
        assert!(killed_while_saving > 0, "every kill came between two saves");
    }
}

async fn save_until_killed(folder: &Path) {
    // If nobody kills it, this ends by itself.
    let limit = Instant::now() + Duration::from_secs(60);
    for n in 1.. {
        let mut files = Vec::new();
        for name in ["a.txt", "b.txt"] {
            let found = Found::at(&folder.join(name), name).await.unwrap();
            files.push((found, text(n)));
        }
        save_all(files, &ToolProgress::default()).await.unwrap();
        if Instant::now() > limit {
            return;
        }
    }
}
