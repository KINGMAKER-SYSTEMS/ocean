//! The real program in a terminal, against a stub daemon.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde_json::Value;

pub trait Daemon: Send + 'static {
    /// The answer to a route, or `None` for a 404.
    fn answer(&mut self, route: &str, body: Value) -> Option<Value>;
}

fn serve(daemon: &Mutex<impl Daemon>, stream: TcpStream) -> std::io::Result<()> {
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

pub struct Terminal {
    pub screen: Arc<Mutex<vt100::Parser>>,
    /// How often the bell rang.
    #[allow(dead_code, reason = "not every test listens")]
    pub bells: Arc<AtomicUsize>,
    keys: Box<dyn Write + Send>,
    ocean: Box<dyn portable_pty::Child + Send + Sync>,
    _home: tempfile::TempDir,
}

impl Terminal {
    /// `prepare` writes into the config folder and gives the arguments.
    pub fn open(
        daemon: &Arc<Mutex<impl Daemon>>,
        (rows, cols): (u16, u16),
        prepare: impl FnOnce(&Path) -> Vec<String>,
    ) -> Self {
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
        // Not the AgentsWorld that may run on this computer.
        command.env("AGENTSWORLD_URL", &url);
        command.args(["--url", &url]);
        command.args(prepare(&config));
        command.cwd(home.path());
        let ocean = pair.slave.spawn_command(command).unwrap();
        let mut output = pair.master.try_clone_reader().unwrap();
        let keys = pair.master.take_writer().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let shown = screen.clone();
        let bells = Arc::new(AtomicUsize::new(0));
        let rung = bells.clone();
        std::thread::spawn(move || {
            // The other end of the terminal closes when this one is dropped.
            let _master = pair.master;
            let mut bytes = [0; 8192];
            while let Ok(read @ 1..) = output.read(&mut bytes) {
                shown.lock().unwrap().process(&bytes[..read]);
                let bells = bytes[..read].iter().filter(|byte| **byte == 7).count();
                rung.fetch_add(bells, Ordering::Relaxed);
            }
        });
        Self {
            screen,
            bells,
            keys,
            ocean,
            _home: home,
        }
    }

    pub fn until(&self, text: &str) -> String {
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

    pub fn send(&mut self, bytes: &str) {
        self.keys.write_all(bytes.as_bytes()).unwrap();
        self.keys.flush().unwrap();
    }

    /// Keys from a person: one after the other, with a pause before the first.
    pub fn press(&mut self, keys: &str) {
        std::thread::sleep(Duration::from_millis(1200));
        for key in keys.chars() {
            self.send(key.encode_utf8(&mut [0; 4]));
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.ocean.kill();
        let _ = self.ocean.wait();
    }
}
