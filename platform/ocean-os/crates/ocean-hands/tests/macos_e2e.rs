//! The real macOS backend on a real screen, with two AppKit windows: the target
//! app, and another app floating over part of it.
//!
//! `scripts/macos-e2e.sh` starts them. Without it these tests skip, so nobody's
//! screen is ever captured or clicked.

#![cfg(all(target_os = "macos", feature = "macos"))]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ocean_hands::backend::macos::ax::MacAx;
use ocean_hands::backend::macos::input::MacInput;
use ocean_hands::backend::macos::open;
use ocean_hands::backend::macos::proc::ProcProbe;
use ocean_hands::backend::macos::screen::{MacCapture, window_list};
use ocean_hands::backend::macos::stop::start_monitor;
use ocean_hands::backend::monitor::ChannelMonitor;
use ocean_hands::clock::percentile;
use ocean_hands::core::backend::{Accessibility, AxAction, Capture, Input};
use ocean_hands::core::consent::Gate;
use ocean_hands::core::plan::PlannedEvent;
use ocean_hands::core::privacy::{CaptureScope, ProcessProbe, TargetBinding, element_table, plan_capture};
use ocean_hands::core::safety::{EVENT_TAG, UserEventKind};
use ocean_hands::core::types::AxElement;
use ocean_hands::core::{Config, Hands, Mode, Outcome};
use ocean_hands::gate::Platform;
use serde_json::Value;

const TARGET: &str = "OCEAN_HANDS_E2E_TARGET";
const OTHER: &str = "OCEAN_HANDS_E2E_OTHER";

/// The one screen, for one test at a time; None (skip) outside the script.
fn screen() -> Option<MutexGuard<'static, ()>> {
    static SCREEN: Mutex<()> = Mutex::new(());
    if std::env::var_os(TARGET).is_none() {
        eprintln!("skipped: run scripts/macos-e2e.sh");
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

/// The display the fixtures are on.
fn main_display(capture: &MacCapture) -> u32 {
    let displays = capture.displays();
    displays.iter().find(|d| d.origin == [0.0, 0.0]).unwrap().id
}

fn private(display: u32, binding: TargetBinding) -> CaptureScope {
    CaptureScope::Private {
        display,
        binding,
        name: "hands-fixture".into(),
    }
}

fn is_red(p: &[u8]) -> bool {
    p[0] > 150 && p[1] < 100 && p[2] < 100
}

/// Every control of an app, with the frame it was read for.
fn controls(ax: &mut MacAx, app: TargetBinding) -> Vec<AxElement> {
    let capture = MacCapture::new(Some(app));
    let display = main_display(&capture);
    let bounds = capture.display_bounds(display).unwrap();
    let size = [bounds[2] as u32, bounds[3] as u32];
    element_table(&ax.tree(app, bounds, size).unwrap(), app, size).0
}

fn named(table: &[AxElement], title: &str) -> AxElement {
    let found = table.iter().find(|e| e.title.as_deref() == Some(title));
    found.unwrap_or_else(|| panic!("no {title}: {table:?}")).clone()
}

#[test]
fn the_screen_the_controls_and_the_monitor_are_real() {
    let Some(_screen) = screen() else { return };
    let target = binding(TARGET);

    // 1. Window list: the target's, owned by pid plus start time, and the other
    //    app's in front of it.
    let mut full = MacCapture::new(None);
    let display = main_display(&full);
    let bounds = full.display_bounds(display).unwrap();
    let windows = full.windows();
    assert!(windows.iter().any(|w| w.owner == target), "{windows:?}");
    let list = window_list();
    let place = |var| list.iter().position(|w| w.pid == binding(var).pid).unwrap();
    assert!(place(OTHER) < place(TARGET), "{list:?}");

    // 2. Full screen: the whole display, other apps included.
    let plan = plan_capture(&CaptureScope::FullScreen { display }, bounds, &windows).unwrap();
    let (canvas, owner) = full.grab_canvas(display, &plan).unwrap();
    assert_eq!(owner, None);
    assert!(canvas.width as f64 >= bounds[2].min(1920.0), "{} wide", canvas.width);
    assert!(
        canvas.rgb.chunks(3).any(is_red),
        "the other app shows in a full-screen frame"
    );
    assert_eq!(&full.grab(display, &plan).unwrap().jpeg[..2], &[0xff, 0xd8]);

    // 3. One app: only the target's own pixels, even where the other window
    //    covers it; black everywhere else.
    let mut one = MacCapture::new(Some(target));
    let plan = plan_capture(&private(display, target), bounds, &one.windows()).unwrap();
    let size = one.frame_size(display, &plan);
    for _ in 0..10 {
        let (canvas, owner) = one.grab_canvas(display, &plan).unwrap();
        assert_eq!(size, Some([canvas.width, canvas.height]));
        assert_eq!(owner, Some(target));
        assert!(
            !canvas.rgb.chunks(3).any(is_red),
            "no pixel of the other app in a one-app frame"
        );
        assert_eq!(&canvas.rgb[..3], &[0, 0, 0], "the padding around the window is black");
        // Most of the window is the blue the other app covers a part of.
        let blue = canvas.rgb.chunks(3).filter(|p| p[2] > 150 && p[0] < 100).count();
        let scale = canvas.width as f64 / plan.region[2];
        assert!(
            blue as f64 > 60_000.0 * scale * scale,
            "{blue} blue pixels at scale {scale}"
        );
    }

    // 4. Controls: the target only; the password is never listed.
    let mut ax = MacAx::new(target);
    let table = controls(&mut ax, target);
    let (name, button) = (named(&table, "Name"), named(&table, "Press me"));
    assert_eq!((name.role.as_str(), button.role.as_str()), ("field", "button"));
    let dump = serde_json::to_string(&table).unwrap();
    assert!(!dump.contains("hunter2"), "the password text leaked");
    assert!(!dump.contains("Password"), "password field listed: {dump}");

    // 5. Background mode acts through the controls without the pointer.
    let pointer = pointer();
    let pressed = status(TARGET)["pressed"].as_u64().unwrap();
    assert_eq!(ax.act(target, &button, &AxAction::Press), Ok("ax-press"));
    wait_for("the press", || status(TARGET)["pressed"] == pressed + 1);
    assert_eq!(ax.act(target, &name, &AxAction::Focus), Ok("ax-focus"));
    let wrote = ax.act(target, &name, &AxAction::Insert("Ada".into()));
    assert!(matches!(wrote, Ok("ax-insert" | "ax-value")), "{wrote:?}");
    wait_for("the text", || status(TARGET)["name"].as_str().unwrap().contains("Ada"));
    assert_eq!(status(OTHER)["pressed"], 0, "the other app was not touched");
    assert_eq!(self::pointer(), pointer, "the pointer did not move");

    // 6. The monitor sees the agent's own keys, and knows them.
    let (mut monitor, tx) = ChannelMonitor::new();
    start_monitor(tx).unwrap();
    let mut input = MacInput::new().unwrap();
    input.post(&[down("escape"), up("escape")], Mode::Drive, None).unwrap();
    let mut seen = Vec::new();
    wait_for("the Escape", || {
        seen.extend(monitor.drain());
        seen.iter().any(|u| u.kind == UserEventKind::KeyDown { escape: true })
    });
    assert!(
        seen.iter().all(|u| u.tag == EVENT_TAG),
        "the agent's input is tagged: {seen:?}"
    );
}

#[test]
fn the_runner_clicks_and_types_in_the_app_and_never_in_another() {
    let Some(_screen) = screen() else { return };
    let (mut hands, target) = drive();

    let pressed = status(TARGET)["pressed"].as_u64().unwrap();
    let (x, y) = left_end(&mut hands, "Press me");
    let ran = act(&mut hands, &format!("click {x} {y}"));
    assert_eq!(ran[0].result, Ok("hid-events"), "{ran:?}");
    wait_for("the click", || status(TARGET)["pressed"] == pressed + 1);

    // Shifted, on no key at all, then a shortcut by the letter it is named for.
    let (x, y) = left_end(&mut hands, "Name");
    let ran = act(&mut hands, &format!("click {x} {y}\ntype \"aZ?é€ж\""));
    assert!(ran.iter().all(|o| o.result.is_ok()), "{ran:?}");
    wait_for("the typed text", || {
        status(TARGET)["name"].as_str().unwrap().contains("aZ?é€ж")
    });
    let ran = act(&mut hands, "press cmd+a\ntype \"new\"");
    assert!(ran.iter().all(|o| o.result.is_ok()), "{ran:?}");
    wait_for("the text it replaced", || status(TARGET)["name"] == "new");

    // The person switches keyboards while the agent works. On the French one the
    // key that was "a" is "q", and cmd+q would quit the app.
    {
        let _back = Keyboard::switch("com.apple.keylayout.French");
        let ran = act(&mut hands, "press cmd+a\ntype \"neuf\"");
        assert!(ran.iter().all(|o| o.result.is_ok()), "{ran:?}");
        wait_for("the text it replaced in French", || status(TARGET)["name"] == "neuf");
    }

    // The other app's button lies over the target's window: the frame shows the
    // target there, so only the check on the receiving window stops it.
    let look = hands.look().unwrap();
    let capture = MacCapture::new(Some(target));
    let display = main_display(&capture);
    let bounds = capture.display_bounds(display).unwrap();
    let region = plan_capture(&private(display, target), bounds, &capture.windows())
        .unwrap()
        .region;
    let scale = look.frame.width as f64 / region[2];
    let at = |i: usize| (status(OTHER)["button"][i].as_f64().unwrap() - region[i]) * scale;
    let ran = hands
        .act(look.seq, &format!("click {} {}", at(0) as i64, at(1) as i64))
        .unwrap();
    let why = ran[0].result.clone().unwrap_err();
    assert!(why.starts_with("off_target_window: blocked"), "{why}");

    // Keys go to the app in front, so with the other one there none are sent.
    let other = binding(OTHER);
    let mut ax = MacAx::new(other);
    let field = named(&controls(&mut ax, other), "Name");
    ax.act(other, &field, &AxAction::Focus).unwrap();
    wait_for("the other app in front", || status(OTHER)["front"] == true);
    let why = act(&mut hands, "type \"x\"")[0].result.clone().unwrap_err();
    assert!(why.starts_with("target_not_front"), "{why}");

    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(status(OTHER)["pressed"], 0, "the other app was not clicked");
    assert_eq!(status(OTHER)["name"], "", "the other app was not typed in");
}

#[test]
fn a_persons_escape_twice_stops_the_agent() {
    let Some(_screen) = screen() else { return };
    let (mut hands, _) = drive();
    let pressed = status(TARGET)["pressed"].clone();
    let (x, y) = left_end(&mut hands, "Press me");
    let seq = hands.look().unwrap().seq;
    let fixture = std::env::var("OCEAN_HANDS_E2E_FIXTURE").unwrap();
    let ran = std::process::Command::new(fixture).arg("escape").status().unwrap();
    assert!(ran.success());
    std::thread::sleep(Duration::from_millis(300));
    let stopped = hands.act(seq, &format!("click {x} {y}"));
    let clicked = stopped.as_ref().is_ok_and(|ran| ran.iter().any(|o| o.result.is_ok()));
    assert!(!clicked, "{stopped:?}");
    assert_eq!(status(TARGET)["pressed"], pressed);
}

#[test]
fn held_keys_are_the_agents_own_and_are_let_go() {
    let Some(_screen) = screen() else { return };
    let mut agent = MacInput::new().unwrap();
    let mut second = MacInput::new().unwrap();
    agent.post(&[down("control")], Mode::Drive, None).unwrap();
    assert_eq!(agent.held().len(), 1);
    // Its own key does not stop it; to anyone else it is a held modifier.
    agent.post(&[down("home"), up("home")], Mode::Drive, None).unwrap();
    // The system takes a moment to say that a key is down. Trying until it is
    // refused would not do: a key sent without the modifier takes it off.
    wait_for("the held key", || {
        use objc2_core_graphics::{CGEventFlags, CGEventSource, CGEventSourceStateID};
        CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).contains(CGEventFlags::MaskControl)
    });
    let theirs = second.post(&[down("home"), up("home")], Mode::Drive, None);
    assert!(theirs.unwrap_err().contains("holds a modifier"));
    agent.let_go().unwrap();
    assert!(agent.held().is_empty());
    second.post(&[down("home"), up("home")], Mode::Drive, None).unwrap();

    // A line that can not be posted whole lets go of what it already pressed.
    let nobody = TargetBinding { pid: 1, start_time: 0 };
    let press = PlannedEvent::MouseDown {
        button: ocean_hands::core::line::Button::Left,
    };
    let bad = agent.post(&[press], Mode::Drive, Some(nobody));
    assert!(bad.unwrap_err().starts_with("off_target_window"));
    assert!(agent.held().is_empty());
}

/// Another keyboard layout, chosen by another program, until this is dropped.
struct Keyboard(String);

impl Keyboard {
    fn switch(id: &str) -> Self {
        let fixture = std::env::var("OCEAN_HANDS_E2E_FIXTURE").unwrap();
        let ran = std::process::Command::new(fixture)
            .args(["layout", id])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        Keyboard(String::from_utf8(ran.stdout).unwrap())
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        let fixture = std::env::var("OCEAN_HANDS_E2E_FIXTURE").unwrap();
        let _ = std::process::Command::new(fixture).args(["layout", &self.0]).output();
    }
}

/// A drive session on the target, with the target in front.
/// Not a check: prints how long this crate and the system take, with no model.
///
///     scripts/macos-e2e.sh --ignored
#[test]
#[ignore = "prints times"]
fn how_long_a_step_takes() {
    let Some(_screen) = screen() else { return };
    let (mut hands, target) = drive();
    let mut capture = MacCapture::new(Some(target));
    let display = main_display(&capture);
    let bounds = capture.display_bounds(display).unwrap();
    let plan = plan_capture(&private(display, target), bounds, &capture.windows()).unwrap();
    let mut ax = MacAx::new(target);
    let (x, y) = left_end(&mut hands, "Press me");
    let mut times: Vec<(&str, Vec<f64>)> = Vec::new();
    for _ in 0..50 {
        let mut time = |name: &'static str, step: &mut dyn FnMut()| {
            let start = Instant::now();
            step();
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            match times.iter_mut().find(|(n, _)| *n == name) {
                Some((_, all)) => all.push(ms),
                None => times.push((name, vec![ms])),
            }
        };
        time("list of controls", &mut || drop(controls(&mut ax, target)));
        time("picture", &mut || drop(capture.grab(display, &plan).unwrap()));
        let mut seq = 0;
        time("look with a picture", &mut || seq = hands.look().unwrap().seq);
        time("look without one", &mut || seq = hands.glance().unwrap().seq);
        for line in [format!("click {x} {y}"), "scroll 40 40 0 1".into(), "wait 0".into()] {
            let name = match line.split(' ').next() {
                Some("click") => "click",
                Some("scroll") => "scroll",
                _ => "a line that sends nothing",
            };
            time(name, &mut || {
                let ran = hands.act(seq, &line).unwrap();
                assert!(ran.iter().all(|o| o.result.is_ok()), "{ran:?}");
            });
        }
    }
    for (name, all) in &times {
        let at = |q| percentile(all, q).unwrap();
        println!("time | {name} | {:.1} / {:.1} |", at(0.5), at(0.95));
    }
}

fn drive() -> (Hands, TargetBinding) {
    let target = binding(TARGET);
    let mut ax = MacAx::new(target);
    let field = named(&controls(&mut ax, target), "Name");
    ax.act(target, &field, &AxAction::Focus).unwrap();
    wait_for("the target in front", || status(TARGET)["front"] == true);

    let opened = open(Mode::Drive, Some("hands-fixture")).unwrap();
    assert_eq!(opened.target, Some(target), "the name stood for the fixture");
    let display = main_display(&MacCapture::new(None));
    let mut hands = Hands::new(
        Config {
            mode: Mode::Drive,
            drive_consent: true,
            ..Config::dry_run(private(display, target), Platform::Macos)
        },
        opened.backends,
    );
    hands.set_user_monitor(opened.monitor.expect("a way to stop it"));
    hands.on_confirm(Box::new(|_, _| true));
    hands
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    (hands, target)
}

/// Just inside the left end of a control: the other window covers the middle.
fn left_end(hands: &mut Hands, title: &str) -> (i64, i64) {
    let table = hands.look().unwrap().elements.unwrap();
    let el = table
        .elements
        .iter()
        .find(|(_, e)| e.get("title").is_some_and(|t| t == title));
    let (_, el) = el.unwrap_or_else(|| panic!("no {title}: {table:?}"));
    let at = |k: &str| el[k].as_i64().unwrap();
    (at("x") + 12, at("y") + at("h") / 2)
}

fn act(hands: &mut Hands, text: &str) -> Vec<Outcome> {
    let seq = hands.look().unwrap().seq;
    hands.act(seq, text).unwrap()
}

fn pointer() -> [f64; 2] {
    use objc2_core_graphics::CGEvent;
    let at = CGEvent::location(CGEvent::new(None).as_deref());
    [at.x, at.y]
}

fn down(key: &str) -> PlannedEvent {
    PlannedEvent::KeyDown { key: key.into() }
}

fn up(key: &str) -> PlannedEvent {
    PlannedEvent::KeyUp { key: key.into() }
}
