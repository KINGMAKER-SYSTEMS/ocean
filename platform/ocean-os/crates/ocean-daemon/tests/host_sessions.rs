//! The real daemon lists another program's session, and its title reaches the
//! answer, but not a caller behind a front, the daemon's log or its stores.
#![cfg(unix)]

use std::{
    fs::{self, File},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use serde_json::{json, Value};

const TITLE: &str = "Paint the lighthouse stripes";
const PRIVATE_WORD: &str = "lighthouse";

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Files under `folder` that contain [`PRIVATE_WORD`].
fn files_with_the_title(folder: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_with_the_title(&path, found);
        } else if path.is_file()
            && String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(PRIVATE_WORD)
        {
            found.push(path.display().to_string());
        }
    }
}

#[tokio::test]
async fn the_title_of_a_host_session_stays_in_the_answer() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let home = root.join("home");
    let written = root.join("written");
    let project = home.join(".claude/projects/-work-north-coast");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(written.join("config")).unwrap();
    let line = json!({"type": "user", "cwd": "/work/north coast",
                      "message": {"role": "user", "content": TITLE}});
    fs::write(project.join("c-1.jsonl"), format!("{line}\n")).unwrap();

    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let log = File::create(written.join("daemon.log")).unwrap();
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", written.join("xdg"))
            .env("OCEAN_CONFIG_DIR", written.join("config"))
            .env("OCEAN_BIND", address.to_string())
            .env("OCEAN_ALLOWED_HOSTS", "ocean.example")
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "fake-ok")
            .env("RUST_LOG", "trace")
            .current_dir(&written)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    );

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let url = format!("http://{address}/v1/host-sessions");
    let answer: Value = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            assert!(daemon.0.try_wait().unwrap().is_none(), "daemon exited");
            if let Ok(response) = client.get(&url).send().await {
                break response.error_for_status().unwrap().json().await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("fixture daemon startup");
    // A tunnel or proxy on this computer passes other people's requests on.
    for (name, value) in [("host", "ocean.example"), ("x-forwarded-for", "192.0.2.9")] {
        let response = client.get(&url).header(name, value).send().await.unwrap();
        assert_eq!(response.status(), 403, "{name}");
        let refusal: Value = response.json().await.unwrap();
        assert_eq!(refusal, json!({"ok": false, "code": "not_this_computer"}));
    }
    drop(daemon);

    let session = &answer["sessions"][0];
    assert_eq!(session["title"], TITLE, "{answer}");
    assert_eq!(session["folder"], "/work/north coast");
    assert_eq!(session["active"], true);
    assert_eq!(answer["sessions"].as_array().unwrap().len(), 1);

    let log = fs::read_to_string(written.join("daemon.log")).unwrap();
    assert!(log.contains("/v1/host-sessions"), "the request was logged");
    assert!(written.join("config/observatory.db").exists());
    let mut found = Vec::new();
    files_with_the_title(&written, &mut found);
    assert_eq!(found, Vec::<String>::new());
}
