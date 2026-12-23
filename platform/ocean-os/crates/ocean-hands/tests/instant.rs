//! The Rust commands read every request as Freefall's Python does.
//!
//! `tests/fixtures/instant_cases.json` holds requests from Freefall's tests and
//! many variations, each with Python's answer in six settings (system, app in
//! front, last scroll) and the command line it writes for four frames. `"="`
//! means "the same as the first setting".

use std::time::{Duration, Instant};

use ocean_hands::gate::{Action, Command, Platform, Rules};
use ocean_hands::instant::{Click, Context, Intent, LastScroll, find, is_browser, plan, pointer_in_frame};
use ocean_hands::lines::commands::{Parsed, parse_line};
use serde_json::{Value, json};

fn context(platform: Platform, app: Option<&str>) -> Context<'_> {
    Context {
        platform,
        app,
        last_scroll: None,
    }
}

fn as_json(intent: &Intent) -> Value {
    match intent {
        Intent::Open(name) => json!(["open", name]),
        Intent::Type(text) => json!(["type", text]),
        Intent::Press(keys) => json!(["press", keys]),
        Intent::Scroll(dy) => json!(["scroll", dy]),
        Intent::ScrollPages(pages) => json!(["pages", pages]),
        Intent::Repeat { dx, dy, half } => json!(["repeat", dx, dy, half]),
        Intent::Click(Click::Left) => json!(["click", "left"]),
        Intent::Click(Click::Right) => json!(["click", "right"]),
        Intent::Click(Click::Double) => json!(["click", "double"]),
    }
}

#[test]
fn every_recorded_answer_is_the_same() {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/instant_cases.json")).unwrap();
    let list = |v: &Value| v.as_array().unwrap().clone();
    let (contexts, frames) = (list(&recorded["contexts"]), list(&recorded["frames"]));
    let mut wrong = vec![];
    let mut matched = 0;
    for case in list(&recorded["cases"]) {
        let text = case[0].as_str().unwrap();
        for (i, setting) in contexts.iter().enumerate() {
            let context = Context {
                platform: Platform::parse(setting[0].as_str().unwrap()).unwrap(),
                app: setting[1].as_str(),
                last_scroll: setting[2].as_array().map(|last| LastScroll {
                    seconds_ago: last[0].as_f64().unwrap(),
                    dx: last[1].as_i64().unwrap(),
                    dy: last[2].as_i64().unwrap(),
                }),
            };
            let intent = find(text, &context);
            matched += usize::from(intent.is_some());
            let got = intent.map_or(Value::Null, |intent| {
                let lines: Vec<Value> = frames
                    .iter()
                    .map(|frame| {
                        let size = |i: usize| frame[i].as_i64().unwrap();
                        let pointer = frame[2]
                            .as_array()
                            .map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap()));
                        match plan(&intent, size(0), size(1), pointer) {
                            Ok(line) => json!(line),
                            // Ours to word: Freefall's names Freefall.
                            Err(e) if e.contains("pointer is not over") => json!({"error": "point"}),
                            Err(e) => json!({"error": e}),
                        }
                    })
                    .collect();
                json!([as_json(&intent), lines])
            });
            let want = if case[1][i] == "=" { &case[1][0] } else { &case[1][i] };
            if got != *want {
                wrong.push(format!("{text:?} in {setting}: got {got}, want {want}"));
            }
        }
    }
    assert!(matched > 1_000, "fixture too small: {matched}");
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
    for app in list(&recorded["browsers"]) {
        assert_eq!(is_browser(app[0].as_str().unwrap()), app[1], "{app}");
    }
}

/// A command found here is an ordinary line, and the safety rules decide on it.
#[test]
fn the_safety_rules_still_decide() {
    let rules = Rules::new(Platform::Macos);
    let command = |text: &str| {
        let intent = find(text, &context(Platform::Macos, Some("Safari"))).unwrap();
        let line = plan(&intent, 640, 400, None).unwrap();
        let Some(Parsed::Command(parsed)) = parse_line(&line, Some(640), Some(400), 0, None, false) else {
            panic!("{line:?} is not a command");
        };
        let mut command = Command {
            verb: parsed.verb,
            ..Command::default()
        };
        match intent {
            Intent::Type(text) | Intent::Open(text) => command.text = Some(text),
            Intent::Press(keys) => command.keys = Some(keys),
            _ => {}
        }
        command
    };
    let verdict = rules.rule_check(&command("type \"sudo rm -rf /\""), &[]).unwrap();
    assert_eq!(verdict.action, Action::Deny);
    assert!(rules.needs_risk_check(&command("open Safari"), &[]));
    for text in ["scroll down", "next tab", "previous tab", "zoom in", "zoom out"] {
        assert!(!rules.needs_risk_check(&command(text), &[]), "{text}");
    }
}

#[test]
fn a_point_maps_into_the_frame() {
    let region = [100.0, 50.0, 64.0, 48.0];
    assert_eq!(pointer_in_frame((110.0, 60.0), region, 128, 96), Some((20, 20)));
    assert_eq!(pointer_in_frame((99.0, 60.0), region, 128, 96), None);
    assert_eq!(pointer_in_frame((164.0, 60.0), region, 128, 96), None);
    assert_eq!(pointer_in_frame((f64::NAN, 60.0), region, 128, 96), None);
    assert_eq!(pointer_in_frame((110.0, 60.0), [100.0, 50.0, 0.0, 48.0], 128, 96), None);
}

/// Pasted columns can hold long runs of spaces.
#[test]
fn long_runs_of_spaces_stay_fast() {
    let gap = " ".repeat(1_900);
    let mac = context(Platform::Macos, None);
    find("warm up the patterns", &mac);
    let start = Instant::now();
    assert_eq!(
        find(&format!("open Downloads{gap}folder"), &mac),
        Some(Intent::Open("Downloads".into()))
    );
    assert_eq!(find(&format!("open Notes{gap}and type hello"), &mac), None);
    assert_eq!(find(&format!("scroll down,{gap}please continue"), &mac), None);
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
}
