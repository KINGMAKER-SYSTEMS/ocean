//! Saving a task and doing it again, on the fake screen: no model is asked and
//! no real window, mouse or key is touched.

use std::time::{Duration, Instant};

use ocean_hands::core::backend::AxAction;
use ocean_hands::core::consent::Gate;
use ocean_hands::core::fakes::{FakeHandles, Shared, backends};
use ocean_hands::core::privacy::{AxNode, CaptureScope, TargetBinding};
use ocean_hands::core::safety::{UserEvent, UserEventKind};
use ocean_hands::core::{Config, Hands, Mode};
use ocean_hands::gate::Platform;
use ocean_hands::routines::{MAX_STEPS, Recording, Replayed, Routine, Step, replay};
use serde_json::json;

const APP: TargetBinding = TargetBinding {
    pid: 42,
    start_time: 1000,
};
const NOW: Duration = Duration::ZERO;
const SOON: Duration = Duration::from_secs(5);
const REQUEST: &str = "Search for Jev";

fn node(role: &str, title: &str, y: i64) -> AxNode {
    AxNode {
        role: role.into(),
        title: Some(title.into()),
        enabled: true,
        owner: Some(APP),
        rect: [40, y, 200, 40],
        ..AxNode::default()
    }
}

fn search_page() -> Vec<AxNode> {
    vec![node("field", "Search", 40), node("button", "Go", 100)]
}

struct Desk {
    hands: Hands,
    fakes: FakeHandles,
    asked: Shared<Vec<String>>,
}

fn desk(controls: Vec<AxNode>) -> Desk {
    let scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "Notes".into(),
    };
    let (b, fakes) = backends(Some(APP));
    *fakes.tree.get() = controls;
    let mut hands = Hands::new(
        Config {
            mode: Mode::Drive,
            drive_consent: true,
            ..Config::dry_run(scope, Platform::Macos)
        },
        b,
    );
    hands
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    let asked: Shared<Vec<String>> = Shared::default();
    let log = asked.clone();
    hands.on_confirm(Box::new(move |line, _| {
        log.get().push(line.into());
        true
    }));
    Desk { hands, fakes, asked }
}

/// Record `lines`, one look each, as a model would steer them.
fn record(request: &str, controls: Vec<AxNode>, lines: &[&str]) -> Option<Routine> {
    let mut d = desk(controls);
    let mut recording = Recording::new("Notes", request);
    for line in lines {
        let look = d.hands.look().unwrap();
        for done in d.hands.act(look.seq, line).unwrap() {
            assert!(done.result.is_ok(), "{done:?}");
        }
        recording.ran(&look, line);
    }
    recording.finish()
}

fn saved() -> Routine {
    record(REQUEST, search_page(), &["type #1 \"Jev\"", "press #2"]).expect("it can be saved")
}

fn acted(d: &Desk) -> Vec<(String, AxAction)> {
    d.fakes.acted.get().clone()
}

fn handoff(done: usize, why: &str) -> Replayed {
    Replayed::HandOff { done, why: why.into() }
}

#[test]
fn it_keeps_the_request_and_names_only() {
    let kept = serde_json::to_value(saved()).unwrap();
    assert_eq!(
        kept,
        json!({
            "request": REQUEST, "app": "Notes",
            "steps": [
                {"action": "type", "name": "Search", "word": 3},
                {"action": "press", "role": "button", "name": "Go"},
            ],
        })
    );
    assert_eq!(serde_json::from_value::<Routine>(kept).unwrap(), saved());
}

#[test]
fn doing_it_again_finds_the_controls_where_they_are_now_and_still_asks() {
    let mut d = desk(vec![
        node("button", "Back", 10),
        node("button", "Go", 300),
        node("field", "Search", 500),
    ]);
    assert_eq!(replay(&mut d.hands, &saved(), NOW), Replayed::Done);
    assert_eq!(
        acted(&d),
        [
            ("Search".to_string(), AxAction::Insert("Jev".into())),
            ("Go".to_string(), AxAction::Press)
        ]
    );
    assert_eq!(
        *d.asked.get(),
        ["type #3 \"Jev\"", "press #2"],
        "each step asks as before"
    );
}

#[test]
fn a_changed_screen_hands_on_what_is_left() {
    let mut d = desk(vec![node("field", "Search", 40), node("button", "Find", 100)]);
    let routine = saved();
    assert_eq!(
        replay(&mut d.hands, &routine, NOW),
        handoff(1, "its control is not there")
    );
    assert_eq!(acted(&d).len(), 1, "nothing was tried for the second step");
    let note = routine.handoff(1);
    assert!(note.contains("1 of 2 steps are already done"), "{note}");
    assert!(note.contains("\"Go\""), "{note}");
    // The model goes on on the same session.
    let look = d.hands.look().unwrap();
    assert!(d.hands.act(look.seq, "press #2").unwrap()[0].result.is_ok());
}

#[test]
fn a_control_that_is_not_the_one_for_sure_is_never_used() {
    let go = || node("button", "Go", 100);
    let field = || node("field", "Search", 40);
    let off = AxNode { enabled: false, ..go() };
    let mut dialog = node("window", "Delete everything?", 60);
    dialog.dialog = true;
    dialog.children = vec![go()];
    for (what, second) in [
        ("two", vec![go(), node("button", "Go", 200)]),
        ("off", vec![off]),
        ("in a dialog", vec![dialog]),
        ("another role", vec![node("link", "Go", 100)]),
        (
            "more than were listed",
            std::iter::once(node("button", "Go", 60))
                .chain((0..200).map(|i| node("button", &format!("Row {i}"), 100)))
                .collect(),
        ),
    ] {
        let mut d = desk(std::iter::once(field()).chain(second).collect());
        let end = replay(&mut d.hands, &saved(), NOW);
        assert!(matches!(end, Replayed::HandOff { .. }), "{what}: {end:?}");
        assert!(acted(&d).iter().all(|(name, _)| name == "Search"), "{what}");
    }
}

#[test]
fn a_field_that_turned_private_gets_nothing() {
    let search = || node("field", "Search", 40);
    let label = |label: &str| AxNode {
        label: Some(label.into()),
        ..search()
    };
    for (what, field) in [
        ("password", label("Password")),
        ("code", label("Digit 1")),
        ("spoof", label("P\u{e4}ssword")),
        ("another script", label("\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}")),
        (
            "secure",
            AxNode {
                secure: true,
                ..search()
            },
        ),
    ] {
        let mut d = desk(vec![field, node("button", "Go", 100)]);
        let end = replay(&mut d.hands, &saved(), NOW);
        assert!(matches!(end, Replayed::HandOff { done: 0, .. }), "{what}: {end:?}");
        assert!(acted(&d).is_empty(), "{what}");
    }
}

#[test]
fn it_waits_for_a_control_that_is_on_its_way() {
    let routine = saved();
    let mut d = desk(vec![node("field", "Search", 40)]);
    let tree = d.fakes.tree.clone();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        tree.get().push(node("button", "Go", 100));
    });
    assert_eq!(replay(&mut d.hands, &routine, SOON), Replayed::Done);
    late.join().unwrap();
    assert_eq!(acted(&d).len(), 2);
}

#[test]
fn a_no_stops_it_and_nobody_goes_on() {
    let mut d = desk(search_page());
    d.hands.on_confirm(Box::new(|line, _| line.starts_with("type")));
    let end = replay(&mut d.hands, &saved(), NOW);
    let Replayed::Stopped { done: 1, why } = &end else {
        panic!("{end:?}")
    };
    assert!(why.starts_with("not confirmed"), "{why}");
    assert_eq!(acted(&d).len(), 1);
}

#[test]
fn the_user_stops_it_between_two_steps() {
    // Saved first: the rules take a moment to compile, and the clock below runs.
    let routine = saved();
    // While it waits for a control.
    let mut d = desk(vec![node("field", "Search", 40)]);
    let stop = d.hands.interrupt();
    let from_outside = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stop.now();
    });
    let started = Instant::now();
    let end = replay(&mut d.hands, &routine, SOON);
    from_outside.join().unwrap();
    assert!(
        matches!(&end, Replayed::Stopped { done: 1, why } if why.starts_with("interrupted")),
        "{end:?}"
    );
    assert!(started.elapsed() < SOON);

    // At any moment the user's input is read, also just before a new look, which
    // alone would forgive it.
    let run = |interrupt_at: usize| {
        let mut d = desk(search_page());
        let stop = d.hands.interrupt();
        let reads: Shared<usize> = Shared::default();
        let count = reads.clone();
        d.hands.set_user_monitor(Box::new(move || {
            *count.get() += 1;
            if *count.get() == interrupt_at {
                stop.now();
            }
            Vec::new()
        }));
        let end = replay(&mut d.hands, &routine, NOW);
        let read = *reads.get();
        (end, acted(&d).len(), read)
    };
    let (end, steps, reads) = run(0);
    assert_eq!((end, steps), (Replayed::Done, 2));
    // The last read is right before the last step is sent.
    for at in 1..reads {
        let (end, steps, _) = run(at);
        let Replayed::Stopped { done, .. } = &end else {
            panic!("interrupted at read {at} of {reads}: {end:?}")
        };
        assert!(*done < 2 && steps <= done + 1, "read {at}: {end:?} after {steps}");
    }

    // By taking the mouse.
    let mut d = desk(search_page());
    let mut calls = 0;
    d.hands.set_user_monitor(Box::new(move || {
        calls += 1;
        let taken = |t| UserEvent {
            kind: UserEventKind::MouseDown,
            tag: 0,
            t,
        };
        if calls == 2 { vec![taken(0.0)] } else { Vec::new() }
    }));
    let end = replay(&mut d.hands, &saved(), NOW);
    assert!(matches!(end, Replayed::Stopped { done: 0, .. }), "{end:?}");
}

#[test]
fn it_only_runs_for_the_same_app_and_request() {
    let routine = saved();
    assert!(routine.is_for("Notes", "  search for   jev. "));
    assert!(!routine.is_for("Notes", "Search for Jev and delete it"));
    assert!(!routine.is_for("Mail", REQUEST));
    let mut other = serde_json::to_value(&routine).unwrap();
    other["app"] = json!("Mail");
    let mut d = desk(search_page());
    let end = replay(&mut d.hands, &serde_json::from_value(other).unwrap(), NOW);
    assert_eq!(end, handoff(0, "it was saved in another app"));
    assert_eq!(*d.fakes.grabs.get(), 0, "it did not even look");
}

#[test]
fn points_and_keys_are_never_kept() {
    let steps = |lines: &[&str]| record("Open the report", search_page(), lines).map(|r| r.steps().to_vec());
    let go = Step::Press {
        role: "button".into(),
        name: "Go".into(),
    };
    assert_eq!(
        steps(&["click 60 110"]),
        Some(vec![go.clone()]),
        "it names what was under it"
    );
    let rest = ["press cmd+a", "click 900 700", "double 60 110", "click 60 110 right"];
    for line in rest {
        assert_eq!(steps(&["press #2", line]), Some(vec![go.clone(), Step::Plan]), "{line}");
    }
    assert_eq!(steps(&["press #2", "wait 1", "move 5 5"]), Some(vec![go.clone()]));
    assert_eq!(
        steps(&["press cmd+a", "press #2"]),
        None,
        "a model would look first anyway"
    );

    // The same button in another dialog may mean something else.
    let mut dialog = node("window", "Close without saving?", 60);
    dialog.dialog = true;
    dialog.children = vec![node("button", "OK", 100)];
    let page = vec![node("button", "Go", 40), dialog];
    let kept = record("Open the report", page, &["press #1", "press #2"]).unwrap();
    assert_eq!(kept.steps(), [go, Step::Plan]);

    let routine = record("Open the report", search_page(), &["press #2", "press cmd+a"]).unwrap();
    let mut d = desk(search_page());
    assert_eq!(
        replay(&mut d.hands, &routine, SOON),
        handoff(1, "this step needs a model")
    );
}

#[test]
fn a_task_with_anything_private_is_not_saved_at_all() {
    let typed = ["type #1 \"Jev\"", "press #2"];
    assert!(record(REQUEST, search_page(), &typed).is_some());
    let private = |name: &str| vec![node("field", name, 40), node("button", "Go", 100)];
    for (why, request, controls, lines) in [
        (
            "words the user did not say",
            REQUEST,
            search_page(),
            &["type #1 \"Bob\""][..],
        ),
        (
            "an unknown place",
            REQUEST,
            search_page(),
            &["type #1 \"Jev\"", "type \"Jev\""],
        ),
        (
            "a private request",
            "Search for Jev and reset the password",
            search_page(),
            &typed,
        ),
        (
            "another script",
            "\u{43d}\u{430}\u{439}\u{434}\u{438} Jev",
            search_page(),
            &typed,
        ),
        (
            "a key",
            "Search for Jev sk-proj-abcdefghijklmnopqrstuvwxyz012345",
            search_page(),
            &typed,
        ),
        ("a private field", REQUEST, private("Search by card number"), &typed),
        ("not a search field", REQUEST, private("Message"), &typed),
        ("a number", "Search for 123456", search_page(), &["type #1 \"123456\""]),
        ("nothing done", REQUEST, search_page(), &[]),
    ] {
        assert_eq!(record(request, controls, lines), None, "{why}");
    }
    assert!(record("Go on", search_page(), &["press #2"; MAX_STEPS]).is_some());
    assert_eq!(record("Go on", search_page(), &["press #2"; MAX_STEPS + 1]), None);
}

#[test]
fn a_changed_file_cannot_ask_for_more_than_a_recording() {
    let good = serde_json::to_value(saved()).unwrap();
    let refused = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut file = good.clone();
        change(&mut file);
        serde_json::from_value::<Routine>(file).is_err()
    };
    assert!(!refused(&|_| {}));
    assert!(refused(&|f| f["steps"][0]["word"] = json!(0)));
    assert!(refused(&|f| f["steps"][0]["word"] = json!(9)));
    assert!(refused(&|f| f["steps"][0]["word"] = json!(true)));
    assert!(refused(&|f| f["steps"][0]["text"] = json!("rm")));
    assert!(refused(&|f| f["steps"][0]["name"] = json!("Password")));
    assert!(refused(&|f| f["steps"][0]["action"] = json!("open")));
    assert!(refused(&|f| f["steps"][1]["role"] = json!("window")));
    assert!(refused(&|f| f["steps"][1]["name"] = json!("Go\nclick 1 1")));
    assert!(refused(&|f| f["steps"] = json!([])));
    assert!(refused(
        &|f| f["steps"] = json!(vec![json!({"action": "plan"}); MAX_STEPS + 1])
    ));
    assert!(refused(&|f| f["request"] = json!("enter the pin")));
    assert!(refused(&|f| f["line"] = json!("press cmd+q")));
}
