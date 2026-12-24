//! The stored record of what fills the model's window (`/context`).

use ocean_core::{CacheTokens, ContextBreakdown, ContextParts};
use ocean_protocol::{Message, Model};
use ocean_runtime::{MessageSizes, RequestMeasure, BYTES_PER_TOKEN};

/// The record of an answered request. `rules` is how many bytes of its system
/// prompt came from instruction files.
pub(crate) fn measured(request: &RequestMeasure, rules: usize, model: &Model) -> ContextBreakdown {
    let usage = &request.usage;
    // A total no larger than the reply is a partial report.
    let counted = usage.total_tokens > usage.output;
    let sizes = [
        request.system_prompt.saturating_sub(rules),
        rules,
        request.tools,
        request.messages.conversation,
        request.messages.tool_use,
        request.messages.images,
    ];
    let bytes: usize = sizes.iter().sum();
    let prompt_tokens = if counted {
        usage.total_tokens - usage.output
    } else {
        (bytes / BYTES_PER_TOKEN) as u64
    };
    let [system, rules, tools, conversation, tool_use, images] = divide(prompt_tokens, sizes);
    ContextBreakdown {
        measured_ms: ocean_protocol::now_ms(),
        model: model.id.clone(),
        context_window: model.context_window.into(),
        prompt_tokens,
        reply_tokens: usage.output,
        counted,
        cache: (usage.cache_read + usage.cache_write > 0).then_some(CacheTokens {
            read: usage.cache_read,
            written: usage.cache_write,
        }),
        parts: ContextParts {
            system,
            rules,
            tools,
            conversation,
            tool_use,
            images,
        },
        bytes_per_token: bytes.max(1) as f64 / prompt_tokens.max(1) as f64,
        tools_offered: request.tools_offered as u64,
        tools_total: request.tools_total as u64,
        messages_sent: request.messages_sent as u64,
        messages_total: request.messages_total as u64,
    }
}

/// Shares `total` out in proportion to `sizes`. The largest share takes what
/// rounding leaves, so the shares add up to `total`.
fn divide<const N: usize>(total: u64, sizes: [usize; N]) -> [u64; N] {
    let whole = sizes.iter().sum::<usize>().max(1) as u128;
    let mut shares = sizes.map(|size| (u128::from(total) * size as u128 / whole) as u64);
    let rest = total - shares.iter().sum::<u64>();
    if let Some(largest) = shares.iter_mut().max() {
        *largest += rest;
    }
    shares
}

/// Carries a record over a compaction that left `history`. Its messages are
/// estimated at the measured rate; the rest of the prompt has not changed.
pub(crate) fn compacted(record: &mut ContextBreakdown, history: &[Message]) {
    let sizes = MessageSizes::of(history, true);
    let tokens = |size: usize| (size as f64 / record.bytes_per_token).round() as u64;
    let parts = ContextParts {
        conversation: tokens(sizes.conversation),
        tool_use: tokens(sizes.tool_use),
        images: tokens(sizes.images),
        ..record.parts
    };
    *record = ContextBreakdown {
        measured_ms: ocean_protocol::now_ms(),
        prompt_tokens: parts.system
            + parts.rules
            + parts.tools
            + parts.conversation
            + parts.tool_use
            + parts.images,
        reply_tokens: 0,
        counted: false,
        cache: None,
        parts,
        messages_sent: history.len() as u64,
        messages_total: history.len() as u64,
        ..record.clone()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::Usage;

    fn request() -> RequestMeasure {
        RequestMeasure {
            system_prompt: 4_000,
            tools: 2_000,
            messages: MessageSizes {
                conversation: 1_000,
                tool_use: 5_000,
                images: 0,
            },
            tools_offered: 12,
            tools_total: 40,
            messages_sent: 2,
            messages_total: 2,
            usage: Usage {
                input: 90,
                output: 200,
                cache_read: 6_911,
                total_tokens: 7_201,
                ..Usage::default()
            },
        }
    }

    fn sum(parts: &ContextParts) -> u64 {
        parts.system
            + parts.rules
            + parts.tools
            + parts.conversation
            + parts.tool_use
            + parts.images
    }

    #[test]
    fn the_parts_add_up_to_the_providers_count_of_the_prompt() {
        let model = Model::anthropic_claude_sonnet_4_6();
        let record = measured(&request(), 3_000, &model);
        assert!(record.counted);
        assert_eq!((record.prompt_tokens, record.reply_tokens), (7_001, 200));
        assert_eq!(record.used_tokens(), 7_201);
        assert_eq!(sum(&record.parts), 7_001);
        assert_eq!(record.parts.rules, 7_001 * 3_000 / 12_000);
        assert_eq!(record.parts.system, 7_001 * 1_000 / 12_000);
        assert_eq!(
            record.cache,
            Some(CacheTokens {
                read: 6_911,
                written: 0
            })
        );
        assert_eq!(record.context_window, u64::from(model.context_window));
    }

    #[test]
    fn without_a_count_the_whole_record_is_an_estimate() {
        for usage in [
            Usage::default(),
            // Some servers report the reply only.
            Usage {
                output: 50,
                total_tokens: 50,
                ..Usage::default()
            },
        ] {
            let record = measured(
                &RequestMeasure { usage, ..request() },
                0,
                &Model::anthropic_claude_sonnet_4_6(),
            );
            assert!(!record.counted);
            assert_eq!(record.prompt_tokens, 12_000 / 4);
            assert_eq!(sum(&record.parts), record.prompt_tokens);
            assert_eq!(record.cache, None);
        }
    }

    #[test]
    fn shares_of_any_total_add_up_to_it() {
        assert_eq!(divide(10, [1, 1, 1]).iter().sum::<u64>(), 10);
        assert_eq!(divide(7, [0, 0, 0]).iter().sum::<u64>(), 7);
        assert_eq!(divide(0, [5, 1, 0]), [0, 0, 0]);
        assert_eq!(divide(100, [1, 0, 3]), [25, 0, 75]);
    }

    #[test]
    fn a_compaction_changes_the_messages_and_keeps_the_rest() {
        let mut record = measured(&request(), 3_000, &Model::anthropic_claude_sonnet_4_6());
        let before = record.clone();
        // The request held 6,000 bytes of messages.
        let half = Message::user_text("x".repeat(3_000));
        compacted(&mut record, &[half]);
        assert_eq!(record.parts.system, before.parts.system);
        assert_eq!(record.parts.rules, before.parts.rules);
        assert_eq!(record.parts.tools, before.parts.tools);
        assert_eq!(record.parts.tool_use, 0);
        let messages = before.parts.conversation + before.parts.tool_use;
        assert!(
            record.parts.conversation.abs_diff(messages / 2) <= 1,
            "{record:?}"
        );
        assert_eq!(record.prompt_tokens, sum(&record.parts));
        assert_eq!((record.counted, record.cache), (false, None));
        assert_eq!((record.reply_tokens, record.messages_sent), (0, 1));
        assert_eq!(record.bytes_per_token, before.bytes_per_token);
    }
}
