//! What a native CLI did in one run, saved with its answer.
//!
//! Such a program runs its own tools, so the chat holds no calls and no results of
//! them. [`NativeRunLog`] writes the steps down while it works. Who holds the log has
//! the record also after the run was cut off in the middle.
//!
//! People see the steps as they were live. A model reads [`NativeRun::told`] and
//! nothing else: exit code and error text are for people.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use futures::StreamExt;
use ocean_core::redact::{redact, redact_provider_text, MARK};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Error, Message,
    Result,
};

/// How many steps a record keeps, the newest ones.
const STEPS: usize = 200;
const ARGUMENT_CHARS: usize = 200;
const ERROR_CHARS: usize = 2_000;
const UNKNOWN_EVENTS: usize = 20;
/// What a model reads of a run, at most.
const TOLD_LINES: usize = 40;
const TOLD_BYTES: usize = 8_000;
/// Room for the note that several steps look the same.
const NOTE_BYTES: usize = 40;

/// Names of arguments, in lower case and without `_`. The first that a call has says
/// what the call is about.
const COMMANDS: &[&str] = &["command", "commandline", "cmd"];
const QUERIES: &[&str] = &["pattern", "query"];
const FILES: &[&str] = &[
    "filepath",
    "targetfile",
    "absolutepath",
    "path",
    "notebookpath",
    "targetdirectory",
];
/// Parts of the names of tools that change the file they are called with.
const CHANGES: &[&str] = &[
    "write", "edit", "replace", "patch", "create", "delete", "remove", "rename", "move",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeRun {
    /// What the program says to `--version`, when Ocean had read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The effort it was started with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub end: NativeRunEnd,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    pub steps: Vec<NativeStep>,
    /// How many steps came before `steps`.
    pub earlier_steps: usize,
    /// How many of all steps called a helper of the program.
    pub helpers: usize,
    /// Names of the events that Ocean does not know.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unknown_events: BTreeSet<String>,
    /// How many older messages of the chat the program got only in part.
    pub shortened_messages: usize,
    /// How many it did not get at all.
    pub removed_messages: usize,
    /// Even without those, the text was longer than the program reads at once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub too_long: bool,
    /// What a failed program said about it, without keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeRunEnd {
    /// The program said that it was done.
    Finished,
    /// It ended well after an answer, but never said that it was done.
    NoClosingEvent,
    /// Its model reached the output limit in the middle of the answer.
    CutOff,
    /// It used up the steps that the turn may take.
    MaxTurns,
    Failed,
    /// Nothing says how it ended, because Ocean stopped it before that.
    #[default]
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeStep {
    pub tool: String,
    /// The one argument that says what the step is about, on one line, cut and without
    /// keys.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub arguments: Map<String, Value>,
    pub state: NativeStepState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeStepState {
    Ok,
    Error,
    Unfinished,
}

/// A record that this version cannot read costs the record, not the chat.
pub(crate) fn if_readable<'de, D: Deserializer<'de>>(
    from: D,
) -> std::result::Result<Option<Box<NativeRun>>, D::Error> {
    let run = Option::<Value>::deserialize(from)?;
    Ok(run.and_then(|run| serde_json::from_value(run).ok()))
}

impl NativeRun {
    /// One line for each file that the run changed and each command that it ran, for the
    /// models that read the chat later. `None` when it did neither.
    pub fn told(&self) -> Option<String> {
        let mut told: HashMap<&str, (Option<usize>, usize)> = HashMap::new();
        let mut lines = Vec::new();
        let mut bytes = 0;
        let mut is_full = false;
        let mut earlier = self.earlier_steps;
        for (about, step) in self.steps.iter().rev().filter_map(NativeStep::effect) {
            // Different ones can look the same once a part is hidden or cut off.
            let is_whole = !about.contains(MARK) && about.chars().count() < ARGUMENT_CHARS;
            // The newest state of a file or a command is the one that counts.
            if let Some((line, steps)) = told.get_mut(about) {
                if !is_whole {
                    *steps += 1;
                    earlier += usize::from(line.is_none());
                }
                continue;
            }
            let line = format!("- {}: {about}{}", step.tool, step.state.told());
            bytes += line.len() + 1 + if is_whole { 0 } else { NOTE_BYTES };
            is_full |= lines.len() == TOLD_LINES || bytes > TOLD_BYTES;
            told.insert(about, ((!is_full).then_some(lines.len()), 1));
            if is_full {
                earlier += 1;
            } else {
                lines.push(line);
            }
        }
        for (line, steps) in told.into_values() {
            if let Some(line) = line.filter(|_| steps > 1) {
                let _ = write!(lines[line], " (the newest of {steps} that look the same)");
            }
        }
        if lines.is_empty() {
            return None;
        }
        lines.reverse();
        let earlier = match earlier {
            0 => String::new(),
            1 => "1 earlier step is not listed.\n".into(),
            count => format!("{count} earlier steps are not listed.\n"),
        };
        Some(format!(
            "[Ocean's list of the files that this run changed and the commands that it ran, \
             oldest first:\n{earlier}{}]",
            lines.join("\n")
        ))
    }

    /// What `program` did not get of the chat, in one line for people.
    pub fn left_out(&self, program: &str) -> Option<String> {
        let mut parts = Vec::new();
        for (count, what, happened) in [
            (self.removed_messages, "older message", "left out"),
            (self.shortened_messages, "older tool result", "shortened"),
        ] {
            let plural = if count == 1 { "" } else { "s" };
            parts.extend((count > 0).then(|| format!("{count} {what}{plural} {happened}")));
        }
        let mut lines = Vec::new();
        if !parts.is_empty() {
            let parts = parts.join(" and ");
            lines.push(format!(
                "{parts}: this chat is longer than {program} reads at once"
            ));
        }
        if self.too_long {
            lines.push(format!(
                "The newest message and its instructions alone are too long for {program}, \
                 which may cut them"
            ));
        }
        (!lines.is_empty()).then(|| lines.join(". "))
    }

    /// How many steps the run took: every tool that it started, and its answer.
    pub fn steps_taken(&self) -> u32 {
        use NativeRunEnd::{CutOff, Finished, NoClosingEvent};
        let answered = matches!(self.end, Finished | NoClosingEvent | CutOff);
        let steps = self.started() + usize::from(answered);
        // A program can also stop at a limit before its first tool.
        u32::try_from(steps).unwrap_or(u32::MAX).max(1)
    }

    fn started(&self) -> usize {
        self.earlier_steps + self.steps.len()
    }

    fn step_mut(&mut self, number: usize) -> Option<&mut NativeStep> {
        self.steps.get_mut(number.checked_sub(self.earlier_steps)?)
    }

    fn begin_step(&mut self, tool: &str, arguments: &Value) -> usize {
        self.helpers += usize::from(calls_helper(tool));
        self.steps.push(NativeStep {
            tool: tool.to_owned(),
            arguments: main_argument(arguments).into_iter().collect(),
            state: NativeStepState::Unfinished,
            ms: None,
        });
        if self.steps.len() > STEPS {
            self.steps.remove(0);
            self.earlier_steps += 1;
        }
        self.started() - 1
    }
}

impl NativeStep {
    /// What the step changed or ran.
    fn effect(&self) -> Option<(&str, &Self)> {
        let (name, about) = self.arguments.iter().next()?;
        let name = plain(name);
        let tool = self.tool.to_ascii_lowercase();
        let changes = || CHANGES.iter().any(|change| tool.contains(change));
        let counts = COMMANDS.contains(&&*name) || FILES.contains(&&*name) && changes();
        Some((about.as_str().filter(|_| counts)?, self))
    }
}

impl NativeStepState {
    fn told(self) -> &'static str {
        match self {
            Self::Ok => "",
            Self::Error => " (failed)",
            Self::Unfinished => " (did not finish)",
        }
    }
}

/// Puts what native runs did into their answers, as a model reads it. The records
/// themselves go to no provider.
pub fn tell_models(messages: &mut [Message]) {
    for message in messages {
        if let Message::Assistant(answer) = message {
            tell_model(answer);
        }
    }
}

pub fn tell_model(answer: &mut AssistantMessage) {
    let Some(told) = answer.native_run.take().and_then(|run| run.told()) else {
        return;
    };
    match answer.content.last_mut() {
        Some(Content::Text { text }) if !text.is_empty() => {
            text.push_str("\n\n");
            text.push_str(&told);
        }
        _ => answer.content.push(Content::text(told)),
    }
}

/// The record of the run under way, or of the last one.
#[derive(Debug, Clone, Default)]
pub struct NativeRunLog(Arc<Mutex<Option<Running>>>);

#[derive(Debug, Default)]
struct Running {
    run: NativeRun,
    /// By the program's id: which step it is, and since when.
    open: HashMap<String, (usize, Instant)>,
}

impl NativeRunLog {
    fn lock(&self) -> MutexGuard<'_, Option<Running>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self, run: NativeRun) {
        *self.lock() = Some(Running {
            run,
            open: HashMap::new(),
        });
    }

    pub fn update(&self, change: impl FnOnce(&mut NativeRun)) {
        if let Some(running) = &mut *self.lock() {
            change(&mut running.run);
        }
    }

    pub fn read(&self) -> Option<Box<NativeRun>> {
        Some(Box::new(self.lock().as_ref()?.run.clone()))
    }

    /// Whether the run has used up `limit` steps: so many tools have ended, or one more has
    /// started beside those that still run.
    pub(crate) fn has_used(&self, limit: u32) -> bool {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        self.lock().as_ref().is_some_and(|Running { run, open }| {
            let started = run.started();
            started > limit || started == limit && open.is_empty()
        })
    }

    /// Drop the record once one of `rows` holds it. Another run may have begun by then,
    /// and its record stays.
    pub fn forget_saved(&self, rows: &[Message]) {
        let mut running = self.lock();
        let is_saved = running.as_ref().is_some_and(|running| {
            rows.iter().any(|row| {
                matches!(row, Message::Assistant(answer)
                    if answer.native_run.as_deref() == Some(&running.run))
            })
        });
        if is_saved {
            *running = None;
        }
    }

    /// `events`, whose steps and failure the record gets.
    pub fn watch(self, events: AssistantMessageEventStream) -> AssistantMessageEventStream {
        Box::pin(events.inspect(move |event| self.saw(event)))
    }

    fn saw(&self, event: &Result<AssistantMessageEvent>) {
        let mut running = self.lock();
        let Some(Running { run, open }) = &mut *running else {
            return;
        };
        match event {
            Ok(AssistantMessageEvent::NativeToolStart {
                id,
                name,
                arguments,
            }) if !open.contains_key(id) => {
                let step = run.begin_step(name, arguments);
                open.insert(id.clone(), (step, Instant::now()));
            }
            Ok(AssistantMessageEvent::NativeToolEnd { id, is_error, .. }) => {
                let Some((step, since)) = open.remove(id) else {
                    return;
                };
                if let Some(step) = run.step_mut(step) {
                    step.ms = since.elapsed().as_millis().try_into().ok();
                    step.state = match is_error {
                        true => NativeStepState::Error,
                        false => NativeStepState::Ok,
                    };
                }
            }
            Ok(_) | Err(Error::Cancelled) => {}
            Err(_) => run.end = NativeRunEnd::Failed,
        }
    }
}

/// The names of unknown events as a record keeps them.
pub(crate) fn some_of(names: &BTreeSet<String>) -> BTreeSet<String> {
    names.iter().take(UNKNOWN_EVENTS).cloned().collect()
}

/// What a failed program said, for the person who started it.
pub(crate) fn error_text(said: &[&str]) -> Option<String> {
    let said: Vec<_> = said.iter().map(|text| text.trim()).collect();
    let text = said.join("\n");
    let shown = |c: &char| !c.is_control() || *c == '\n';
    let text = redact_provider_text(&text.chars().filter(shown).collect::<String>(), &[]);
    let text: String = text.trim().chars().take(ERROR_CHARS).collect();
    Some(text).filter(|text| !text.is_empty())
}

fn main_argument(arguments: &Value) -> Option<(String, Value)> {
    let given: Vec<(&String, String)> = arguments
        .as_object()?
        .iter()
        .filter_map(|(name, value)| Some((name, words(value)?)))
        .collect();
    let known = [COMMANDS, QUERIES, FILES].concat();
    let (name, value) = known
        .iter()
        .find_map(|known| given.iter().find(|(name, _)| plain(name) == *known))
        .or(given.first())?;
    // A key that is cut in two would not be found any more. In a path, a long part that
    // looks random is the name of a folder, and without it nobody knows which file it is.
    let value = match FILES.contains(&&*plain(name)) {
        true => redact(value, &[]),
        false => redact_provider_text(value, &[]),
    };
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = line.chars().take(ARGUMENT_CHARS).collect();
    Some((name.to_string(), line.into()))
}

/// The text of an argument, also of a command that is a list of words.
fn words(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Array(words) => {
            let words: Option<Vec<_>> = words.iter().map(Value::as_str).collect();
            words?.join(" ")
        }
        _ => return None,
    };
    Some(text).filter(|text| !text.trim().is_empty())
}

fn plain(name: &str) -> String {
    name.replace('_', "").to_ascii_lowercase()
}

fn calls_helper(tool: &str) -> bool {
    let tool = plain(tool);
    tool.contains("subagent") || matches!(&*tool, "task" | "tasktoolcall")
}

#[cfg(test)]
mod tests;
