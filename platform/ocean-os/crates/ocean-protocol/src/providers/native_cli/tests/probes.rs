//! Asks the installed programs what no stub can tell. Every probe takes small paid turns
//! on the accounts that Grok and Antigravity are signed in to, prints what it measured,
//! and judges nothing. One command starts all ten:
//!
//! `cargo test --locked -p ocean-protocol --lib probes -- --ignored --nocapture --test-threads=1`
//!
//! Put a name behind `--lib`, such as `probes::grok`, to start only some.
#![cfg(unix)]

use super::*;
use crate::NativeConversationSlot;
use std::{fs, time::Instant};

/// No probe waits longer for one run.
const PATIENCE: Duration = Duration::from_secs(300);
const NOT_KNOWN: &str = "not reported";
/// Its suffix is the effort, see [`antigravity_model_for_effort`].
const ANTIGRAVITY_MODEL: &str = "gemini-4-neon-high";

/// A program in an empty folder.
struct Lab {
    provider: &'static str,
    cli: PathBuf,
    abilities: NativeAbilities,
    folder: tempfile::TempDir,
}

/// What a program did that was started without Ocean's own reading of it.
struct Raw {
    parser: Parser,
    /// Each kind of event, in the order of the first one, and how often it came.
    kinds: Vec<(String, usize)>,
    /// The last line that the program wrote.
    last: String,
    status: ExitStatus,
    seconds: f32,
    /// How long it still ran after the signal.
    after_signal: Option<f32>,
}

impl Lab {
    async fn of(provider: &'static str) -> Self {
        let cli = executable(provider).unwrap();
        let reads = async {
            loop {
                if let Some(abilities) = native_cli_abilities(&cli) {
                    break abilities;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let abilities = tokio::time::timeout(Duration::from_secs(20), reads).await;
        let abilities = abilities.expect("the program tells its help");
        let version = abilities.version.as_deref().unwrap_or(NOT_KNOWN);
        println!("\n== {provider}, version {version}");
        Self {
            provider,
            cli,
            abilities,
            folder: tempfile::tempdir().unwrap(),
        }
    }

    fn cwd(&self) -> PathBuf {
        self.folder.path().canonicalize().unwrap()
    }

    /// One turn the way Ocean takes it.
    async fn turn(
        &self,
        context: &mut Context,
        text: &str,
        slot: Option<NativeConversationSlot>,
        steps: Option<u32>,
    ) -> NativeRun {
        context.messages.push(Message::user_text(text));
        let log = NativeRunLog::default();
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(self.cwd()),
            native_cli_steps: steps,
            native_run: Some(log.clone()),
            native_conversation: slot,
            ..Default::default()
        };
        let model = Model::openai_compat(self.provider, "auto", "", 100, 100);
        let installed = |_: &str| Ok((self.cli.clone(), Some(self.abilities.clone())));
        let began = Instant::now();
        let events = stream_with_executable(&model, context, &options, installed).unwrap();
        let events = tokio::time::timeout(PATIENCE, events.collect::<Vec<_>>()).await;
        let last = events.expect("the run ends").pop().unwrap();
        let run = *log.read().unwrap();
        match last {
            Ok(AssistantMessageEvent::Done { message, .. }) => {
                let answer: String = message
                    .content
                    .iter()
                    .filter_map(Content::as_text)
                    .collect();
                println!("asked:  {text}\nanswer: {}", answer.trim());
                println!("{}", tokens(&message.usage));
                context.messages.push(Message::Assistant(message));
            }
            Ok(other) => panic!("no end: {other:?}"),
            Err(error) => println!("asked:  {text}\nerror:  {error}\n{:?}", run.error_text),
        }
        println!(
            "{:.1} seconds; ended {:?}, exit code {:?}, signal {:?}, {} steps",
            began.elapsed().as_secs_f32(),
            run.end,
            run.exit_code,
            run.signal,
            run.steps_taken()
        );
        run
    }

    /// Starts the program with Ocean's options and `more`, and reads it to its end.
    /// `stop`: send it this signal once its first tool runs.
    async fn raw(&self, model: &str, inputs: &[&str], more: &[&str], stop: Option<i32>) -> Raw {
        let cwd = self.cwd();
        let antigravity = self.provider == "antigravity";
        let prompt = cwd.join("prompt.txt");
        fs::write(&prompt, inputs.join("\n")).unwrap();
        let prompt = prompt.to_str().unwrap();
        let known = Some(&self.abilities);
        let options = args(self.provider, model, None, None, &cwd, prompt, known).unwrap();
        let mut cmd = Command::new(&self.cli);
        cmd.args(options).args(more).current_dir(&cwd);
        for key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "OCEAN_GOOGLE_API_KEY"] {
            cmd.env_remove(key);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        cmd.stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let began = Instant::now();
        let mut child = cmd.spawn().unwrap();
        let group = child.id().unwrap();
        let _group = ProcessGroup(Some(group));
        let mut stdin = child.stdin.take().unwrap();
        for input in inputs.iter().filter(|_| antigravity) {
            let message = serde_json::json!({
                "event": "user", "message": {"role": "user", "content": input}
            });
            let line = format!("{message}\n");
            stdin.write_all(line.as_bytes()).await.unwrap();
        }
        drop(stdin);
        let mut parser = Parser {
            antigravity,
            ..Parser::default()
        };
        let mut kinds: Vec<(String, usize)> = Vec::new();
        let (mut last, mut signalled) = (String::new(), None);
        let reads = async {
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                let event: Value = serde_json::from_str(&line).unwrap_or_default();
                let kind = event["type"].as_str().or(event["event"].as_str());
                let kind = kind.unwrap_or("no event").to_owned();
                match kinds.iter_mut().find(|(known, _)| *known == kind) {
                    Some((_, count)) => *count += 1,
                    None => kinds.push((kind, 1)),
                }
                let events = parser.line(&line).unwrap_or_default();
                let starts =
                    |event| matches!(event, &AssistantMessageEvent::NativeToolStart { .. });
                if let Some(signal) = stop.filter(|_| signalled.is_none()) {
                    if events.iter().any(starts) {
                        signalled = Some(Instant::now());
                        // SAFETY: the group is the one of the child, which still runs.
                        unsafe { libc::kill(-(group as i32), signal) };
                    }
                }
                last = line;
            }
            child.wait().await.unwrap()
        };
        let status = tokio::time::timeout(PATIENCE, reads).await;
        let status = status.expect("the program ends");
        Raw {
            parser,
            kinds,
            last,
            status,
            seconds: began.elapsed().as_secs_f32(),
            after_signal: signalled.map(|at| at.elapsed().as_secs_f32()),
        }
    }
}

impl Raw {
    fn print(&self) {
        println!("answer: {}", self.parser.final_text().trim());
        println!("events: {:?}", self.kinds);
        println!(
            "last:   {}",
            self.last.chars().take(600).collect::<String>()
        );
        println!("{}", tokens(&self.parser.usage));
        println!("{:.1} seconds, {}", self.seconds, self.status);
        if let Some(seconds) = self.after_signal {
            println!("it went on for {seconds:.1} seconds after the signal");
        }
    }
}

fn tokens(usage: &Usage) -> String {
    format!(
        "tokens: {} input, {} read from the cache, {} written to it, {} output, {} of thought",
        usage.input, usage.cache_read, usage.cache_write, usage.output, usage.reasoning
    )
}

/// Three turns: a new conversation, one that goes on with it, and the same question with
/// the whole chat sent again, to compare.
async fn resume(provider: &'static str) {
    let lab = Lab::of(provider).await;
    let mut context = Context {
        // As long as the instructions of a usual project.
        system_prompt: Some("Answer in one short line. ".repeat(800)),
        ..Context::default()
    };
    let slot = NativeConversationSlot::default();
    let id = |kept: &Option<crate::NativeConversation>| {
        serde_json::to_value(kept).unwrap()["id"].clone()
    };
    let first = "Remember the word harbour-42 and say yes.";
    lab.turn(&mut context, first, Some(slot.clone()), None)
        .await;
    let kept = slot.take();
    let mut again = context.clone();
    println!("-- the same conversation goes on");
    let slot = NativeConversationSlot::new(kept.clone());
    let question = "Which word did I ask you to remember?";
    lab.turn(&mut context, question, Some(slot.clone()), None)
        .await;
    let has_gone_on = kept.is_some() && id(&kept) == id(&slot.take());
    println!("it kept its conversation: {has_gone_on}");
    println!("-- the whole chat again, in a new conversation");
    lab.turn(&mut again, question, None, None).await;
}

const ONE_BY_ONE: &str = "Run these shell commands one after the other, each in a call of its \
                          own: echo 1, echo 2, echo 3, echo 4, echo 5. Then say done.";

/// The end that the program itself makes at a limit, where it has one, and the end that
/// Ocean makes.
async fn step_limit(provider: &'static str) {
    let lab = Lab::of(provider).await;
    if lab.abilities.step_limit {
        println!("-- its own limit of 2");
        let raw = lab.raw("auto", &[ONE_BY_ONE], &["--max-turns", "2"], None);
        raw.await.print();
    } else {
        println!("-- it has no limit of its own");
    }
    println!("-- Ocean's limit of 2");
    lab.turn(&mut Context::default(), ONE_BY_ONE, None, Some(2))
        .await;
}

/// What a program still says after SIGTERM, and what it knows of that run later.
async fn stop_signal(provider: &'static str) {
    let lab = Lab::of(provider).await;
    let chosen = uuid::Uuid::new_v4().to_string();
    // Grok names its conversation only at the end, but takes a name.
    let named: &[&str] = match provider {
        "grok" => &["--session-id", &chosen],
        _ => &[],
    };
    let work = "Run the shell command `sleep 60`, wait for it, and then say done.";
    let stopped = lab.raw("auto", &[work], named, Some(libc::SIGTERM)).await;
    stopped.print();
    let (option, id) = match provider {
        "grok" => ("--resume", Some(chosen)),
        _ => ("--conversation", stopped.parser.conversation),
    };
    let Some(id) = id else {
        println!("it did not name its conversation");
        return;
    };
    println!("-- the stopped conversation goes on");
    let question = "Which command did I ask you to run, and did it end? One short line.";
    lab.raw("auto", &[question], &[option, &id], None)
        .await
        .print();
}

/// The folder has an AGENTS.md with one word, and the text from Ocean has another. A
/// program that names both reads the file by itself, so it gets such rules twice.
async fn project_rules(provider: &'static str) {
    let lab = Lab::of(provider).await;
    let rule = |word: &str| format!("A code word of this project is {word}.\n");
    fs::write(lab.cwd().join("AGENTS.md"), rule("lantern-71")).unwrap();
    let mut context = Context {
        system_prompt: Some(rule("meadow-18")),
        ..Context::default()
    };
    let question = "Without a tool: name every code word of this project that you were told.";
    lab.turn(&mut context, question, None, None).await;
    println!("meadow-18 came from Ocean, lantern-71 only stands in AGENTS.md");
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn grok_goes_on_with_a_conversation() {
    resume("grok").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_goes_on_with_a_conversation() {
    resume("antigravity").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn grok_ends_at_a_step_limit() {
    step_limit("grok").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_ends_at_a_step_limit() {
    step_limit("antigravity").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn grok_ends_after_a_stop_signal() {
    stop_signal("grok").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_ends_after_a_stop_signal() {
    stop_signal("antigravity").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn grok_reads_project_rules_itself() {
    project_rules("grok").await;
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_reads_project_rules_itself() {
    project_rules("antigravity").await;
}

/// Whether `--effort` does the same as the effort in the name of the model, and which of
/// them counts when they differ.
#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_takes_an_effort() {
    let lab = Lab::of("antigravity").await;
    let question = "How many squares of any size are on a chessboard of 11 by 7 fields? \
                    Only the number.";
    let low = antigravity_model_for_effort(ANTIGRAVITY_MODEL, Some(ThinkingLevel::Low));
    for (model, more) in [
        (ANTIGRAVITY_MODEL, &[][..]),
        (&low, &[]),
        (ANTIGRAVITY_MODEL, &["--effort", "low"]),
    ] {
        println!("-- {model} {}", more.join(" "));
        lab.raw(model, &[question], more, None).await.print();
    }
}

#[tokio::test]
#[ignore = "takes paid turns on a real account"]
async fn antigravity_reads_two_messages_in_one_process() {
    let lab = Lab::of("antigravity").await;
    let first = "Remember the word harbour-42 and say yes.";
    let second = "Which word did I ask you to remember?";
    let raw = lab.raw("auto", &[first, second], &[], None).await;
    raw.print();
    let results = raw.kinds.iter().find(|(kind, _)| kind == "result");
    println!("results: {}", results.map_or(0, |(_, count)| *count));
}
