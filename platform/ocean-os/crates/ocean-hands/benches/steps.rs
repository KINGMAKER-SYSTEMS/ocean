//! How long one step takes, part by part, on a pretend app.
//!
//!     cargo bench -p ocean-hands --bench steps
//!     cargo bench -p ocean-hands --bench steps -- --runs 10 \
//!         --model http://127.0.0.1:11434/v1=some-model
//!
//! The runner and the safety rules are the real ones. The app is a search
//! field, a Search button and a result label that change the moment they are
//! used, so no time here is the app's. The first table is a model that answers
//! at once: what is left is this crate's own time. Every `--model URL=NAME`
//! adds a table for an OpenAI-compatible server. It gets the list of controls
//! as text, no picture.
//!
//! A person who says yes at once stands in for the confirmations, so their
//! thinking time is not here either.

use std::process::ExitCode;

use futures::StreamExt;
use ocean_hands::clock::{Clock, Mark, percentile};
use ocean_hands::core::backend::AxAction;
use ocean_hands::core::consent::Gate;
use ocean_hands::core::fakes::{FakeHandles, backends};
use ocean_hands::core::plan::PlannedEvent;
use ocean_hands::core::privacy::{AxNode, CaptureScope, TargetBinding};
use ocean_hands::core::{Config, Hands, Look, Mode};
use ocean_hands::gate::Platform;
use ocean_hands::instant;
use ocean_protocol::providers::openai::OpenAiProvider;
use ocean_protocol::{AssistantMessageEvent, Context, Message, Model, Provider, StreamOptions};

const APP: TargetBinding = TargetBinding { pid: 1, start_time: 1 };
/// Looks per request before it counts as failed.
const TURNS: usize = 4;

const PROMPT: &str = r##"You operate an app for the user by writing short command lines. Each line runs the moment you finish it.
Reply with command lines ONLY: one per line, no prose, no numbering, no markdown.
press #N          (press a button or link; on a text field it focuses it)
type #N "text"    (focus field #N and type into it)
scroll X Y DX DY  (DY > 0 scrolls down)
done "summary"    (the whole task is complete)
Write only the next lines you are sure about (at most 6), then stop. You will get a new list of controls."##;

struct Request {
    name: &'static str,
    said: &'static str,
    /// What the model that answers at once writes.
    script: &'static str,
    /// The text of the search field before the request.
    query: &'static str,
    met: fn(&App) -> bool,
}

/// Freefall's requests. `scroll` is an instant command: no model is asked.
const REQUESTS: [Request; 3] = [
    Request {
        name: "search",
        said: "Type Jev into the search field, then press the Search button.",
        script: "type #1 \"Jev\"\npress #2\n",
        query: "",
        met: |app| app.result == "Results for Jev",
    },
    Request {
        name: "click",
        said: "Click the Search button.",
        script: "press #2\n",
        query: "Jev",
        met: |app| app.result == "Results for Jev",
    },
    Request {
        name: "scroll",
        said: "Scroll down.",
        script: "",
        query: "",
        met: |app| app.scrolled > 0,
    },
];

/// The pretend app: reads what the fakes recorded and changes like a real one.
struct App {
    fakes: FakeHandles,
    seen: (usize, usize),
    query: String,
    result: String,
    scrolled: i64,
}

impl App {
    fn new(fakes: FakeHandles, query: &str) -> App {
        let app = App {
            fakes,
            seen: (0, 0),
            query: query.into(),
            result: "No search yet".into(),
            scrolled: 0,
        };
        app.show();
        app
    }

    fn show(&self) {
        let node = |role: &str, title: &str, value: &str, rect| AxNode {
            role: role.into(),
            title: Some(title.into()),
            value: (!value.is_empty()).then(|| value.into()),
            enabled: true,
            owner: Some(APP),
            rect,
            ..AxNode::default()
        };
        *self.fakes.tree.get() = vec![
            node("field", "Search field", &self.query, [40, 120, 612, 48]),
            node("button", "Search", "", [668, 120, 132, 48]),
            node("text", "Result", &self.result, [40, 220, 400, 24]),
        ];
    }

    /// Take in what was done since the last call.
    fn react(&mut self) {
        for (name, action) in self.fakes.acted.get().iter().skip(self.seen.0) {
            match (name.as_str(), action) {
                ("Search field", AxAction::Insert(text)) => self.query += text,
                ("Search", AxAction::Press) => self.result = format!("Results for {}", self.query),
                _ => {}
            }
        }
        for (_, event) in self.fakes.posted.get().iter().skip(self.seen.1) {
            if let PlannedEvent::Scroll { dy, .. } = event {
                self.scrolled -= dy;
            }
        }
        self.seen = (self.fakes.acted.get().len(), self.fakes.posted.get().len());
        self.show();
    }
}

enum Planner {
    AtOnce,
    Server { model: Box<Model>, client: OpenAiProvider },
}

impl Planner {
    /// Give each whole line to `line` as soon as it is there, until it says stop.
    async fn ask(
        &self,
        request: &Request,
        look: &Look,
        clock: &mut Clock,
        mut line: impl FnMut(&mut Clock, &str) -> Result<bool, String>,
    ) -> Result<(), String> {
        let (model, client) = match self {
            Planner::AtOnce => {
                clock.mark(Mark::FirstToken);
                for text in request.script.lines() {
                    if !line(clock, text)? {
                        break;
                    }
                }
                return Ok(());
            }
            Planner::Server { model, client } => (model, client),
        };
        let controls = look.elements.as_ref().ok_or("no controls")?.lines("pixels", 50);
        let context = Context {
            system_prompt: Some(PROMPT.into()),
            messages: vec![Message::user_text(format!(
                "Task: {}\nControls:\n{}",
                request.said,
                controls.join("\n")
            ))],
            ..Context::default()
        };
        let options = StreamOptions {
            temperature: Some(0.0),
            max_tokens: Some(1024),
            ..StreamOptions::default()
        };
        let mut stream = client
            .stream(model, &context, &options)
            .await
            .map_err(|e| e.to_string())?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event.map_err(|e| e.to_string())? {
                AssistantMessageEvent::TextDelta { delta, .. } => {
                    clock.mark(Mark::FirstToken);
                    text += &delta;
                    while let Some((first, rest)) = text.split_once('\n') {
                        let (first, rest) = (first.to_string(), rest.to_string());
                        if !line(clock, &first)? {
                            return Ok(());
                        }
                        text = rest;
                    }
                }
                AssistantMessageEvent::Error { error, .. } => {
                    return Err(error.error_message.unwrap_or_else(|| "the model failed".into()));
                }
                _ => {}
            }
        }
        line(clock, &text).map(|_| ())
    }
}

struct Run {
    clock: Clock,
    steps: usize,
    failed: Option<String>,
}

async fn run(request: &Request, planner: &Planner) -> Run {
    let scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "Fixture".into(),
    };
    let (backends, fakes) = backends(Some(APP));
    let mut hands = Hands::new(
        Config {
            mode: Mode::Background,
            ..Config::dry_run(scope, Platform::Macos)
        },
        backends,
    );
    hands.on_confirm(Box::new(|_, _| true));
    let mut yes = Gate::new(None, Box::new(|_| Some(true)));
    hands.allow_looking(&mut yes, &[]).expect("the person said yes");
    let mut app = App::new(fakes, request.query);
    let mut steps = 0;
    let mut clock = Clock::start();
    let met = steer(request, planner, &mut hands, &mut app, &mut clock, &mut steps).await;
    let failed = match met {
        Ok(true) => None,
        Ok(false) => Some("the result never showed".into()),
        Err(why) => Some(why),
    };
    Run { clock, steps, failed }
}

/// Look, ask, act line by line, and look again, until the result shows.
async fn steer(
    request: &Request,
    planner: &Planner,
    hands: &mut Hands,
    app: &mut App,
    clock: &mut Clock,
    steps: &mut usize,
) -> Result<bool, String> {
    let mut look = hands.look()?;
    clock.mark(Mark::Looked);
    let context = instant::Context {
        platform: Platform::Macos,
        app: Some("Fixture"),
        last_scroll: None,
    };
    let known = instant::find(request.said, &context);
    for _ in 0..TURNS {
        let mut act = |clock: &mut Clock, line: &str| -> Result<bool, String> {
            let line = line.trim();
            if line.is_empty() {
                return Ok(true);
            }
            clock.mark(Mark::FirstLine);
            if line.starts_with("done") {
                return Ok(false);
            }
            hands.decide(look.seq, line)?;
            clock.mark(Mark::Checked);
            for done in hands.act(look.seq, line)? {
                done.result.map_err(|why| format!("{line}: {why}"))?;
                clock.mark(Mark::Acted);
                *steps += 1;
            }
            app.react();
            Ok(!(request.met)(app))
        };
        match &known {
            Some(intent) => {
                let (w, h) = (i64::from(look.frame.width), i64::from(look.frame.height));
                act(clock, &instant::plan(intent, w, h, None)?)?;
            }
            None => planner.ask(request, &look, clock, act).await?,
        }
        look = hands.look()?;
        if (request.met)(app) {
            clock.mark(Mark::Verified);
            return Ok(true);
        }
    }
    Ok(false)
}

fn table(name: &str, asks: bool, runs: &[(&Request, Vec<Run>)]) -> String {
    let mut out = format!("\n## {name}\n\n| request |");
    for (_, label) in Mark::ALL {
        out += &format!(" {label} p50 / p95 |");
    }
    out += " steps per minute | worked |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|\n";
    for (request, runs) in runs {
        // A failed run stopped early: its times would make the table look fast.
        let good: Vec<&Run> = runs.iter().filter(|r| r.failed.is_none()).collect();
        out += &format!("| {} |", request.name);
        for (mark, _) in Mark::ALL {
            let ms: Vec<f64> = good.iter().filter_map(|r| r.clock.ms(mark)).collect();
            out += &match (percentile(&ms, 0.5), percentile(&ms, 0.95)) {
                (Some(half), Some(most)) => format!(" {half:.2} / {most:.2} |"),
                _ => " - |".into(),
            };
        }
        let total: f64 = good.iter().filter_map(|r| r.clock.ms(Mark::Verified)).sum();
        let steps: usize = good.iter().map(|r| r.steps).sum();
        // Without a model to wait for, a rate would only count this crate's code.
        out += &match good.iter().all(|r| r.clock.ms(Mark::FirstToken).is_none()) || !asks {
            true => " - |".into(),
            false => format!(" {:.0} |", steps as f64 * 60_000.0 / total),
        };
        out += &format!(" {}/{} |\n", good.len(), runs.len());
    }
    out
}

fn options() -> Result<(usize, Vec<(String, Planner)>), String> {
    let mut runs = 30;
    let mut planners = vec![("answers at once".to_string(), Planner::AtOnce)];
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            // What `cargo bench` itself adds.
            "--bench" => {}
            "--runs" => {
                runs = value()?.parse().map_err(|_| "--runs needs a number")?;
                if runs == 0 {
                    return Err("--runs needs at least 1".into());
                }
            }
            "--model" => {
                let value = value()?;
                let (url, name) = value.split_once('=').ok_or("--model needs URL=NAME")?;
                let model = Model {
                    id: name.into(),
                    name: name.into(),
                    api: "openai-completions".into(),
                    provider: "llama-cpp".into(),
                    base_url: url.into(),
                    supports_images: false,
                    ..Model::anthropic_claude_sonnet_4_6()
                };
                let server = Planner::Server {
                    model: Box::new(model),
                    client: OpenAiProvider::new(),
                };
                planners.push((name.into(), server));
            }
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    Ok((runs, planners))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let (count, planners) = match options() {
        Ok(options) => options,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::from(2);
        }
    };
    // The rules are compiled the first time they are used, once per process.
    let first = run(&REQUESTS[0], &Planner::AtOnce).await;
    println!(
        "{count} runs per request, milliseconds from the request (the first step ever took {:.0} ms)",
        first.clock.ms(Mark::Verified).unwrap_or(f64::NAN)
    );
    let mut all_worked = true;
    for (name, planner) in &planners {
        let mut rows = Vec::new();
        for request in &REQUESTS {
            let mut runs = Vec::new();
            for i in 1..=count {
                let one = run(request, planner).await;
                if let Some(why) = &one.failed {
                    eprintln!("{name} {} run {i} failed: {why}", request.name);
                    all_worked = false;
                }
                runs.push(one);
            }
            rows.push((request, runs));
        }
        println!("{}", table(name, matches!(planner, Planner::Server { .. }), &rows));
    }
    if all_worked {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
