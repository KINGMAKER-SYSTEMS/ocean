//! The real Linux backend on a virtual X screen, with at-spi2-core and two GTK
//! windows: the target app, and another app stacked over part of it. Copied
//! from Freefall's `clients/linux/tests/xvfb_e2e.rs`; the last two tests are new.
//!
//! `scripts/linux-e2e.sh` starts all of that. Without it these tests skip, so
//! nothing on a real screen is ever captured or clicked.

#![cfg(all(target_os = "linux", feature = "linux"))]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ocean_hands::backend::linux::atspi_dbus::DbusSource;
use ocean_hands::backend::linux::ax::AtspiAx;
use ocean_hands::backend::linux::monitor::ChannelMonitor;
use ocean_hands::backend::linux::open;
use ocean_hands::backend::linux::proc::ProcProbe;
use ocean_hands::backend::linux::x11::{X11, X11Capture, XTestInput, start_monitor};
use ocean_hands::core::backend::{Accessibility, AxAction, Capture, Input};
use ocean_hands::core::consent::Gate;
use ocean_hands::core::plan::PlannedEvent;
use ocean_hands::core::privacy::{CaptureScope, ProcessProbe, TargetBinding, element_table, plan_capture};
use ocean_hands::core::safety::{EVENT_TAG, UserEventKind};
use ocean_hands::core::{Config, Hands, Mode, Outcome};
use ocean_hands::gate::Platform;
use serde_json::Value;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, PropMode, Rectangle,
    StackMode, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

const TARGET: &str = "OCEAN_HANDS_E2E_TARGET";
const OTHER: &str = "OCEAN_HANDS_E2E_OTHER";

/// The one screen, for one test at a time; None (skip) outside the script.
fn screen() -> Option<MutexGuard<'static, ()>> {
    static SCREEN: Mutex<()> = Mutex::new(());
    if std::env::var_os(TARGET).is_none() {
        eprintln!("skipped: run scripts/linux-e2e.sh");
        return None;
    }
    Some(SCREEN.lock().unwrap_or_else(|e| e.into_inner()))
}

fn status(var: &str) -> Value {
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} not set"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn binding(var: &str) -> TargetBinding {
    let pid = status(var)["pid"].as_u64().unwrap() as u32;
    TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).expect("fixture is running"),
    }
}

fn is_red(p: &[u8]) -> bool {
    p[0] > 150 && p[1] < 100 && p[2] < 100
}

#[test]
fn the_screen_the_controls_and_the_monitor_are_real() {
    let Some(_screen) = screen() else { return };
    let target = binding(TARGET);
    let other = binding(OTHER);

    // 1. Window list: both fixtures, owned by pid plus start time.
    let x = X11::connect().unwrap();
    let pointer_before = x.pointer().unwrap();
    let mut full = X11Capture::new(X11::connect().unwrap(), None).unwrap();
    let windows = full.windows();
    assert!(
        windows.iter().any(|w| w.owner == target && w.on_screen),
        "target window listed: {windows:?}"
    );
    assert!(
        windows.iter().any(|w| w.owner == other && w.on_screen),
        "other window listed"
    );
    assert_eq!(full.displays().len(), 1);
    let bounds = full.display_bounds(1).unwrap();
    assert_eq!(bounds, [0.0, 0.0, 1280.0, 800.0]);

    // 2. Full screen: the whole display, other apps included.
    let plan = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &windows).unwrap();
    let (canvas, owner) = full.grab_canvas(1, &plan).unwrap();
    assert_eq!((canvas.width, canvas.height, owner), (1280, 800, None));
    assert!(
        canvas.rgb.chunks(3).any(is_red),
        "the other app shows in a full-screen frame"
    );
    let frame = full.grab(1, &plan).unwrap();
    assert_eq!(&frame.jpeg[..2], &[0xff, 0xd8]);

    // 3. One app: only the target's own pixels, even where the other window
    //    covers it; black everywhere else.
    let scope = private(target);
    let mut private = X11Capture::new(X11::connect().unwrap(), Some(target)).unwrap();
    // The target's window counts only once Damage reports the app redrew it
    // after the redirect; until then there is no frame at all.
    wait_for("the target's first paint", || {
        private.windows().iter().any(|w| w.owner == target && w.on_screen)
    });
    let plan = plan_capture(&scope, bounds, &private.windows()).unwrap();
    assert_eq!(plan.windows, Some(1));
    let (canvas, owner) = private.grab_canvas(1, &plan).unwrap();
    assert_eq!(owner, Some(target));
    assert!(
        !canvas.rgb.chunks(3).any(is_red),
        "no pixel of the other app in a one-app frame"
    );
    assert_eq!(&canvas.rgb[..3], &[0, 0, 0], "the padding around the window is black");
    assert!(
        canvas.rgb.chunks(3).filter(|p| p[2] > 150 && p[0] < 100).count() > 1000,
        "the target's blue shows"
    );

    // The same from the very first moment, and right after a resize, when the
    // server fills the window from the screen, the other app's window included.
    let conn = x11rb::connect(None).unwrap().0;
    let mut frames = 0;
    for turn in 0..40 {
        if turn % 4 == 0 {
            private = X11Capture::new(X11::connect().unwrap(), Some(target)).unwrap();
        } else {
            let size = ConfigureWindowAux::new().width(400 + turn % 4 * 20);
            conn.configure_window(window_of(&x, target), &size)
                .unwrap()
                .check()
                .unwrap();
        }
        for _ in 0..20 {
            if let Ok(plan) = plan_capture(&scope, bounds, &private.windows())
                && let Ok((canvas, _)) = private.grab_canvas(1, &plan)
            {
                frames += 1;
                assert!(!canvas.rgb.chunks(3).any(is_red), "the other app shows, turn {turn}");
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    assert!(frames > 100, "only {frames} frames");
    conn.configure_window(window_of(&x, target), &ConfigureWindowAux::new().width(400))
        .unwrap()
        .check()
        .unwrap();
    wait_for("the size as it was", || {
        plan_capture(&scope, bounds, &private.windows()).is_ok_and(|p| p.region == plan.region)
    });

    // 4. Controls: the target only; the password is never listed.
    let mut ax = AtspiAx::new(DbusSource::connect().unwrap(), Box::new(ProcProbe));
    let size = [canvas.width, canvas.height];
    let tree = ax.tree(target, plan.region, size).unwrap();
    let (table, _) = element_table(&tree, target, size);
    let titles: Vec<String> = table.iter().filter_map(|e| e.title.clone()).collect();
    assert!(
        titles.contains(&"Press me".into()) && titles.contains(&"Name".into()),
        "{titles:?}"
    );
    assert!(
        !titles.contains(&"Password".into()),
        "password field listed: {titles:?}"
    );
    let dump = serde_json::to_string(&table).unwrap();
    assert!(!dump.contains("hunter2"), "the password text leaked");

    // 5. Background mode acts through AT-SPI without the pointer.
    let pressed = status(TARGET)["pressed"].as_u64().unwrap();
    let el = |t: &str| table.iter().find(|e| e.title.as_deref() == Some(t)).unwrap().clone();
    assert_eq!(ax.act(target, &el("Press me"), &AxAction::Press), Ok("ax-press"));
    wait_for("the press", || status(TARGET)["pressed"] == pressed + 1);
    assert_eq!(ax.act(target, &el("Name"), &AxAction::Focus), Ok("ax-focus"));
    assert_eq!(
        ax.act(target, &el("Name"), &AxAction::Insert("Ada".into())),
        Ok("ax-insert")
    );
    wait_for("the text", || status(TARGET)["name"].as_str().unwrap().contains("Ada"));
    assert_eq!(status(OTHER)["pressed"], 0, "the other app was not touched");
    assert_eq!(x.pointer().unwrap(), pointer_before, "the pointer did not move");

    // 6. Esc twice monitor: XInput2 raw events arrive, and XTest (agent)
    //    input is tagged so it never counts as the user's.
    let (mut monitor, tx) = ChannelMonitor::new();
    start_monitor(tx).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let mut xtest = XTestInput::new(X11::connect().unwrap()).unwrap();
    xtest.post(&[down("escape"), up("escape")], Mode::Drive, None).unwrap();
    let mut seen = Vec::new();
    wait_for("the raw Escape", || {
        seen.extend(monitor.drain());
        seen.iter().any(|u| u.kind == UserEventKind::KeyDown { escape: true })
    });
    assert!(
        seen.iter().all(|u| u.tag == EVENT_TAG),
        "XTest input is tagged as the agent's: {seen:?}"
    );
}

/// An app that draws only two corners: the server calls the box around them
/// damaged, so the frame is sent, and the rest of it must not be the screen.
#[test]
fn what_an_app_leaves_undrawn_is_black() {
    let Some(_screen) = screen() else { return };
    let pid = std::process::id();
    let me = TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).unwrap(),
    };
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = &conn.setup().roots[screen];
    let (window, gc) = (conn.generate_id().unwrap(), conn.generate_id().unwrap());
    // Over the red window, with no background: it opens showing what was there.
    let look = CreateWindowAux::new().event_mask(EventMask::EXPOSURE);
    let input_output = WindowClass::INPUT_OUTPUT;
    conn.create_window(0, window, root.root, 350, 250, 200, 200, 0, input_output, 0, &look)
        .unwrap();
    let name = conn.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
    conn.change_property32(PropMode::REPLACE, window, name, AtomEnum::CARDINAL, &[pid])
        .unwrap();
    conn.create_gc(gc, window, &CreateGCAux::new().foreground(0xff))
        .unwrap();
    conn.map_window(window).unwrap().check().unwrap();

    let mut capture = X11Capture::new(X11::connect().unwrap(), Some(me)).unwrap();
    let bounds = capture.display_bounds(1).unwrap();
    let corner = |x, y| Rectangle {
        x,
        y,
        width: 40,
        height: 40,
    };
    let mut frame = None;
    wait_for("a frame", || {
        while let Some(event) = conn.poll_for_event().unwrap() {
            if let Event::Expose(_) = event {
                conn.poly_fill_rectangle(window, gc, &[corner(0, 0), corner(160, 160)])
                    .unwrap();
            }
        }
        conn.flush().unwrap();
        frame = plan_capture(&private(me), bounds, &capture.windows())
            .ok()
            .and_then(|plan| capture.grab_canvas(1, &plan).ok());
        frame.is_some()
    });
    let rgb = frame.unwrap().0.rgb;
    assert!(rgb.chunks(3).any(|p| p == [0, 0, 255]), "the corners it drew");
    assert!(!rgb.chunks(3).any(is_red), "the window under it");
    conn.destroy_window(window).unwrap().check().unwrap();
}

#[test]
fn the_runner_clicks_and_types_in_the_app_and_never_in_the_one_over_it() {
    let Some(_screen) = screen() else { return };
    // Focusing the target in another test may have raised it.
    let x = X11::connect().unwrap();
    let conn = x11rb::connect(None).unwrap().0;
    let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
    conn.configure_window(window_of(&x, binding(OTHER)), &above)
        .unwrap()
        .check()
        .unwrap();
    let opened = open(Mode::Drive, Some("hands-fixture")).unwrap();
    let target = opened.target.unwrap();
    assert_eq!(target, binding(TARGET), "the name stood for the fixture");
    let mut hands = Hands::new(
        Config {
            mode: Mode::Drive,
            drive_consent: true,
            ..Config::dry_run(private(target), Platform::Linux)
        },
        opened.backends,
    );
    hands.set_user_monitor(opened.monitor.expect("a way to stop it"));
    hands.on_confirm(Box::new(|_, _| true));
    hands
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    wait_for("the target's first paint", || hands.look().is_ok());

    let pressed = status(TARGET)["pressed"].as_u64().unwrap();
    let (x, y) = left_end(&mut hands, "Press me");
    let ran = act(&mut hands, &format!("click {x} {y}"));
    assert_eq!(ran[0].result, Ok("hid-events"), "{ran:?}");
    wait_for("the click", || status(TARGET)["pressed"] == pressed + 1);

    // On the keyboard, shifted, and not on it at all.
    let (x, y) = left_end(&mut hands, "Name");
    let ran = act(&mut hands, &format!("click {x} {y}\ntype \"aZ?é€ж\""));
    assert!(ran.iter().all(|o| o.result.is_ok()), "{ran:?}");
    wait_for("the typed text", || {
        status(TARGET)["name"].as_str().unwrap().contains("aZ?é€ж")
    });

    // The other app's button lies over the target's window: the frame shows
    // the target there, so only the check on the receiving window stops it.
    let look = hands.look().unwrap();
    let origin = [
        100 - i64::from(look.frame.width - 400) / 2,
        100 - i64::from(look.frame.height - 300) / 2,
    ];
    let at = status(OTHER)["button"].clone();
    let covered = [at[0].as_i64().unwrap() - origin[0], at[1].as_i64().unwrap() - origin[1]];
    let ran = hands
        .act(look.seq, &format!("click {} {}", covered[0], covered[1]))
        .unwrap();
    let why = ran[0].result.clone().unwrap_err();
    assert!(why.starts_with("off_target_window"), "{why}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(status(OTHER)["pressed"], 0, "the other app was not clicked");
}

#[test]
fn held_keys_are_the_agents_own_and_borrowed_keys_come_back() {
    let Some(_screen) = screen() else { return };
    let keyboard = || {
        let (conn, _) = x11rb::connect(None).unwrap();
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let map = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
        map.keysyms
            .chunks(map.keysyms_per_keycode as usize)
            .map(<[u32]>::to_vec)
            .collect::<Vec<_>>()
    };
    let before = keyboard();
    let spare = before.iter().filter(|k| k.iter().all(|s| *s == 0)).count();
    assert!(spare > 0);

    let mut agent = XTestInput::new(X11::connect().unwrap()).unwrap();
    let mut second = XTestInput::new(X11::connect().unwrap()).unwrap();
    agent.post(&[down("ctrl")], Mode::Drive, None).unwrap();
    assert_eq!(agent.held().len(), 1);
    // Its own key does not stop it; to anyone else it is a held modifier.
    agent.post(&[down("escape"), up("escape")], Mode::Drive, None).unwrap();
    let theirs = second.post(&[down("escape"), up("escape")], Mode::Drive, None);
    assert!(theirs.unwrap_err().contains("holds a modifier"));
    agent.let_go().unwrap();
    assert!(agent.held().is_empty());
    second.post(&[down("escape"), up("escape")], Mode::Drive, None).unwrap();

    // A line that can not be posted whole lets go of what it already pressed.
    let bad = agent.post(
        &[down("ctrl"), down("escape")],
        Mode::Drive,
        Some(TargetBinding { pid: 1, start_time: 0 }),
    );
    assert!(bad.unwrap_err().starts_with("off_target_window"));
    assert!(agent.held().is_empty());

    // More characters than there are spare keys, then the keyboard as it was.
    let text: String = (0..spare as u32 + 20)
        .filter_map(|i| char::from_u32(0x4e00 + i))
        .collect();
    agent
        .post(&[PlannedEvent::Unicode { text }], Mode::Drive, None)
        .unwrap();
    assert_ne!(keyboard(), before);
    drop(agent);
    let after = keyboard();
    let bare = |keys: &[Vec<u32>]| keys.iter().filter(|k| k.iter().all(|s| *s == 0)).count();
    assert_eq!(bare(&after), spare, "every borrowed key was given back");
}

/// The app's visible window; GTK also has a hidden helper with the same pid.
fn window_of(x: &X11, app: TargetBinding) -> u32 {
    let list = x.list();
    list.iter().find(|w| w.pid == Some(app.pid) && w.viewable).unwrap().id
}

fn private(binding: TargetBinding) -> CaptureScope {
    CaptureScope::Private {
        display: 1,
        binding,
        name: "hands-fixture".into(),
    }
}

/// Just inside the left end of a control: the other window covers the middle.
fn left_end(hands: &mut Hands, title: &str) -> (i64, i64) {
    let table = hands.look().unwrap().elements.unwrap();
    let el = table.elements.iter().find(|(_, e)| e["title"] == title);
    let (_, el) = el.unwrap_or_else(|| panic!("no {title}: {table:?}"));
    let at = |k: &str| el[k].as_i64().unwrap();
    (at("x") + 12, at("y") + at("h") / 2)
}

fn act(hands: &mut Hands, text: &str) -> Vec<Outcome> {
    let seq = hands.look().unwrap().seq;
    hands.act(seq, text).unwrap()
}

fn down(key: &str) -> PlannedEvent {
    PlannedEvent::KeyDown { key: key.into() }
}

fn up(key: &str) -> PlannedEvent {
    PlannedEvent::KeyUp { key: key.into() }
}
