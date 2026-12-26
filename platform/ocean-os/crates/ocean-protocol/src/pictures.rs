//! How large the pictures of one request may be, each and together.

use crate::types::{Content, Context, Message, Model, ToolResultMessage};
use base64::Engine as _;
use std::{borrow::Cow, collections::VecDeque};

/// Claude refuses a request with more than [`MANY_PICTURES`] pictures, those of
/// earlier turns included, when one has a side over this many pixels.
/// <https://platform.claude.com/docs/en/build-with-claude/vision#request-limits>
pub const MAX_PICTURE_SIDE: u32 = 3_000;
const MANY_PICTURES: usize = 20;
/// The limit of a request with fewer pictures.
const MAX_SIDE_OF_FEW: u32 = 8_000;

/// The size is in the first few KB, behind the metadata of a photo at most.
const HEADER_BASE64: usize = 1 << 20;

/// The most base64 bytes of pictures in one request. The lowest limit for a whole
/// request that a provider names is 20 MB: Gemini, and Claude on Amazon Bedrock.
const MAX_PICTURE_BYTES: usize = 15_000_000;
/// The same for a request through a login hub. One that was not updated takes
/// 8 MiB in all.
pub const HUB_PICTURE_BYTES: usize = 5_000_000;

/// `context` with a note in place of each picture that would make the provider or
/// the login hub refuse the whole request. Every later request of the chat would
/// fail the same way.
pub(crate) fn within_limits<'a>(model: &Model, context: &'a Context) -> Cow<'a, Context> {
    let pictures: Vec<&str> = context
        .messages
        .iter()
        .flat_map(parts)
        .filter_map(data)
        .collect();
    let limit = if model.api == "ocean-hub" {
        HUB_PICTURE_BYTES
    } else {
        MAX_PICTURE_BYTES
    };
    // Both limits leave room for one that is a little heavier.
    let alone = limit / 4 * 5;
    let sizes = pictures.iter().map(|data| data.len());
    let sizes: Vec<usize> = sizes.filter(|size| *size <= alone).collect();
    let mut old = too_heavy(&sizes, limit);
    let side = model.id.contains("claude").then(|| {
        if sizes.len() - old > MANY_PICTURES {
            MAX_PICTURE_SIDE
        } else {
            MAX_SIDE_OF_FEW
        }
    });
    let mut notes: VecDeque<Option<String>> = pictures
        .iter()
        .map(|data| {
            if data.len() > alone {
                let megabytes = |base64: usize| base64 as f64 * 0.75 / 1e6;
                return Some(format!(
                    "[A picture of {:.1} MB was here. It is saved but not sent: one picture may \
                     have {:.1} MB. A smaller copy can be sent.]",
                    megabytes(data.len()),
                    megabytes(alone)
                ));
            }
            if old > 0 {
                old -= 1;
                return Some(
                    "[A picture was here. It is saved but no longer sent, to make room for newer \
                     ones. If it matters now, look at it again or ask for it.]"
                        .into(),
                );
            }
            note_for(data, side?)
        })
        .collect();
    if notes.iter().all(Option::is_none) {
        return Cow::Borrowed(context);
    }
    // Copies no picture that is left out.
    let mut sent = |content: &[Content]| -> Vec<Content> {
        let part = |part: &Content| {
            let note = data(part).and_then(|_| notes.pop_front().flatten());
            note.map_or_else(|| part.clone(), Content::text)
        };
        content.iter().map(part).collect()
    };
    let messages = context.messages.iter().map(|message| match message {
        Message::User { content, timestamp } => Message::User {
            content: sent(content),
            timestamp: *timestamp,
        },
        Message::ToolResult(result) => Message::ToolResult(ToolResultMessage {
            tool_call_id: result.tool_call_id.clone(),
            tool_name: result.tool_name.clone(),
            content: sent(&result.content),
            is_error: result.is_error,
            timestamp: result.timestamp,
        }),
        Message::Assistant(_) => message.clone(),
    });
    Cow::Owned(Context {
        messages: messages.collect(),
        system_prompt: context.system_prompt.clone(),
        tools: context.tools.clone(),
        tool_choice: context.tool_choice,
        dynamic_tool_declarations: context.dynamic_tool_declarations.clone(),
    })
}

/// What a message holds, if that can be a picture: a model sends none.
fn parts(message: &Message) -> &[Content] {
    match message {
        Message::User { content, .. } => content,
        Message::ToolResult(result) => &result.content,
        Message::Assistant(_) => &[],
    }
}

fn data(part: &Content) -> Option<&str> {
    match part {
        Content::Image { data, .. } => Some(data),
        _ => None,
    }
}

/// How many of the oldest pictures to leave out of a request. Once they are over
/// the `limit`, they go down to half of it in one step. The start of the request
/// then stays as it is for a while, and with it the provider's cache.
fn too_heavy(sizes: &[usize], limit: usize) -> usize {
    let mut sent = VecDeque::new();
    let (mut total, mut left_out) = (0, 0);
    for &size in sizes {
        sent.push_back(size);
        total += size;
        if total > limit {
            while total > limit / 2 && sent.len() > 1 {
                total -= sent.pop_front().unwrap_or_default();
                left_out += 1;
            }
        }
    }
    left_out
}

fn note_for(data: &str, limit: u32) -> Option<String> {
    let start = data.get(..HEADER_BASE64).unwrap_or(data);
    let start = base64::engine::general_purpose::STANDARD
        .decode(start)
        .ok()?;
    let (width, height) = picture_size(&start)?;
    (width.max(height) > limit).then(|| {
        format!(
            "[A picture of {width}x{height} pixels was here. It is saved but not sent: at this \
             point of the chat no side may be over {limit} pixels. A smaller copy can be sent.]"
        )
    })
}

/// Width and height from the header of a PNG, JPEG, GIF or WebP picture.
pub fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let number = |at: usize, len: usize| {
        let bytes = bytes.get(at..at + len)?;
        Some(bytes.iter().rev().fold(0, |n, &b| n << 8 | u32::from(b)))
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((number(16, 4)?.swap_bytes(), number(20, 4)?.swap_bytes()));
    }
    if bytes.starts_with(b"GIF8") {
        return Some((number(6, 2)?, number(8, 2)?));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12)? == b"WEBP" {
        return match bytes.get(12..16)? {
            b"VP8X" => Some((number(24, 3)? + 1, number(27, 3)? + 1)),
            b"VP8L" => {
                let sides = number(21, 4)?;
                Some(((sides & 0x3FFF) + 1, (sides >> 14 & 0x3FFF) + 1))
            }
            b"VP8 " => Some((number(26, 2)? & 0x3FFF, number(28, 2)? & 0x3FFF)),
            _ => None,
        };
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_size(bytes);
    }
    None
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let pair = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let mut at = 2;
    loop {
        match *bytes.get(at..at + 2)? {
            // A marker may have fill bytes before it.
            [0xFF, 0xFF] => at += 1,
            // C0..CF are frame headers, except the three that carry tables.
            [0xFF, marker @ 0xC0..=0xCF] if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((pair(at + 7)?.into(), pair(at + 5)?.into()));
            }
            [0xFF, _] => at += 2 + usize::from(pair(at + 2)?),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(width.to_be_bytes());
        png.extend(height.to_be_bytes());
        png
    }

    fn picture(width: u32, height: u32) -> Content {
        Content::Image {
            data: base64::engine::general_purpose::STANDARD.encode(png(width, height)),
            mime_type: "image/png".into(),
        }
    }

    /// One attached picture, then `shots` screenshots.
    fn chat(attached: Content, shots: usize) -> Context {
        let mut messages = vec![Message::User {
            content: vec![Content::text("look"), attached],
            timestamp: 0,
        }];
        messages.extend((0..shots).map(|id| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: format!("call_{id}"),
                tool_name: "screenshot".into(),
                content: vec![picture(1_280, 800)],
                is_error: false,
                timestamp: 0,
            })
        }));
        Context {
            messages,
            ..Default::default()
        }
    }

    fn sent(id: &str, context: &Context) -> String {
        let mut model = Model::anthropic_claude_sonnet_4_6();
        model.id = id.into();
        serde_json::to_string(&within_limits(&model, context).messages).unwrap()
    }

    #[test]
    fn a_picture_that_claude_refuses_becomes_a_note() {
        let claude = "claude-opus-5-6";
        for (attached, shots, left_out) in [
            (picture(3_024, 1_964), 19, false),
            (picture(3_024, 1_964), 20, true),
            (picture(1_170, 3_001), 20, true),
            (picture(3_000, 3_000), 20, false),
            (picture(8_001, 10), 0, true),
        ] {
            let mut context = chat(attached, shots);
            let given = serde_json::to_string(&context.messages).unwrap();
            for id in [claude, "anthropic/claude-opus-5.6"] {
                assert_eq!(sent(id, &context) != given, left_out, "{id}, {shots}");
            }
            assert_eq!(sent("gemini-3-pro", &context), given);
            if left_out {
                // Only that picture goes, and later ones do not change the note.
                let start = sent(claude, &context);
                assert_eq!(start.matches("\"data\"").count(), shots);
                context.messages.extend(chat(picture(10, 10), 0).messages);
                assert!(sent(claude, &context).starts_with(start.trim_end_matches(']')));
            }
        }
    }

    /// The base64 bytes of the pictures that are sent, one number for each message.
    fn weights(model: &Model, context: &Context) -> Vec<usize> {
        let sent = within_limits(model, context);
        let again = within_limits(model, &sent);
        assert!(matches!(again, Cow::Borrowed(_)), "a hub changes nothing");
        let pictures = |message| parts(message).iter().filter_map(data).map(str::len).sum();
        sent.messages.iter().map(pictures).collect()
    }

    #[test]
    fn old_pictures_make_room_for_new_ones_in_steps() {
        let photo = |megabytes: usize| Content::Image {
            data: "A".repeat(megabytes * 1_000_000),
            mime_type: "image/jpeg".into(),
        };
        let direct = Model::anthropic_claude_sonnet_4_6();
        let mut hub = direct.clone();
        hub.api = "ocean-hub".into();

        let mut context = Context::default();
        let mut starts = Vec::new();
        for _ in 0..16 {
            context.messages.extend(chat(photo(1), 0).messages);
            let sent = weights(&hub, &context);
            assert!(sent.iter().sum::<usize>() <= HUB_PICTURE_BYTES);
            assert_eq!(sent.last(), Some(&1_000_000), "the newest is always sent");
            starts.push(sent.iter().take_while(|size| **size == 0).count());
        }
        assert_eq!(
            starts,
            [0, 0, 0, 0, 0, 4, 4, 4, 4, 8, 8, 8, 8, 12, 12, 12],
            "a request starts like the one before it, but for every fourth"
        );
        let sent = weights(&direct, &context);
        assert_eq!(sent.iter().filter(|size| **size > 0).count(), 7);

        // The words around a picture stay.
        let words = serde_json::to_string(&within_limits(&hub, &context).messages).unwrap();
        assert_eq!(words.matches("\"look\"").count(), 16);
        assert_eq!(words.matches("no longer sent").count(), 12);

        let alone = chat(photo(6), 0);
        assert_eq!(
            weights(&hub, &alone),
            [6_000_000],
            "nothing newer needs its room"
        );

        // One that no request has room for costs the others nothing.
        let mut heavy = chat(photo(2), 0);
        heavy.messages.extend(chat(photo(8), 0).messages);
        assert_eq!(weights(&hub, &heavy), [2_000_000, 0]);
        assert_eq!(weights(&direct, &heavy), [2_000_000, 8_000_000]);
        heavy.messages.extend(chat(photo(2), 0).messages);
        assert_eq!(weights(&hub, &heavy), [2_000_000, 0, 2_000_000]);
        let words = serde_json::to_string(&within_limits(&hub, &heavy).messages).unwrap();
        assert!(words.contains("A picture of 6.0 MB was here"), "{words}");
        let mut alone = alone;
        alone.messages.extend(chat(photo(8), 0).messages);
        assert_eq!(weights(&hub, &alone), [6_000_000, 0]);
    }

    #[test]
    fn a_header_tells_the_size() {
        let webp = |kind: &[u8; 4], rest: &[u8]| {
            [&b"RIFF\0\0\0\0WEBP"[..], kind, b"\0\0\0\0", rest].concat()
        };
        let mut photo = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 4, 9, 9, 0xFF];
        photo.extend([0xFF, 0xC2, 0, 17, 8, 0, 200, 1, 44, 3]);
        for (bytes, size) in [
            (png(300, 200), (300, 200)),
            (b"GIF89a\x2c\x01\xc8\x00".to_vec(), (300, 200)),
            (photo, (300, 200)),
            (
                webp(b"VP8X", &[0, 0, 0, 0, 43, 1, 0, 199, 0, 0]),
                (300, 200),
            ),
            (webp(b"VP8L", &[0x2F, 0x2B, 0xC1, 0x31, 0]), (300, 200)),
            (
                webp(b"VP8 ", &[0, 0, 0, 0x9D, 1, 0x2A, 44, 1, 200, 0]),
                (300, 200),
            ),
        ] {
            assert_eq!(picture_size(&bytes), Some(size), "{bytes:?}");
            for cut in 0..bytes.len() - 2 {
                assert_eq!(picture_size(&bytes[..cut]), None, "{bytes:?} at {cut}");
            }
        }
        assert_eq!(picture_size(b"not a picture at all"), None);
    }
}
