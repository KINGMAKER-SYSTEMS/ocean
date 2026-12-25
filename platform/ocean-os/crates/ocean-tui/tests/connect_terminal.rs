//! `/connect` and `/devices` in the real program, in a terminal of a common size
//! and in a large one, against a stub daemon.
#![cfg(unix)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};

mod terminal;
use terminal::Terminal;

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

impl terminal::Daemon for Daemon {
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

/// The rows of half blocks in black and white.
fn qr_rows(terminal: &Terminal) -> usize {
    let parser = terminal.screen.lock().unwrap();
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

#[test]
fn a_phone_joins_in_a_small_and_in_a_large_terminal() {
    for (rows, cols) in [(24, 80), (50, 80), (50, 160)] {
        let daemon = Arc::new(Mutex::new(Daemon::default()));
        let mut terminal = Terminal::open(&daemon, (rows, cols), |_| Vec::new());
        // The start menu comes first. Its first entry is a new chat.
        terminal.until("resume session");
        terminal.press("\r");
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
            assert_eq!(qr_rows(&terminal), 0, "{screen}");
            assert!(screen.contains("Make this window taller"), "{screen}");
        } else {
            assert_eq!(qr_rows(&terminal), (code.width() + 9) / 2, "{screen}");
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
