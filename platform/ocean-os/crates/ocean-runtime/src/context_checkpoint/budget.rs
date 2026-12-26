//! Limits what a long session sends. The oldest messages are hidden in one
//! recorded step, when a turn starts or goes on with another model, and a step
//! makes room for many turns:
//! each one changes the start of the request, and so costs the provider's cache
//! of it.

use super::{summary_of_deleted_rows, ContextHistory, ProjectedHistory};
use crate::agent_loop::{estimate_for, prompt_and_tools_estimate, prompt_room};
use crate::types::AgentConfig;
use ocean_protocol::{Message, Model};

/// A smaller window is served by blanking old tool output instead.
const MIN_WINDOW: u32 = 64_000;
const MAX_BUDGET: usize = 300_000;
/// The most provider tokens that one estimated token is taken for.
const MAX_DENSITY: f64 = 3.0;

/// How many tokens a turn may start with before older messages are hidden, or
/// `None` when nothing is hidden for this model. A native CLI limits its own
/// prompt.
pub fn context_budget(model: &Model) -> Option<usize> {
    if model.api == "native-cli" || model.context_window < MIN_WINDOW {
        return None;
    }
    let input = model.context_window.saturating_sub(model.max_tokens) as usize;
    let price_step = model.long_prompt_price_step().unwrap_or(u32::MAX) as usize;
    Some((input / 4 * 3).min(MAX_BUDGET).min(price_step / 10 * 9))
}

/// What one step did, in counts.
#[derive(Debug)]
pub struct HideStep {
    pub hidden_messages: usize,
    pub tokens_before: usize,
    pub budget: usize,
}

impl ContextHistory {
    /// Hide the oldest messages of a session that is over the budget of its
    /// model, down to a third of that budget. `sent` holds the `saved` rows as
    /// this model is sent them, and `is_request` tells what a person wrote. The
    /// rows from `turn_start` on are the turn's own: there are some when it goes
    /// on with another model, which gets the newest round and every request of the
    /// turn. A checkpoint that is hidden here is not open any more.
    pub fn hide_oldest(
        &mut self,
        saved: &[Message],
        turn_start: usize,
        sent: &[Message],
        config: &AgentConfig,
        is_request: impl Fn(&Message) -> bool,
    ) -> Option<HideStep> {
        let model = &config.model;
        let budget = context_budget(model)?;
        let view = self.project_with(sent, |index| sent[index].clone());
        let costs: Vec<_> = view
            .messages
            .iter()
            .map(|message| estimate_for(message, model))
            .collect();
        let fixed = prompt_and_tools_estimate(config);
        let estimated = costs.iter().sum::<usize>();
        let tokens_before = self
            .measured_tokens(&view, &costs)
            .unwrap_or(fixed + estimated);
        // The request trim goes by the estimate alone, which runs high on
        // pictures. What it would drop without a word is hidden here instead.
        let trimmed = fixed + estimated > prompt_room(model.context_window, model.max_tokens);
        if tokens_before <= budget && !trimmed {
            return None;
        }

        let density = tokens_before.saturating_sub(fixed) as f64 / estimated.max(1) as f64;
        let third = (budget as f64 / 3.0 / density.clamp(1.0, MAX_DENSITY)) as usize;
        let newest_round = view
            .messages
            .iter()
            .zip(&view.rows)
            .rposition(|(message, row)| {
                matches!(message, Message::Assistant(_)) && row.is_some_and(|row| row >= turn_start)
            });
        let mut prefix = newest_round.unwrap_or(costs.len().saturating_sub(1));
        // What came right before the request, such as the result of a job, comes once,
        // and no model has read it yet.
        while newest_round.is_none() && prefix > 0 && view.messages[prefix - 1].is_runtime_note() {
            prefix -= 1;
        }
        let mut kept = costs[prefix..].iter().sum::<usize>();
        while prefix > 0 && kept + costs[prefix - 1] <= third {
            prefix -= 1;
            kept += costs[prefix];
        }
        while matches!(view.messages.get(prefix), Some(Message::ToolResult(_))) {
            prefix += 1;
        }
        // A small step would only have to be repeated soon. It happens when the
        // prompt, the tools or the newest message are most of the request.
        let hidden = usize::from(view.summarized)..prefix;
        if costs.get(hidden.clone())?.iter().sum::<usize>() < third {
            return None;
        }

        let request = view.requests_before(saved, Some(turn_start), prefix, budget, is_request);
        let summary = match self.compaction {
            Some(_) => self.summary_text(),
            None => summary_of_deleted_rows(saved),
        };
        let summary = summary.unwrap_or_default().to_owned();
        let below = if summary.is_empty() {
            ""
        } else {
            " A model wrote the summary below."
        };
        self.compact(
            saved.len(),
            prefix,
            |hidden| {
                format!(
                    "Ocean hid the oldest {hidden} messages to stay within this model's limit. \
                     They are still saved.{below}"
                )
            },
            request,
            &summary,
        );
        Some(HideStep {
            hidden_messages: hidden.len(),
            tokens_before,
            budget,
        })
    }

    /// The provider's own count of the newest request and its answer, plus an
    /// estimate of what came after. The estimate alone leaves out the prompt and
    /// the tools and runs low on some models. A row from before the last step
    /// counted messages that are hidden now, and a native CLI counts a whole run.
    /// The answer itself is estimated too: it may be sent without its reasoning.
    fn measured_tokens(&self, view: &ProjectedHistory, costs: &[usize]) -> Option<usize> {
        let since = self.compaction.as_ref().map_or(0, |step| step.rows);
        let (index, prompt) = view
            .messages
            .iter()
            .zip(&view.rows)
            .enumerate()
            .rev()
            .find_map(|(index, (message, row))| match message {
                Message::Assistant(answer)
                    if row.is_some_and(|row| row >= since)
                        && answer.context_tokens() > answer.usage.output =>
                {
                    let prompt = answer.context_tokens() - answer.usage.output;
                    Some((index, prompt as usize))
                }
                _ => None,
            })?;
        Some(prompt + costs[index..].iter().sum::<usize>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_checkpoint::{is_operator_input, COMPACTED_NOTICE};
    use ocean_protocol::{AssistantMessage, Content, StopReason, ToolResultMessage, Usage};
    use serde_json::json;

    /// A Claude Haiku 5.5 turn: a budget of 90,000 tokens.
    fn config() -> AgentConfig {
        AgentConfig::new(
            Model::claude("claude-haiku-5-5", 1_000_000, 128_000),
            "test",
        )
    }

    fn answer(api: &str, content: Content, total_tokens: u64, output: u64) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![content],
            api: api.into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Usage {
                total_tokens,
                output,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn said(text: &str, total_tokens: u64) -> Message {
        answer("test", Content::text(text), total_tokens, 0)
    }

    /// A call of about `asked` estimated tokens and a result of about `told`.
    fn tool_round(id: usize, asked: usize, told: usize) -> [Message; 2] {
        let id = format!("call_{id}");
        let call = Content::ToolCall {
            id: id.clone(),
            name: "read".into(),
            arguments: json!({"path": "p".repeat(asked * 4)}),
            thought_signature: None,
        };
        [
            answer("test", call, 0, 0),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id,
                tool_name: "read".into(),
                content: vec![Content::text("x".repeat(told * 4))],
                is_error: false,
                timestamp: 0,
            }),
        ]
    }

    /// `count` rounds of a tool, each about 1,000 estimated tokens.
    fn rounds(count: usize) -> impl Iterator<Item = Message> {
        (0..count).flat_map(|id| tool_round(id, 0, 950))
    }

    /// The step at the start of a turn of `rows`.
    fn hide(
        history: &mut ContextHistory,
        rows: &[Message],
        config: &AgentConfig,
    ) -> Option<HideStep> {
        history.hide_oldest(rows, rows.len(), rows, config, is_operator_input)
    }

    fn text(message: &Message) -> String {
        let Message::User { content, .. } = message else {
            panic!("expected a user message: {message:?}");
        };
        content.iter().filter_map(Content::as_text).collect()
    }

    #[test]
    fn the_budget_is_the_tightest_of_window_price_and_cap() {
        let with = |mut model: Model, window, max_tokens| {
            model.context_window = window;
            model.max_tokens = max_tokens;
            context_budget(&model)
        };
        let sonnet = Model::anthropic_claude_sonnet_4_6;
        assert_eq!(with(sonnet(), 1_000_000, 128_000), Some(300_000));
        assert_eq!(with(sonnet(), 200_000, 16_384), Some(137_712));
        assert_eq!(with(sonnet(), 64_000, 4_000), Some(45_000));
        assert_eq!(with(sonnet(), 63_999, 4_000), None);
        assert_eq!(context_budget(&config().model), Some(90_000));
        let mut native = sonnet();
        native.api = "native-cli".into();
        assert_eq!(context_budget(&native), None);
    }

    #[test]
    fn one_step_hides_down_to_a_third_and_the_next_turns_leave_it() {
        let mut rows = vec![Message::user_text("Port the parser.")];
        rows.extend(rounds(100));
        rows.push(Message::runtime_note("a note is not a request"));
        rows.push(Message::user_text("continue"));
        let mut history = ContextHistory::default();
        let step = hide(&mut history, &rows, &config()).unwrap();
        assert_eq!(step.budget, 90_000);
        assert!(step.tokens_before > 90_000);

        let view = history.project(&rows);
        assert_eq!(view.len(), 1 + rows.len() - step.hidden_messages);
        assert_eq!(
            text(&view[0]),
            format!(
                "Ocean hid the oldest {} messages to stay within this model's limit. They are \
                 still saved.\n\nLatest request, word for word:\nPort the parser.",
                step.hidden_messages
            )
        );
        assert!(matches!(view[1], Message::Assistant(_)), "a whole round");
        let left: usize = view
            .iter()
            .map(|row| estimate_for(row, &config().model))
            .sum();
        assert!((25_000..=31_000).contains(&left), "{left}");

        // The next turn failed before an answer, so nothing new was measured.
        // Then come turns that the provider measured.
        for next in [
            Message::user_text("still there?"),
            said("Yes.", 60_000),
            Message::user_text("and now?"),
        ] {
            rows.push(next);
            assert!(hide(&mut history, &rows, &config()).is_none());
            assert_eq!(json!(history.project(&rows)[..view.len()]), json!(view));
        }
    }

    #[test]
    fn the_result_of_a_job_that_came_with_a_long_request_is_kept() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(100));
        rows.push(Message::runtime_note("Job 12 has ended."));
        rows.push(Message::user_text("read this ".repeat(20_000)));
        let mut history = ContextHistory::default();
        hide(&mut history, &rows, &config()).unwrap();
        let view = history.project(&rows);
        assert_eq!(view.len(), 3, "the request alone is more than a third");
        assert!(text(&view[1]).contains("Job 12 has ended."));
    }

    #[test]
    fn the_provider_count_decides_where_the_estimate_is_low() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(50));
        let ask = Message::user_text("continue");
        let hides = |last: Message| {
            let rows = [&rows[..], &[last, ask.clone()]].concat();
            let mut history = ContextHistory::default();
            let step = hide(&mut history, &rows, &config());
            step.map(|step| (step.tokens_before / 1_000, step.hidden_messages))
        };
        assert_eq!(hides(said("ok", 0)), None, "about 50,000 estimated");
        assert_eq!(hides(said("ok", 80_000)), None);
        // Twice as many tokens as estimated: only half as many rows fit.
        let (tokens, hidden) = hides(said("ok", 100_000)).unwrap();
        assert_eq!(tokens, 100);
        assert!((68..=74).contains(&hidden), "{hidden}");
        let native = answer("native-cli", Content::text("ok"), 900_000, 0);
        assert_eq!(hides(native), None);
        // Most of this count is reasoning that is not sent again.
        assert_eq!(
            hides(answer("test", Content::text("ok"), 100_000, 40_000)),
            None
        );
    }

    #[test]
    fn a_count_from_before_a_compaction_says_nothing_about_what_is_left() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(60));
        rows.extend([said("ok", 200_000), Message::user_text("go on")]);
        let mut history = ContextHistory::default();
        history.compact(rows.len(), 81, |_| "[hidden]".into(), None, "The goal.");
        assert!(hide(&mut history, &rows, &config()).is_none());
    }

    #[test]
    fn a_step_carries_the_summary_that_it_hides() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(60));
        for stored in ["written now", "an answer"] {
            let mut history = ContextHistory::default();
            history.compact(rows.len(), 41, |_| "[41 hidden]".into(), None, "The goal.");
            if stored == "an answer" {
                history.compaction.as_mut().unwrap().summary = said("The goal.", 0);
            }
            let mut rows = rows.clone();
            for request in ["second", "third"] {
                rows.push(Message::user_text(request));
                rows.extend(rounds(100));
                rows.push(Message::user_text("continue"));
                hide(&mut history, &rows, &config()).unwrap();
                let first = text(&history.project(&rows)[0]);
                let (heading, rest) = first.split_once("\n\n").unwrap();
                assert!(heading.ends_with("A model wrote the summary below."));
                assert_eq!(
                    rest,
                    format!("Latest request, word for word:\n{request}\n\nSummary:\nThe goal."),
                    "{stored}"
                );
            }
        }
    }

    #[test]
    fn a_step_carries_the_summary_of_rows_that_an_earlier_version_deleted() {
        let mut rows = vec![
            Message::user_text(COMPACTED_NOTICE),
            said("The goal.", 0),
            Message::user_text("Port the parser."),
        ];
        rows.extend(rounds(100));
        rows.push(Message::user_text("continue"));
        let mut history = ContextHistory::default();
        hide(&mut history, &rows, &config()).unwrap();
        let first = text(&history.project(&rows)[0]);
        let (heading, rest) = first.split_once("\n\n").unwrap();
        assert!(heading.ends_with("A model wrote the summary below."));
        assert_eq!(
            rest,
            "Latest request, word for word:\nPort the parser.\n\nSummary:\nThe goal."
        );
    }

    #[test]
    fn the_prompt_and_the_tools_count_where_nothing_was_measured() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(85));
        let config = config();
        let spent: usize = rows
            .iter()
            .map(|row| estimate_for(row, &config.model))
            .sum();
        let over = 90_001 - spent;
        let hides = |config: &AgentConfig| {
            hide(&mut ContextHistory::default(), &rows, config).map(|step| step.tokens_before)
        };
        assert_eq!(hides(&config), None);
        let mut long_prompt = config.clone();
        long_prompt.system_prompt = "z".repeat(over * 4);
        assert!(hides(&long_prompt).unwrap() > 90_000);
        let tools: Vec<_> = (0..=over / 50)
            .map(|_| std::sync::Arc::new(crate::tools::component::ComponentRenderTool) as _)
            .collect();
        assert!(hides(&config.with_tools(tools)).unwrap() > 90_000);
    }

    #[test]
    fn a_hidden_request_keeps_its_picture() {
        let asked = vec![
            Content::text("Make it look like this."),
            Content::Image {
                data: "i".repeat(300_000),
                mime_type: "image/png".into(),
            },
        ];
        let mut rows = vec![Message::User {
            content: asked.clone(),
            timestamp: 0,
        }];
        rows.extend(rounds(100));
        rows.push(Message::user_text("continue"));
        let mut history = ContextHistory::default();
        hide(&mut history, &rows, &config()).unwrap();
        let view = history.project(&rows);
        let Message::User { content, .. } = &view[0] else {
            unreachable!()
        };
        assert_eq!(content[1..], asked);
    }

    /// The provider can count a picture at far less than the request trim does.
    #[test]
    fn a_chat_that_the_request_trim_would_cut_records_a_step() {
        let mut config = config();
        config.model.context_window = 200_000;
        config.model.max_tokens = 64_000;
        let mut rows = vec![Message::user_text("Port the parser.")];
        rows.extend((0..40).flat_map(|id| {
            let mut round = tool_round(id, 0, 0);
            if let Message::ToolResult(result) = &mut round[1] {
                result.content.push(Content::Image {
                    data: "i".repeat(250_000),
                    mime_type: "image/png".into(),
                });
            }
            round
        }));
        rows.extend([said("Seen.", 60_000), Message::user_text("continue")]);
        let mut history = ContextHistory::default();
        let step = hide(&mut history, &rows, &config).unwrap();
        assert!(step.tokens_before < step.budget);
        assert!(text(&history.project(&rows)[0]).ends_with("Port the parser."));
        assert!(hide(&mut history, &rows, &config).is_none());
    }

    #[test]
    fn a_step_that_would_free_little_is_not_taken() {
        // The newest message is most of the request.
        let mut rows: Vec<_> = rounds(10).collect();
        rows.push(Message::user_text("y".repeat(340_000)));
        let mut history = ContextHistory::default();
        assert!(hide(&mut history, &rows, &config()).is_none());
        // So is the system prompt.
        let mut config = config();
        config.system_prompt = "z".repeat(400_000);
        let rows = [Message::user_text("hi"), said("hello", 0)];
        assert!(hide(&mut history, &rows, &config).is_none());
        assert!(!history.has_projection());
    }

    /// A turn that goes on with another model has done rounds of its own.
    #[test]
    fn a_step_inside_a_turn_repeats_all_that_was_asked_in_it() {
        let opened = "Go on after the restart.";
        let is_request = |message: &Message| {
            is_operator_input(message) && !json!(message).to_string().contains(opened)
        };
        let mut rows = vec![
            Message::user_text("an older request"),
            said("Done.", 0),
            Message::user_text("Port the parser."),
            Message::user_text(opened),
        ];
        let turn_start = rows.len();
        let long = format!("START{}END", "y".repeat(200_000));
        for steered in ["Mind the tests.", &long] {
            rows.extend(rounds(50));
            rows.push(Message::user_text(steered));
        }
        rows.extend(rounds(50));
        let mut history = ContextHistory::default();
        // The second step finds only the first summary of what it repeats.
        for _ in 0..2 {
            history
                .hide_oldest(&rows, turn_start, &rows, &config(), is_request)
                .unwrap();
            let first = text(&history.project(&rows)[0]);
            let (_, asked) = first.split_once("\n\n").unwrap();
            let (short, cut) = asked.split_once("START").unwrap();
            assert_eq!(
                short,
                format!(
                    "Latest request, word for word:\nPort the parser.\n\nThen, word for word:\n\
                     {opened}\n\nThen, word for word:\nMind the tests.\n\nThen, word for word:\n"
                )
            );
            assert!(cut.ends_with("yEND") && cut.contains("bytes were cut here"));
            // What the short ones leave of the room, an eighth of the budget.
            assert!((44_000..46_000).contains(&first.len()), "{}", first.len());
            rows.extend(rounds(100));
        }
    }

    #[test]
    fn a_step_inside_a_turn_keeps_its_newest_round() {
        let mut rows = vec![Message::user_text("Port the parser.")];
        rows.extend(rounds(60));
        let kept = rows.len();
        rows.extend(tool_round(60, 0, 20_000));
        let Message::ToolResult(mut second) = rows[kept + 1].clone() else {
            unreachable!()
        };
        second.tool_call_id = "another".into();
        rows.push(Message::ToolResult(second));
        for steered in [false, true] {
            if steered {
                rows.push(Message::user_text("Mind the tests."));
            }
            let mut history = ContextHistory::default();
            history
                .hide_oldest(&rows, 1, &rows, &config(), is_operator_input)
                .unwrap();
            let sent = history.project(&rows);
            assert_eq!(json!(sent[1..]), json!(rows[kept..]));
        }
    }

    #[test]
    fn a_step_never_parts_a_result_from_its_call() {
        // The room ends inside a large call, right before its small result.
        let mut rows = vec![Message::user_text("start")];
        rows.extend((0..100).flat_map(|id| tool_round(id, 950, 0)));
        rows.push(Message::user_text("continue"));
        let mut history = ContextHistory::default();
        hide(&mut history, &rows, &config()).unwrap();
        let view = history.project(&rows);
        assert!(view.len() < 70 && matches!(view[1], Message::Assistant(_)));
    }

    #[test]
    fn only_what_is_sent_counts() {
        let mut rows = vec![Message::user_text("start")];
        rows.extend(rounds(100));
        rows.push(Message::user_text("continue"));
        let mut sent = rows.clone();
        for row in &mut sent {
            if let Message::ToolResult(result) = row {
                result.content = vec![Content::text("short")];
            }
        }
        let mut history = ContextHistory::default();
        assert!(history
            .hide_oldest(&rows, rows.len(), &sent, &config(), |_| true)
            .is_none());
    }
}
