//! A stand-in for Chrome in `tests/lifecycle.rs`: it takes Chrome's arguments,
//! says where DevTools listens, writes `DevToolsActivePort`, answers
//! `/json/version` and gives every DevTools command an empty answer.
//!
//! The words in the file `fake-browser` of its profile change what it does:
//! `broken` ends at once, `silent` never opens DevTools, `stubborn` does not
//! quit when asked, `helper` starts a second process.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

fn main() {
    let profile = std::env::args()
        .find_map(|arg| arg.strip_prefix("--user-data-dir=").map(PathBuf::from))
        .expect("started with a profile");
    let words = std::fs::read_to_string(profile.join("fake-browser")).unwrap_or_default();
    let told_to = |word| words.split_whitespace().any(|told| told == word);

    if told_to("broken") {
        eprintln!("this browser is broken");
        std::process::exit(1);
    }
    // Whatever goes wrong in a test, nothing of it stays.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(1);
    });
    #[cfg(unix)]
    if told_to("stubborn") {
        // SAFETY: SIG_IGN is a valid disposition for SIGTERM.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    }
    if told_to("helper") {
        let helper = std::process::Command::new("sleep").arg("60").spawn();
        write(&profile, "helper.pid", helper.expect("sleep starts").id());
    }
    let pid = std::process::id();
    write(&profile, "browser.pid", pid);
    if told_to("silent") {
        loop {
            std::thread::park();
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("an address").port();
    let path = format!("/devtools/browser/fake-{pid}");
    let url = format!("ws://127.0.0.1:{port}{path}");
    write(&profile, "DevToolsActivePort", format!("{port}\n{path}"));
    eprintln!("\nDevTools listening on {url}\n");
    for stream in listener.incoming().flatten() {
        let url = url.clone();
        std::thread::spawn(move || serve(stream, &url));
    }
}

/// Write a file that nobody can see half-written.
fn write(profile: &Path, name: &str, content: impl ToString) {
    let new = profile.join(format!("{name}.new"));
    std::fs::write(&new, content.to_string()).expect("the profile is writable");
    std::fs::rename(new, profile.join(name)).expect("the profile is writable");
}

fn serve(mut stream: TcpStream, url: &str) -> Option<()> {
    const VERSION: &[u8] = b"GET /json/version";
    let mut start = [0; VERSION.len()];
    loop {
        match stream.peek(&mut start).ok()? {
            0 => return None,
            size if size == start.len() => break,
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    if start == VERSION {
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).ok()?;
            request.push(byte[0]);
        }
        let body = json!({ "Browser": "Fake/1", "webSocketDebuggerUrl": url }).to_string();
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
        write!(
            stream,
            "{head}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .ok()?;
        return Some(());
    }
    let mut socket = tungstenite::accept(stream).ok()?;
    loop {
        let message = socket.read().ok()?;
        let Ok(command) = serde_json::from_slice::<Value>(&message.into_data()) else {
            continue;
        };
        let answer = json!({ "id": command["id"], "result": {} }).to_string();
        socket.send(answer.into()).ok()?;
    }
}
