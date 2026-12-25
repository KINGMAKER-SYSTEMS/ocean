//! `/connect` and `/devices` in the real program, in a terminal of a common size
//! and in a large one, against a stub daemon.
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde_json::{json, Value};

const DEVICE: &str = "00000000-0000-0000-0000-000000000009";
/// Nothing on the way to the first visit: it fails at once.
const ADDRESS: &str = "localhost";

/// One device can join, with the number 42.
#[derive(Default)]
struct Daemon {
    on: bool,
    ends_at: Option<String>,
    waiting: bool,
    device: Option<Value>,
    decisions: Vec<Value>,
}

impl Daemon {
    fn answer(&mut self, route: &str, body: Value) -> Option<Value> {
        let access = json!({
            "ok": true, "on": self.on, "address": ADDRESS, "sign_in": "ana@example.com",
            "problem": null,
        });
        Some(match route {
            "GET /health" => json!({
                "ok": true, "service": "ocean", "version": "1", "backend": "native",
                "web_app": true,
            }),
            "GET /v1/devices" => json!({
                "ok": true,
                "access": access,
                "devices": self.device.iter().collect::<Vec<_>>(),
                "waiting": self.waiting.then(|| json!({
                    "id": DEVICE, "sign_in": "ana@example.com", "label": "iPhone",
                })),
                "code_ends_at": self.ends_at,
            }),
            "GET /v1/devices/access" => access,
            "POST /v1/devices/access" => {
                self.on = body["on"] == true;
                return self.answer("GET /v1/devices/access", Value::Null);
            }
            "POST /v1/devices/codes" => {
                let ends_at = chrono::Utc::now() + chrono::TimeDelta::minutes(10);
                self.ends_at = Some(ends_at.to_rfc3339());
                json!({ "ok": true, "code": "K7QF-2MXD", "ends_at": self.ends_at })
            }
            _ if route == format!("POST /v1/devices/{DEVICE}/decision") => {
                self.decisions.push(body.clone());
                (self.waiting, self.ends_at) = (false, None);
                let device = json!({
                    "id": DEVICE, "name": body["name"], "send": body["send"],
                    "sign_in": "ana@example.com", "last_seen_at": chrono::Utc::now(),
                    "ends_at": "2027-03-24T10:30:00Z",
                });
                self.device = Some(device.clone());
                json!({ "ok": true, "device": device })
            }
            _ => return None,
        })
    }
}

fn serve(daemon: &Mutex<Daemon>, stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let route = request.split(" HTTP/").next().unwrap();
    let body = serde_json::from_slice(&body).unwrap_or_default();
    let answer = daemon.lock().unwrap().answer(route, body);
    let status = if answer.is_some() { 200 } else { 404 };
    let answer = answer.map_or(String::new(), |answer| answer.to_string());
    write!(
        reader.into_inner(),
        "HTTP/1.1 {status} \r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

struct Terminal {
    screen: Arc<Mutex<vt100::Parser>>,
    keys: Box<dyn Write + Send>,
    ocean: Box<dyn portable_pty::Child + Send + Sync>,
    _home: tempfile::TempDir,
}

impl Terminal {
    fn open(daemon: &Arc<Mutex<Daemon>>, rows: u16, cols: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let daemon = daemon.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let daemon = daemon.clone();
                std::thread::spawn(move || serve(&daemon, stream));
            }
        });

        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        std::fs::create_dir(&config).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = config.join("operator.key");
        std::fs::write(&key, "the-key").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_ocean-tui"));
        command.env_clear();
        command.env("HOME", home.path());
        command.env("OCEAN_CONFIG_DIR", &config);
        command.env("PATH", "/usr/bin:/bin");
        command.env("TERM", "xterm-256color");
        command.env("NO_PROXY", "*");
        command.args(["--url", &url]);
        command.cwd(home.path());
        let ocean = pair.slave.spawn_command(command).unwrap();
        let mut output = pair.master.try_clone_reader().unwrap();
        let keys = pair.master.take_writer().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let shown = screen.clone();
        std::thread::spawn(move || {
            // The other end of the terminal closes when this one is dropped.
            let _master = pair.master;
            let mut bytes = [0; 8192];
            while let Ok(read @ 1..) = output.read(&mut bytes) {
                shown.lock().unwrap().process(&bytes[..read]);
            }
        });
        let mut terminal = Self {
            screen,
            keys,
            ocean,
            _home: home,
        };
        // The start menu comes first. Its first entry is a new chat.
        terminal.until("resume session");
        terminal.press("\r");
        terminal
    }

    fn until(&self, text: &str) -> String {
        let started = Instant::now();
        loop {
            let screen = self.screen.lock().unwrap().screen().contents();
            if screen.to_lowercase().contains(&text.to_lowercase()) {
                return screen;
            }
            let waited = started.elapsed();
            assert!(waited < Duration::from_secs(60), "{text}:\n{screen}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn send(&mut self, bytes: &str) {
        self.keys.write_all(bytes.as_bytes()).unwrap();
        self.keys.flush().unwrap();
    }

    /// Keys from a person: one after the other, with a pause before the first.
    fn press(&mut self, keys: &str) {
        std::thread::sleep(Duration::from_millis(1200));
        for key in keys.chars() {
            self.send(key.encode_utf8(&mut [0; 4]));
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// The rows of half blocks in black and white.
    fn qr_rows(&self) -> usize {
        let parser = self.screen.lock().unwrap();
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        let is_module = |row, col| {
            let cell = screen.cell(row, col).unwrap();
            let fixed = |color| matches!(color, vt100::Color::Idx(16 | 231));
            cell.contents() == "▀" && fixed(cell.fgcolor()) && fixed(cell.bgcolor())
        };
        let shown = |row: &u16| (0..cols).any(|col| is_module(*row, col));
        (0..rows).filter(shown).count()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.ocean.kill();
        let _ = self.ocean.wait();
    }
}

#[test]
fn a_phone_joins_in_a_small_and_in_a_large_terminal() {
    for (rows, cols) in [(24, 80), (50, 80), (50, 160)] {
        let daemon = Arc::new(Mutex::new(Daemon::default()));
        let mut terminal = Terminal::open(&daemon, rows, cols);
        terminal.press("/connect");
        terminal.press("\r");
        let screen = terminal.until("y turn on");
        assert!(screen.contains("Turn phone access on?"), "{screen}");
        assert!(!daemon.lock().unwrap().on);

        terminal.press("y");
        let screen = terminal.until("K7QF-2MXD");
        assert!(
            screen.contains("https://localhost:4783/connect"),
            "{screen}"
        );
        let link = "https://localhost:4783/connect#K7QF-2MXD";
        let code = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L).unwrap();
        if rows == 24 {
            assert_eq!(terminal.qr_rows(), 0, "{screen}");
            assert!(screen.contains("Make this window taller"), "{screen}");
        } else {
            assert_eq!(terminal.qr_rows(), (code.width() + 9) / 2, "{screen}");
        }

        daemon.lock().unwrap().waiting = true;
        terminal.until("iPhone, signed in as ana@example.com");
        // A paste counts for nothing, whether the terminal marks it or not.
        terminal.send("\x1b[200~42\r1\r\x1b[201~");
        terminal.until("Pasted text does not count.");
        std::thread::sleep(Duration::from_millis(1200));
        terminal.send("42\r1\r\r");
        terminal.until("What may iPhone do?");
        terminal.press("1");
        terminal.until("Its name in your list:");
        assert!(daemon.lock().unwrap().decisions.is_empty());
        terminal.press("\r");
        terminal.until("iPhone is connected.");
        let yes = json!({ "number": 42, "send": true, "name": "iPhone" });
        assert_eq!(daemon.lock().unwrap().decisions, [yes]);

        terminal.press("\r");
        terminal.press("/devices");
        terminal.press("\r");
        let screen = terminal.until("Phone access: on.");
        assert!(screen.contains("› iPhone"), "{screen}");
        assert!(screen.contains("may send, used in the last hour, ends 24 Mar 2027"));
        terminal.press("\r");
        terminal.press("r");
        let screen = terminal.until("Remove iPhone? It is cut off at once.");
        assert!(screen.contains("y yes · n no"), "{screen}");
    }
}
