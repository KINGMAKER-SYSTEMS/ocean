//! What a tab keeps when its page is loaded again: the half-typed message of each
//! chat, and the room that was open. The messages that Ocean has not answered yet are
//! in `unsent.rs`.

use leptos::prelude::*;

use super::unsent::storage;

/// Before the chat, the room or the thread that a message was typed in.
const DRAFT: &str = "ocean.draft.";
/// Before the room or the thread that a message went out from.
const SENT: &str = "ocean.sent.";
const ROOM: &str = "ocean.room";

fn kept(key: &str) -> Option<String> {
    storage()?.get_item(key).ok()?
}

fn keep(key: &str, text: &str) {
    let Some(storage) = storage() else {
        return;
    };
    if text.is_empty() || storage.set_item(key, text).is_err() {
        // An older text must not come back in place of one that did not fit.
        let _ = storage.remove_item(key);
    }
}

pub(crate) fn draft(place: &str) -> String {
    kept(&format!("{DRAFT}{place}")).unwrap_or_default()
}

/// Other words than those that went out from `place` are another message, also when the
/// person writes the same again after them.
pub(crate) fn keep_draft(place: &str, text: &str) {
    if draft(place).trim() != text.trim() {
        keep_sent(place, "");
    }
    keep(&format!("{DRAFT}{place}"), text);
}

/// `text` was sent from `place`. What the person has typed there since stays.
pub(crate) fn drop_sent_draft(place: &str, text: &str) {
    if draft(place) == text {
        keep_draft(place, "");
    }
}

/// The message that went out from `place` last, until the room shows it.
pub(crate) fn sent(place: &str) -> String {
    kept(&format!("{SENT}{place}")).unwrap_or_default()
}

pub(crate) fn keep_sent(place: &str, message: &str) {
    keep(&format!("{SENT}{place}"), message);
}

/// The room that this tab showed.
pub(crate) fn room() -> Option<String> {
    kept(ROOM)
}

pub(crate) fn keep_room(room: Option<&str>) {
    keep(ROOM, room.unwrap_or_default());
}

/// As [`follow`], for the message box of the chats.
pub(crate) fn follow_chat(
    input: RwSignal<String>,
    chat: RwSignal<Option<String>>,
    came_back: impl Fn() + 'static,
) {
    // A new chat has no id yet.
    let place = Signal::derive(move || Some(chat.get().unwrap_or_default()));
    follow(input, place, came_back);
}

/// Keep what is typed in `input` for the `place` that is open. After a reload it comes
/// back when that place opens again, and `came_back` runs. None is no place. Text that
/// stands in the input while the person goes to another place comes along.
pub(crate) fn follow(
    input: RwSignal<String>,
    place: Signal<Option<String>>,
    came_back: impl Fn() + 'static,
) {
    Effect::new(move |before: Option<Option<String>>| {
        let (place, typed) = (place.get(), input.get());
        let text = follow_to(before.flatten().as_deref(), place.as_deref(), &typed);
        if text != typed {
            input.set(text);
            came_back();
        }
        place
    });
}

/// Keep what is `typed` in `place`. Returns what belongs into the input.
fn follow_to(before: Option<&str>, place: Option<&str>, typed: &str) -> String {
    let Some(place) = place else {
        return typed.into();
    };
    if before == Some(place) {
        keep_draft(place, typed);
        return typed.into();
    }
    if let Some(before) = before {
        // The text goes along, or the app has emptied the input, as `/new` does.
        keep_draft(before, "");
    }
    let kept = draft(place);
    let text = if kept.is_empty() || typed.is_empty() {
        kept + typed
    } else {
        // The person was faster than the chat.
        format!("{kept}\n{typed}")
    };
    keep_draft(place, &text);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_typed_message_comes_back_in_its_chat() {
        assert_eq!(follow_to(None, Some("a"), ""), "");
        assert_eq!(follow_to(Some("a"), Some("a"), "fix the"), "fix the");

        // The page is loaded again and shows no chat at first, then another one.
        assert_eq!(follow_to(None, Some(""), ""), "");
        assert_eq!(follow_to(Some(""), Some("b"), ""), "");
        assert_eq!(follow_to(Some("b"), Some("a"), ""), "fix the");

        // Sent, or deleted by the person.
        assert_eq!(follow_to(Some("a"), Some("a"), ""), "");
        assert_eq!(follow_to(None, Some("a"), ""), "");
    }

    #[test]
    fn text_goes_along_to_the_next_chat_and_nothing_is_lost() {
        follow_to(Some(""), Some(""), "for a new chat");
        assert_eq!(
            follow_to(Some(""), Some("a"), "for a new chat"),
            "for a new chat"
        );
        assert_eq!(draft(""), "");
        assert_eq!(draft("a"), "for a new chat");

        // Typed before the chat was back.
        assert_eq!(follow_to(None, Some("a"), "now"), "for a new chat\nnow");
        assert_eq!(draft("a"), "for a new chat\nnow");
    }

    #[test]
    fn a_command_that_opens_another_chat_does_not_come_back() {
        follow_to(None, Some("a"), "");
        follow_to(Some("a"), Some("a"), "/new");
        // The input is emptied and the new chat opens at the same time.
        assert_eq!(follow_to(Some("a"), Some(""), ""), "");
        assert_eq!(follow_to(Some(""), Some("a"), ""), "");
    }

    #[test]
    fn a_sent_text_goes_and_a_newer_one_stays() {
        keep_draft("thread", "yes");
        drop_sent_draft("thread", "yes");
        assert_eq!(draft("thread"), "");
        keep_draft("thread", "yes, and");
        drop_sent_draft("thread", "yes");
        assert_eq!(draft("thread"), "yes, and");
    }

    #[test]
    fn a_closed_thread_keeps_its_reply() {
        follow_to(None, Some("thread"), "");
        follow_to(Some("thread"), Some("thread"), "yes, but");
        assert_eq!(follow_to(Some("thread"), None, "yes, but"), "yes, but");
        assert_eq!(follow_to(None, None, ""), "");
        assert_eq!(follow_to(None, Some("thread"), ""), "yes, but");
    }

    #[test]
    fn the_open_room_is_kept_until_it_closes() {
        assert_eq!(room(), None);
        keep_room(Some("campaigns"));
        assert_eq!(room().as_deref(), Some("campaigns"));
        keep_room(None);
        assert_eq!(room(), None);
    }
}
