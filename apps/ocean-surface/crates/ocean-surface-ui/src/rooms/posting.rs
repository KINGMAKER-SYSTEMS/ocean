//! A post in the open room, and what became of it.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Serialize;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;

use super::{access_allows_writes, encode, RoomParticipantKind, Rooms};
use crate::device::in_time;

/// A human post carries no author id: the daemon authors it as its owner.
#[derive(Debug, Clone, Serialize)]
struct PostMessageBody<'a> {
    author_kind: RoomParticipantKind,
    body: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_parent_seq: Option<u64>,
    /// An Ocean that does not know the field refuses the post.
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<&'a str>,
}

/// What an answer says beside a new row, which comes with the events of the room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Posted {
    /// Ocean had this message already.
    AlreadyThere,
    /// Ocean does not have it and never will.
    Refused,
    /// It went out without its id, so Ocean knows it by its words only.
    Unnamed,
    /// Nobody knows whether it arrived.
    Unknown,
}

impl Rooms {
    /// Post a message to the open room (`POST .../messages`). `@id` mentions in
    /// the body drive the daemon's trigger-policy auto-convene. `id` names the
    /// message, so that Ocean takes it once however often it is sent.
    pub fn post_message(&self, id: String, body: String, thread_parent_seq: Option<u64>) {
        if !access_allows_writes(self.access.get_untracked().as_ref()) {
            return;
        }
        let Some(key) = self.open_key.get_untracked() else {
            return;
        };
        let base = self.base();
        let me = *self;
        let generation_id = self.generation.get_untracked();
        self.posted.set(None);
        spawn_local(async move {
            let takes_once = me.takes_once(&base).await;
            let payload = PostMessageBody {
                author_kind: RoomParticipantKind::Human,
                body: &body,
                thread_parent_seq,
                message_id: takes_once.then_some(id.as_str()),
            };
            let payload = serde_json::to_string(&payload).expect("texts and numbers are JSON");
            let url = format!("{base}/v1/rooms/persistent/{}/messages", encode(&key));
            let request = Request::post(&url).header("content-type", "application/json");
            let answer = match request.body(payload) {
                Ok(request) => request.send().await,
                Err(error) => Err(error),
            };
            let (posted, words) = match answer {
                Ok(answer) => {
                    let status = answer.status();
                    if status == 403 {
                        // This device may have lost the right to send.
                        me.device.look_for_computer();
                    }
                    me.takes_once
                        .update(|knows| *knows = still_takes_once(*knows, status));
                    read(status, &answer.text().await.unwrap_or_default())
                }
                Err(_) => (Some(Posted::Unknown), None),
            };
            if !me.room_is_current(generation_id, &key) {
                return;
            }
            // The live tail delivers the posted row; the response starts no
            // competing forward read of `/transcript`.
            let unnamed = (!takes_once).then_some(Posted::Unnamed);
            if let Some(posted) = posted.or(unnamed) {
                me.posted.set(Some((id, posted)));
                let words = words.or_else(|| (posted == Posted::Unknown).then(|| lost(takes_once)));
                if let Some(words) = words {
                    me.status.set(words);
                }
            }
        });
    }

    /// Whether a post may have an id. Asked before each post until Ocean says yes.
    async fn takes_once(&self, base: &str) -> bool {
        if !self.takes_once.get_untracked() {
            let health = in_time(Request::get(&format!("{base}/health"))).await;
            let health: Value = match health {
                Some(health) => health.json().await.unwrap_or_default(),
                None => Value::Null,
            };
            let knows = health["room_messages"].as_u64() >= Some(1);
            self.takes_once.set(knows);
        }
        self.takes_once.get_untracked()
    }
}

/// Whether to go on sending ids after an answer. An Ocean that could not read the post
/// may be an older one, which has taken the place of the one that knew them.
fn still_takes_once(before: bool, status: u16) -> bool {
    before && status != 422
}

/// What an answer means, and the words for it if the message is not there.
fn read(status: u16, body: &str) -> (Option<Posted>, Option<String>) {
    let answer: Value = serde_json::from_str(body).unwrap_or_default();
    match status {
        200..300 => {
            let is_repeat = answer["repeated"] == true;
            (is_repeat.then_some(Posted::AlreadyThere), None)
        }
        400..500 => (Some(Posted::Refused), Some(refusal(status, body, &answer))),
        _ => (Some(Posted::Unknown), None),
    }
}

fn refusal(status: u16, body: &str, answer: &Value) -> String {
    let code = answer["error"].as_str().unwrap_or_default();
    let why = match (status, code) {
        (413, _) => "it is too long. Shorten it, or send it in parts.",
        (_, "author_not_in_roster") => "you are not in this room.",
        (_, "room_not_found") => "this room is gone.",
        (_, "invalid_thread_parent") => "the message that it answers is gone.",
        (_, "federation_forbidden") => "you may not write in this room.",
        (401, _) => "your Ocean session has ended. Reload the page and sign in again.",
        _ => {
            // Ocean's own sentence, its code, or what somebody on the way wrote.
            let words = answer["message"].as_str().unwrap_or(match code {
                "" => body,
                code => code,
            });
            let words: String = words.trim().chars().take(200).collect();
            let words = match code {
                "" => words,
                _ => words.replace('_', " "),
            };
            return match words.as_str() {
                "" => format!("Message not sent: Ocean refused it ({status})."),
                words => format!("Message not sent: Ocean refused it ({status}, {words})."),
            };
        }
    };
    format!("Message not sent: {why}")
}

fn lost(takes_once: bool) -> String {
    let next = match takes_once {
        true => "Send it again: Ocean takes it only once.",
        false => "Look whether it is there before you send it again.",
    };
    format!("The connection broke while the message was sent. {next}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_post_names_no_author_and_leaves_out_what_it_does_not_have() {
        let body = |thread_parent_seq, message_id| {
            serde_json::to_value(PostMessageBody {
                author_kind: RoomParticipantKind::Human,
                body: "hello",
                thread_parent_seq,
                message_id,
            })
            .unwrap()
        };
        let plain = json!({ "author_kind": "human", "body": "hello" });
        assert_eq!(body(None, None), plain);
        let full = json!({
            "author_kind": "human", "body": "hello", "thread_parent_seq": 7, "message_id": "a1",
        });
        assert_eq!(body(Some(7), Some("a1")), full);
    }

    #[test]
    fn an_older_ocean_is_asked_again_whether_it_takes_ids() {
        assert!(!still_takes_once(true, 422));
        for status in [200, 409, 500] {
            assert!(still_takes_once(true, status), "{status}");
            assert!(!still_takes_once(false, status), "{status}");
        }
    }

    #[test]
    fn a_refused_message_says_why() {
        let words = |status, body: &str| {
            let (posted, words) = read(status, body);
            assert_eq!(posted, Some(Posted::Refused), "{status} {body}");
            words.unwrap()
        };
        let too_long = "Message not sent: it is too long. Shorten it, or send it in parts.";
        assert_eq!(
            words(413, r#"{"ok":false,"error":"message_too_large"}"#),
            too_long
        );
        // A server on the way says it without Ocean's words.
        assert_eq!(words(413, "length limit exceeded"), too_long);
        assert_eq!(words(413, ""), too_long);
        assert_eq!(
            words(
                422,
                "Failed to deserialize the JSON body: unknown field `x`"
            ),
            "Message not sent: Ocean refused it \
             (422, Failed to deserialize the JSON body: unknown field `x`)."
        );
        assert_eq!(words(422, ""), "Message not sent: Ocean refused it (422).");
        assert_eq!(
            words(403, r#"{"ok":false,"error":"author_not_in_roster"}"#),
            "Message not sent: you are not in this room."
        );
        assert_eq!(
            words(409, r#"{"ok":false,"error":"message_id_conflict"}"#),
            "Message not sent: Ocean refused it (409, message id conflict)."
        );
    }

    #[test]
    fn only_a_repeat_is_there_before_its_row() {
        assert_eq!(read(201, r#"{"ok":true,"message":{}}"#), (None, None));
        let repeat = r#"{"ok":true,"repeated":true}"#;
        assert_eq!(read(200, repeat), (Some(Posted::AlreadyThere), None));
        assert_eq!(read(202, repeat), (Some(Posted::AlreadyThere), None));
        for status in [500, 502, 503] {
            assert_eq!(
                read(status, "daemon unreachable"),
                (Some(Posted::Unknown), None)
            );
        }
        assert!(lost(true).contains("only once"));
        assert!(!lost(false).contains("only once"));
    }
}
