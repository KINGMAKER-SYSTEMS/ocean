//! The runner on the fake screen: no real window, mouse or key is touched.

use ocean_hands::core::backend::AxAction;
use ocean_hands::core::consent::Gate;
use ocean_hands::core::fakes::{FakeHandles, Shared, backends};
use ocean_hands::core::privacy::{AxNode, CaptureScope, TargetBinding};
use ocean_hands::core::run::UNSCORED;
use ocean_hands::core::safety::{EVENT_TAG, UserEvent, UserEventKind};
use ocean_hands::core::{Config, Hands, Mode, Outcome};
use ocean_hands::gate::Platform;

const APP: TargetBinding = TargetBinding {
    pid: 42,
    start_time: 1000,
};

fn full_screen() -> CaptureScope {
    CaptureScope::FullScreen { display: 1 }
}

fn one_app() -> CaptureScope {
    CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "Notes".into(),
    }
}

/// A runner the user already allowed to look, on fakes.
fn hands(mode: Mode, scope: CaptureScope) -> (Hands, FakeHandles) {
    let (b, fakes) = backends(scope.binding());
    let mut hands = Hands::new(
        Config {
            mode,
            drive_consent: mode == Mode::Drive,
            ..Config::dry_run(scope, Platform::Macos)
        },
        b,
    );
    hands
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    (hands, fakes)
}

/// Say yes to everything and keep what was asked.
fn say_yes(hands: &mut Hands) -> Shared<Vec<(String, String)>> {
    let asked: Shared<Vec<(String, String)>> = Shared::default();
    let log = asked.clone();
    hands.on_confirm(Box::new(move |line, why| {
        log.get().push((line.into(), why.into()));
        true
    }));
    asked
}

fn act(hands: &mut Hands, text: &str) -> Vec<Outcome> {
    let seq = hands.look().unwrap().seq;
    hands.act(seq, text).unwrap()
}

fn posted(fakes: &FakeHandles) -> Vec<String> {
    fakes.posted.get().iter().map(|(_, e)| e.to_string()).collect()
}

fn error(o: &Outcome) -> &str {
    o.result.as_ref().unwrap_err()
}

#[test]
fn three_lines_run_in_order_after_a_yes() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    let asked = say_yes(&mut hands);
    let out = act(
        &mut hands,
        "I will search now.\nclick 640 400\ntype \"hello\"\npress cmd+a\n",
    );
    assert!(out.iter().all(|o| o.result == Ok("hid-events")), "{out:?}");
    assert_eq!(out.len(), 3, "prose is not a line");
    assert_eq!(
        posted(&fakes),
        [
            "mouse_move 640.5 400.5",
            "mouse_down left",
            "mouse_up left",
            "unicode 5 chars",
            "key_down cmd",
            "key_down a",
            "key_up a",
            "key_up cmd",
        ]
    );
    // Select all changes nothing, so only the click and the text asked.
    assert_eq!(
        *asked.get(),
        [
            ("click 640 400".to_string(), UNSCORED.to_string()),
            ("type \"hello\"".to_string(), UNSCORED.to_string()),
        ]
    );
}

#[test]
fn a_dry_run_shows_the_plan_and_posts_nothing() {
    let (mut hands, fakes) = hands(Mode::DryRun, full_screen());
    let out = act(
        &mut hands,
        "click 0 0\nwait 9000\ntype \"secret\"\nopen \"Notes\"\nsay \"hi\"",
    );
    let results: Vec<_> = out.iter().map(|o| o.result.clone().unwrap()).collect();
    assert_eq!(results, ["dry-run", "dry-run", "dry-run", "dry-run", "noop"]);
    assert_eq!(
        out[0].planned,
        ["mouse_move 0.5 0.5", "mouse_down left", "mouse_up left"]
    );
    assert_eq!(out[0].asks.as_deref(), Some(UNSCORED));
    assert_eq!(out[2].planned, ["unicode 6 chars"], "typed text stays out of the plan");
    assert!(posted(&fakes).is_empty());
}

#[test]
fn with_no_one_to_ask_nothing_risky_runs() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    let out = act(&mut hands, "move 5 5\nclick 5 5\nmove 9 9");
    assert_eq!(out[0].result, Ok("hid-events"), "moving the pointer changes nothing");
    assert!(error(&out[1]).starts_with("not confirmed"));
    assert!(
        error(&out[2]).starts_with("not run"),
        "the rest was written for another screen"
    );
    assert_eq!(posted(&fakes), ["mouse_move 5.5 5.5"]);
}

#[test]
fn a_refused_line_does_not_run_even_with_a_yes() {
    for mode in [Mode::Drive, Mode::DryRun] {
        let (mut hands, fakes) = hands(mode, full_screen());
        let asked = say_yes(&mut hands);
        let out = act(&mut hands, r#"type "sudo rm -rf /""#);
        assert_eq!(error(&out[0]), "refused: dangerous shell text");
        // The same words in pieces, over two batches: Return is refused.
        act(&mut hands, r#"type "su""#);
        let out = act(&mut hands, "type \"do ls\"\npress return");
        assert!(out[0].result.is_ok());
        assert!(error(&out[1]).starts_with("refused: dangerous shell text"), "{out:?}");
        assert!(!posted(&fakes).iter().any(|e| e.contains("return")));
        assert!(
            asked.get().iter().all(|(line, _)| !line.contains("return")),
            "never asked"
        );
    }
}

#[test]
fn a_line_that_does_not_parse_ends_the_batch() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    say_yes(&mut hands);
    for bad in ["click 5000 5", "press nokey", "box 1 2 30 40", "press #1"] {
        let out = act(&mut hands, &format!("{bad}\nclick 5 5"));
        assert!(error(&out[0]).starts_with("bad_command"), "{out:?}");
        assert!(error(&out[1]).starts_with("not run"));
    }
    assert!(posted(&fakes).is_empty());
}

#[test]
fn no_yes_means_no_frame_and_an_old_look_cannot_be_used() {
    let (b, fakes) = backends(None);
    let mut hands = Hands::new(Config::dry_run(full_screen(), Platform::Macos), b);
    assert!(hands.look().is_err());
    let mut no = Gate::new(None, Box::new(|_| None));
    assert!(hands.allow_looking(&mut no, &["OpenAI".into()]).is_err());
    assert!(hands.look().is_err());
    assert_eq!(*fakes.grabs.get(), 0, "the screen was never read");

    let mut yes = Gate::new(None, Box::new(|_| Some(true)));
    hands.allow_looking(&mut yes, &[]).unwrap();
    let old = hands.look().unwrap().seq;
    hands.look().unwrap();
    assert!(hands.act(old, "move 1 1").unwrap_err().starts_with("stale_look"));
}

#[test]
fn a_glance_takes_no_picture_and_keeps_every_other_check() {
    let (mut hands, fakes) = hands(Mode::Drive, one_app());
    fakes.tree.get().push(button("Save"));
    let look = hands.look().unwrap();
    assert_eq!(*fakes.grabs.get(), 1);
    let glance = hands.glance().unwrap();
    assert_eq!(*fakes.grabs.get(), 1, "no picture was taken");
    assert!(glance.frame.jpeg.is_empty());
    let size = |l: &ocean_hands::core::Look| [l.frame.width, l.frame.height];
    assert_eq!(size(&glance), size(&look));
    let lines = |l: ocean_hands::core::Look| l.elements.unwrap().lines("pixels", 10);
    assert_eq!(lines(glance), lines(look));

    // The app quit: a glance refuses, and it stays refused.
    fakes.alive.get().clear();
    assert!(hands.glance().is_err());
    assert!(hands.look().is_err());

    let (mut all, fakes) = self::hands(Mode::Drive, full_screen());
    assert!(!all.glance().unwrap().frame.jpeg.is_empty());
    assert_eq!(*fakes.grabs.get(), 1, "a full screen has only its picture");
}

#[test]
fn modes_that_may_not_act_refuse() {
    let (mut guide, _) = hands(Mode::Guide, one_app());
    assert!(error(&act(&mut guide, "move 5 5")[0]).contains("guide mode never acts"));
    let (mut unbound, _) = hands(Mode::Background, full_screen());
    assert_eq!(error(&act(&mut unbound, "move 5 5")[0]), "no_target_app");
    let (b, fakes) = backends(None);
    let mut cfg = Config::dry_run(full_screen(), Platform::Macos);
    cfg.mode = Mode::Drive;
    let mut no_consent = Hands::new(cfg, b);
    no_consent
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    assert!(error(&act(&mut no_consent, "move 5 5")[0]).contains("drive needs consent"));
    assert!(posted(&fakes).is_empty());
}

fn button(title: &str) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled: true,
        owner: Some(APP),
        rect: [100, 100, 80, 20],
        ..AxNode::default()
    }
}

#[test]
fn an_element_is_read_again_before_it_is_pressed() {
    let (mut hands, fakes) = hands(Mode::Background, one_app());
    let asked = say_yes(&mut hands);
    fakes.tree.get().push(button("Save"));
    let look = hands.look().unwrap();
    assert_eq!(
        look.elements.unwrap().lines("pixels", 10),
        ["#1 button \"Save\" @140,110"]
    );
    let out = hands.act(look.seq, "press #1").unwrap();
    assert_eq!(out[0].result, Ok("ax-press"));
    assert_eq!(asked.get().len(), 1);
    // The button changed since the look: what was approved is gone.
    *fakes.tree.get() = vec![button("Delete")];
    let out = hands.act(look.seq, "press #1").unwrap();
    assert_eq!(error(&out[0]), "stale_target");
    // A dialog opened around it: OK may now mean something else.
    *fakes.tree.get() = vec![AxNode {
        role: "window".into(),
        title: Some("Delete everything?".into()),
        dialog: true,
        children: vec![button("Save")],
        ..button("")
    }];
    assert_eq!(error(&hands.act(look.seq, "press #1").unwrap()[0]), "stale_target");
    // Focusing would pull the app to the front.
    *fakes.tree.get() = vec![button("Save")];
    assert!(error(&hands.act(look.seq, "focus #1").unwrap()[0]).starts_with("background_focus"));
    assert_eq!(*fakes.acted.get(), [("Save".to_string(), AxAction::Press)]);
}

#[test]
fn a_frame_from_another_app_stops_looking_for_good() {
    let (mut hands, fakes) = hands(Mode::Background, one_app());
    let seq = hands.look().unwrap().seq;
    fakes.alive.get().insert(APP.pid, 2000); // the pid now belongs to another program
    assert!(hands.look().is_err());
    assert!(hands.act(seq, "move 5 5").unwrap_err().starts_with("stale_look"));
    fakes.alive.get().insert(APP.pid, APP.start_time);
    assert!(hands.look().is_err(), "stays stopped");
}

fn event(kind: UserEventKind, tag: i64, t: f64) -> UserEvent {
    UserEvent { kind, tag, t }
}

#[test]
fn the_user_moves_first_and_escape_twice_stops_for_good() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    say_yes(&mut hands);
    let input: Shared<Vec<Vec<UserEvent>>> = Shared::default();
    let next = input.clone();
    hands.set_user_monitor(Box::new(move || {
        let mut queue = next.get();
        if queue.is_empty() { Vec::new() } else { queue.remove(0) }
    }));

    // A click before the batch and the agent's own input do not count.
    *input.get() = vec![
        vec![event(UserEventKind::MouseDown, 0, 0.0)],
        vec![event(UserEventKind::MouseDown, EVENT_TAG, 0.1)],
    ];
    assert!(act(&mut hands, "hold shift")[0].result.is_ok());

    // A click during it does: the key goes up and the rest never runs.
    *input.get() = vec![vec![], vec![], vec![event(UserEventKind::MouseDown, 0, 1.0)]];
    let out = act(&mut hands, "move 1 1\nmove 2 2\nmove 3 3");
    assert!(out[0].result.is_ok());
    assert_eq!(error(&out[1]), "interrupted by the user");
    assert!(error(&out[2]).starts_with("not run"));
    assert_eq!(posted(&fakes).last().unwrap(), "key_up shift");

    // Esc twice during a wait: it ends at once, and nothing runs again.
    let escape = |t| event(UserEventKind::KeyDown { escape: true }, 0, t);
    *input.get() = vec![vec![], vec![], vec![escape(5.0), escape(5.4)]];
    let start = std::time::Instant::now();
    let out = act(&mut hands, "wait 10000\nmove 4 4");
    assert!(start.elapsed().as_secs() < 5);
    assert_eq!(error(&out[0]), "stopped: Esc pressed twice");
    assert!(hands.stopped() && hands.look().is_err());
}

#[test]
fn escape_twice_while_a_person_is_asked_beats_the_yes() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    let input: Shared<Vec<UserEvent>> = Shared::default();
    let (typed, next) = (input.clone(), input.clone());
    hands.set_user_monitor(Box::new(move || std::mem::take(&mut *next.get())));
    hands.on_confirm(Box::new(move |_, _| {
        // Clicking "yes" is the user's input too, and does not take over.
        typed.get().push(event(UserEventKind::MouseDown, 0, 1.0));
        true
    }));
    assert!(act(&mut hands, "click 5 5")[0].result.is_ok());
    let typed = input.clone();
    hands.on_confirm(Box::new(move |_, _| {
        for t in [2.0, 2.3] {
            typed.get().push(event(UserEventKind::KeyDown { escape: true }, 0, t));
        }
        true
    }));
    let before = posted(&fakes);
    assert_eq!(error(&act(&mut hands, "click 9 9")[0]), "stopped: Esc pressed twice");
    assert_eq!(posted(&fakes), before);
}

#[test]
fn a_takeover_while_deciding_lets_go_of_what_is_held() {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    let asked = say_yes(&mut hands);
    act(&mut hands, "hold cmd");
    let input: Shared<Vec<Vec<UserEvent>>> = Shared::default();
    let next = input.clone();
    hands.set_user_monitor(Box::new(move || next.get().pop().unwrap_or_default()));
    let seq = hands.look().unwrap().seq;
    input.get().push(vec![event(UserEventKind::MouseDown, 0, 1.0)]);
    assert_eq!(hands.decide(seq, "move 1 1").unwrap_err(), "interrupted by the user");
    assert_eq!(posted(&fakes), ["key_down cmd", "key_up cmd"]);
    // A "w" is a letter again, not Cmd+W.
    act(&mut hands, r#"type "w""#);
    assert_eq!(asked.get().last().unwrap().1, UNSCORED);
}

#[test]
fn a_session_bound_to_an_app_opens_no_other() {
    let (mut hands, _) = hands(Mode::DryRun, one_app());
    let out = act(&mut hands, "open \"notes\"\nopen \"Mail\"");
    assert_eq!(out[0].planned, ["open"]);
    assert_eq!(error(&out[1]), "off_target_app");
}

#[test]
fn nothing_stays_held_after_a_failed_post_or_at_the_end() {
    let (mut first, fakes) = hands(Mode::Drive, full_screen());
    let asked = say_yes(&mut first);
    act(&mut first, "hold cmd");
    *fakes.fail_after.get() = Some(1);
    let out = act(&mut first, "drag 10 10 50 50");
    assert!(error(&out[0]).contains("blocked part way"));
    assert!(fakes.held.get().is_empty());
    // The rules know it too: a "w" is a letter again, not Cmd+W.
    act(&mut first, r#"type "w""#);
    assert_eq!(asked.get().last().unwrap().1, UNSCORED);

    let (mut second, fakes) = hands(Mode::Drive, full_screen());
    say_yes(&mut second);
    act(&mut second, "move 10 10\nhold mouse\nmove 60 60");
    assert_eq!(fakes.held.get().names(), ["mouse_left"]);
    drop(second);
    assert_eq!(posted(&fakes)[3..], ["mouse_move 10.5 10.5", "mouse_up left"]);
}
