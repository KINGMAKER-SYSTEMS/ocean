//! How large the pictures of one request may be.

use crate::types::{Content, Context, Message, Model};
use base64::Engine as _;
use std::borrow::Cow;

/// Claude refuses a request with more than [`MANY_PICTURES`] pictures, those of
/// earlier turns included, when one has a side over this many pixels.
/// <https://platform.claude.com/docs/en/build-with-claude/vision#request-limits>
pub const MAX_PICTURE_SIDE: u32 = 3_000;
const MANY_PICTURES: usize = 20;
/// The limit of a request with fewer pictures.
const MAX_SIDE_OF_FEW: u32 = 8_000;

/// The size is in the first few KB, behind the metadata of a photo at most.
const HEADER_BASE64: usize = 1 << 20;

/// `context` with a note in place of each picture that would make Claude refuse
/// the whole request. Every later request of the chat would fail the same way.
pub(crate) fn within_limits<'a>(model: &Model, context: &'a Context) -> Cow<'a, Context> {
    if !model.id.contains("claude") {
        return Cow::Borrowed(context);
    }
    let pictures = || {
        let parts = context.messages.iter().flat_map(|message| match message {
            Message::User { content, .. } => content,
            Message::Assistant(answer) => &answer.content,
            Message::ToolResult(result) => &result.content,
        });
        parts.filter(|part| matches!(part, Content::Image { .. }))
    };
    let limit = if pictures().count() > MANY_PICTURES {
        MAX_PICTURE_SIDE
    } else {
        MAX_SIDE_OF_FEW
    };
    if !pictures().any(|part| note_for(part, limit).is_some()) {
        return Cow::Borrowed(context);
    }
    let mut context = context.clone();
    for message in &mut context.messages {
        let content = match message {
            Message::User { content, .. } => content,
            Message::Assistant(answer) => &mut answer.content,
            Message::ToolResult(result) => &mut result.content,
        };
        for part in content {
            if let Some(note) = note_for(part, limit) {
                *part = Content::text(note);
            }
        }
    }
    Cow::Owned(context)
}

fn note_for(part: &Content, limit: u32) -> Option<String> {
    let Content::Image { data, .. } = part else {
        return None;
    };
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
    use crate::types::ToolResultMessage;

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
