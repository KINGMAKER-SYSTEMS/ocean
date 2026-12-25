//! A real embedded terminal: a shell in a PTY, parsed by vt100, rendered by
//! tui-term. Harvested near-verbatim from CTRL's `term.rs` — it's already
//! provider-agnostic. The reader stays on a std thread (PTY reads are blocking
//! and infrequent); the app pumps it each tick.

use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

// vt100 underflows on 1-column grids (seen on 0.15; 0.16 doesn't claim a fix
// either), so keep the PTY at a safe floor.
const MIN_ROWS: u16 = 2;
const MIN_COLS: u16 = 8;

pub struct TermPane {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    pub parser: vt100::Parser,
    rx: Receiver<Vec<u8>>,
    rows: u16,
    cols: u16,
    scrollback: usize,
}

/// `$SHELL` when set; otherwise `/bin/sh`, which exists on every POSIX system
/// (the previous `/bin/zsh` fallback is missing on Linux runners).
fn resolve_shell(shell_env: Option<String>) -> String {
    shell_env.unwrap_or_else(|| "/bin/sh".into())
}

impl TermPane {
    pub fn new(cwd: &std::path::Path, rows: u16, cols: u16) -> Result<Self> {
        let rows = rows.max(MIN_ROWS);
        let cols = cols.max(MIN_COLS);
        let pty = native_pty_system();
        let pair = pty.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let shell = resolve_shell(std::env::var("SHELL").ok());
        let mut cmd = CommandBuilder::new(shell);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        // OSC 7577 security: Ocean owns the outer terminal's resume record, so
        // nested shells must not inherit the outer pane's signing token.
        cmd.env_remove(super::resume::TOKEN_ENV);
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            master: pair.master,
            writer,
            child,
            parser: vt100::Parser::new(rows, cols, 2000),
            rx,
            rows,
            cols,
            scrollback: 0,
        })
    }

    /// Drain pending shell output into the vt100 parser. Returns true if any
    /// bytes were processed (so the caller can request a redraw).
    pub fn pump(&mut self) -> bool {
        let mut any = false;
        while let Ok(bytes) = self.rx.try_recv() {
            self.parser.process(&bytes);
            any = true;
        }
        any
    }

    /// Whether the shell itself is over.
    pub fn has_ended(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(MIN_ROWS);
        let cols = cols.max(MIN_COLS);
        if rows == self.rows && cols == self.cols {
            return;
        }
        self.rows = rows;
        self.cols = cols;
        self.parser.screen_mut().set_size(rows, cols);
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    pub fn send(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        let _ = self.writer.flush();
    }

    pub fn send_key(&mut self, k: KeyEvent) {
        if self.scrollback != 0 {
            self.scrollback = 0;
            self.parser.screen_mut().set_scrollback(0);
        }
        let bytes = key_to_bytes(k);
        if !bytes.is_empty() {
            self.send(&bytes);
        }
    }

    /// Paste into the child. When the inner app enabled bracketed paste
    /// (DEC mode 2004 — vt100 tracks it from the child's own escape output),
    /// wrap the text in the paste markers so the app receives one atomic
    /// paste; otherwise fall back to classic terminal behavior where pasted
    /// newlines arrive as carriage returns.
    pub fn paste(&mut self, text: &str) {
        if self.scrollback != 0 {
            self.scrollback = 0;
            self.parser.screen_mut().set_scrollback(0);
        }
        let bytes = paste_bytes(text, self.parser.screen().bracketed_paste());
        if !bytes.is_empty() {
            self.send(&bytes);
        }
    }
}

/// Translate a crossterm key event into the byte sequence a shell expects.
pub fn key_to_bytes(k: KeyEvent) -> Vec<u8> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let mut out: Vec<u8> = Vec::new();
    match k.code {
        KeyCode::Char(c) => {
            if ctrl {
                let b = (c.to_ascii_uppercase() as u8).wrapping_sub(b'@') & 0x7f;
                out.push(b);
            } else {
                if alt {
                    out.push(0x1b);
                }
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        KeyCode::Enter => out.push(b'\r'),
        KeyCode::Backspace => out.push(0x7f),
        KeyCode::Tab => out.push(b'\t'),
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Esc => out.push(0x1b),
        KeyCode::Up => out.extend_from_slice(b"\x1b[A"),
        KeyCode::Down => out.extend_from_slice(b"\x1b[B"),
        KeyCode::Right => out.extend_from_slice(b"\x1b[C"),
        KeyCode::Left => out.extend_from_slice(b"\x1b[D"),
        KeyCode::Home => out.extend_from_slice(b"\x1b[H"),
        KeyCode::End => out.extend_from_slice(b"\x1b[F"),
        KeyCode::PageUp => out.extend_from_slice(b"\x1b[5~"),
        KeyCode::PageDown => out.extend_from_slice(b"\x1b[6~"),
        KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
        _ => {}
    }
    out
}

/// The byte stream a paste produces for the child PTY. Bracketed mode wraps
/// the text VERBATIM in ESC[200~ / ESC[201~ (the app un-brackets it itself);
/// raw mode converts newlines to carriage returns — what a real terminal
/// sends on paste — so line-oriented prompts see Enter, not a bare LF.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod paste_tests {
    use super::{key_to_bytes, paste_bytes, resolve_shell};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
        key_to_bytes(KeyEvent::new(code, mods))
    }

    fn plain(code: KeyCode) -> Vec<u8> {
        key(code, KeyModifiers::NONE)
    }

    #[test]
    fn shell_falls_back_to_bin_sh_when_env_unset() {
        assert_eq!(resolve_shell(None), "/bin/sh");
    }

    #[test]
    fn shell_uses_env_when_set() {
        assert_eq!(resolve_shell(Some("/usr/bin/fish".into())), "/usr/bin/fish");
    }

    #[test]
    fn raw_paste_converts_newlines_to_carriage_returns() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc".to_vec());
    }

    #[test]
    fn bracketed_paste_wraps_text_verbatim() {
        let got = paste_bytes("x\ny", true);
        assert_eq!(got, b"\x1b[200~x\ny\x1b[201~".to_vec());
    }

    #[test]
    fn plain_char_is_its_byte() {
        assert_eq!(plain(KeyCode::Char('a')), b"a".to_vec());
    }

    #[test]
    fn multibyte_char_is_utf8() {
        assert_eq!(plain(KeyCode::Char('é')), "é".as_bytes().to_vec());
        assert_eq!(plain(KeyCode::Char('é')), vec![0xc3, 0xa9]);
    }

    #[test]
    fn ctrl_letters_map_to_control_codes() {
        assert_eq!(key(KeyCode::Char('c'), KeyModifiers::CONTROL), vec![0x03]);
        assert_eq!(key(KeyCode::Char('C'), KeyModifiers::CONTROL), vec![0x03]);
        assert_eq!(key(KeyCode::Char('['), KeyModifiers::CONTROL), vec![0x1b]);
    }

    #[test]
    fn alt_char_is_esc_prefixed() {
        assert_eq!(key(KeyCode::Char('x'), KeyModifiers::ALT), vec![0x1b, b'x']);
    }

    #[test]
    fn control_keys_encode_as_single_bytes() {
        assert_eq!(plain(KeyCode::Enter), b"\r".to_vec());
        assert_eq!(plain(KeyCode::Backspace), vec![0x7f]);
        assert_eq!(plain(KeyCode::Tab), b"\t".to_vec());
        assert_eq!(plain(KeyCode::Esc), vec![0x1b]);
    }

    #[test]
    fn named_keys_encode_as_escape_sequences() {
        let cases: [(KeyCode, &[u8]); 10] = [
            (KeyCode::BackTab, b"\x1b[Z"),
            (KeyCode::Up, b"\x1b[A"),
            (KeyCode::Down, b"\x1b[B"),
            (KeyCode::Right, b"\x1b[C"),
            (KeyCode::Left, b"\x1b[D"),
            (KeyCode::Home, b"\x1b[H"),
            (KeyCode::End, b"\x1b[F"),
            (KeyCode::PageUp, b"\x1b[5~"),
            (KeyCode::PageDown, b"\x1b[6~"),
            (KeyCode::Delete, b"\x1b[3~"),
        ];
        for (code, want) in cases {
            assert_eq!(plain(code), want.to_vec(), "{code:?}");
        }
    }

    #[test]
    fn unmapped_key_is_empty() {
        assert!(plain(KeyCode::F(1)).is_empty());
    }
}

#[cfg(all(test, unix))]
mod pty_io_tests {
    use super::TermPane;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    fn press(pane: &mut TermPane, code: KeyCode) {
        pane.send_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn send_key_and_pump_round_trip_through_real_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut pane = TermPane::new(dir.path(), 24, 80).expect("spawn shell");

        for c in "echo ocean_pty_ok".chars() {
            press(&mut pane, KeyCode::Char(c));
        }
        press(&mut pane, KeyCode::Enter);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut pumped = false;
        while Instant::now() < deadline {
            pumped |= pane.pump();
            if pane.parser.screen().contents().contains("ocean_pty_ok") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pumped, "pump never reported shell output");
        let screen = pane.parser.screen().contents();
        assert!(screen.contains("ocean_pty_ok"), "screen: {screen:?}");

        // Once the shell goes quiet (prompt redraws included), pump reports
        // nothing new.
        let mut drained = false;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            if !pane.pump() {
                drained = true;
                break;
            }
        }
        assert!(drained, "shell output never settled");
        assert!(!pane.pump());
    }

    /// Pump until the shell has produced no output for a sustained quiet
    /// window. One quiet poll is not enough: shell startup output can arrive
    /// after a short gap, and that late output was being counted as a
    /// reaction to the unmapped key.
    fn settle_shell(pane: &mut TermPane) {
        let quiet_for = Duration::from_millis(500);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet_since = Instant::now();
        while Instant::now() < deadline {
            if pane.pump() {
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= quiet_for
                && !pane.parser.screen().contents().trim().is_empty()
            {
                // Only trust quiet once the prompt has been drawn; a slow
                // shell can stay silent past the quiet window at startup.
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn unmapped_key_sends_nothing_and_does_not_panic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut pane = TermPane::new(dir.path(), 24, 80).expect("spawn shell");
        // Let the shell's startup output settle before the keypress: a single
        // quiet poll is not enough on a loaded runner, where the prompt can
        // arrive late, so wait for a sustained quiet window.
        settle_shell(&mut pane);
        let before = pane.parser.screen().contents();
        press(&mut pane, KeyCode::F(1));
        std::thread::sleep(Duration::from_millis(300));
        pane.pump();
        assert_eq!(
            pane.parser.screen().contents(),
            before,
            "unmapped key produced shell output"
        );
    }
}
