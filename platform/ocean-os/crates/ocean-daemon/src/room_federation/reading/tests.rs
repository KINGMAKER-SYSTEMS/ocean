use std::convert::Infallible;

use serde_json::json;

use super::*;

const SECRET: &str = "the launch is on friday";

fn room() -> RoomKey {
    RoomKey::new("studio")
}

fn message(sequence: u64) -> Value {
    json!({
        "id": format!("ledger-{sequence}"),
        "sequence": sequence.to_string(),
        "event_type": "message",
        "correlation_id": "studio",
        "virtual_path": "/rooms/studio",
        "actor_id": "principal",
        "actor_member_id": "ann",
        "source_id": "ann's stream",
        "source_sequence": "7",
        "payload": {
            "client_event_id": "client",
            "author_member_id": "ann",
            "body": SECRET,
        },
    })
}

/// The row as text, the message at its end.
fn text(row: &Value) -> String {
    let mut row = row.clone();
    let payload = row.as_object_mut().unwrap().remove("payload").unwrap();
    let head = row.to_string();
    format!(
        "{},\"payload\":{payload}}}",
        head.strip_suffix('}').unwrap()
    )
}

fn with(mut row: Value, pointer: &str, value: Value) -> Value {
    *row.pointer_mut(pointer).unwrap() = value;
    row
}

fn event(id: &str, data: &[u8]) -> Vec<u8> {
    [
        b"id: ",
        id.as_bytes(),
        b"\nevent: room_event\ndata: ",
        data,
        b"\n\n",
    ]
    .concat()
}

/// The events in `bytes`, when they arrive in pieces of `size`.
async fn events(bytes: &[u8], size: usize) -> Vec<Event> {
    let pieces = bytes.chunks(size).map(Ok::<_, Infallible>);
    let mut events = Events::new(tokio_stream::iter(pieces));
    let mut all = Vec::new();
    while let Some(event) = events.next().await {
        all.push(event);
    }
    all
}

async fn row(id: &str, data: &[u8]) -> Option<Row> {
    let mut events = events(&event(id, data), 1000).await;
    assert_eq!(events.len(), 1);
    events.remove(0).row(&room())
}

/// Why the message in `data` cannot be shown, which has the number 5.
async fn damage(data: &[u8]) -> Option<Damage> {
    let row = row("5", data).await.expect("a row of this room");
    assert_eq!((row.sequence, &row.event_type[..]), (5, "message"));
    row.content.and_then(IncomingMessage::read).err()
}

#[tokio::test]
async fn events_are_the_same_in_any_pieces_and_with_any_line_ends() {
    let text = ": hello\n\nevent: a\ndata: {\"n\":\ndata:1}\n\nretry: 3\n\nid:9\nevent:b\ndata\n\n";
    for end in ["\n", "\r", "\r\n"] {
        let text = text.replace('\n', end);
        for size in 1..text.len() {
            let events = events(text.as_bytes(), size).await;
            let names: Vec<_> = events.iter().map(Event::name).collect();
            assert_eq!(names, ["a", "b"]);
            assert_eq!(events[0].json::<Value>().unwrap(), json!({"n": 1}));
            assert_eq!(events[1].id, b"9");
        }
    }
}

#[tokio::test]
async fn an_event_that_did_not_arrive_whole_is_none() {
    for data in [
        message(5),
        with(message(5), "/payload/body", json!("x".repeat(EVENT_LIMIT))),
    ] {
        let whole = event("5", data.to_string().as_bytes());
        for missing in [1, 2, 40, whole.len() / 2] {
            assert!(events(&whole[..whole.len() - missing], 900)
                .await
                .is_empty());
        }
        assert_eq!(events(&whole, 900).await.len(), 1);
    }
}

#[tokio::test]
async fn a_row_says_when_its_message_was_sent_or_nothing() {
    let sent_at = |time: Value| async move {
        let mut message = message(5);
        message["timestamp"] = time;
        let row = row("5", message.to_string().as_bytes()).await.unwrap();
        assert!(row.content.is_ok(), "a healthy message all the same");
        row.sent_at.map(|time| time.to_rfc3339())
    };
    let time = sent_at(json!("2026-12-10T23:30:00-05:00")).await;
    assert_eq!(time.unwrap(), "2026-12-11T04:30:00+00:00");
    for time in [Value::Null, json!("yesterday"), json!(1_765_400_000)] {
        assert_eq!(sent_at(time).await, None);
    }
}

#[tokio::test]
async fn an_event_without_an_end_is_given_up_and_not_kept() {
    let piece = Ok::<_, Infallible>(vec![b'x'; 1 << 20]);
    let start = tokio_stream::iter([Ok(b"event: room_event\ndata: {\"a\":[\"".to_vec())]);
    let mut events = Events::new(start.chain(futures::stream::repeat_with(|| piece.clone())));
    assert!(events.next().await.is_none());
    let Data::TooLarge(outline) = &events.reader.event.data else {
        panic!("too large");
    };
    assert_eq!(outline.kept, b"{\"a\":null");
}

#[tokio::test]
async fn a_message_that_can_be_read_has_no_damage() {
    let long = "x".repeat(EVENT_LIMIT - 1000);
    let row = message(5);
    let rows = [
        row.clone(),
        with(row.clone(), "/payload/body", json!("")),
        with(row.clone(), "/payload/body", json!(long)),
        with(
            row.clone(),
            "/payload/body",
            json!("\"}]\\{[ \u{1f30a} \u{0} \n"),
        ),
        // What a newer Ocean may add.
        with(row.clone(), "/payload", {
            let mut payload = row["payload"].clone();
            payload["thread_parent"] = json!({"id": 1});
            payload["mention_member_ids"] = json!(["ann", "bob"]);
            payload
        }),
    ];
    for row in rows {
        for text in [row.to_string(), serde_json::to_string_pretty(&row).unwrap()] {
            let text = text.replace('\n', "\ndata: ");
            assert_eq!(damage(text.as_bytes()).await, None, "{text}");
        }
    }
}

#[tokio::test]
async fn a_message_with_a_fault_of_its_own_is_damaged() {
    let whole = text(&message(5));
    let cut = whole.find("friday").unwrap();
    let mut wrong_text = whole.clone().into_bytes();
    wrong_text[cut] = 0xff;
    let mut data = vec![
        whole.as_bytes()[..cut].to_vec(),
        wrong_text,
        whole.replace("the launch", "the \"launch\"").into_bytes(),
        whole.replace("\"body\":", "\"body\"").into_bytes(),
    ];
    let mut without_source = message(5);
    without_source.as_object_mut().unwrap().remove("source_id");
    data.extend(
        [
            without_source,
            with(message(5), "/actor_id", Value::Null),
            with(message(5), "/actor_id", json!(3)),
            with(message(5), "/source_sequence", json!("07")),
            with(message(5), "/payload", Value::Null),
            with(message(5), "/payload", json!([SECRET])),
            with(message(5), "/payload/body", json!({"text": SECRET})),
            with(message(5), "/payload/author_member_id", json!("bob")),
            with(message(5), "/payload/client_event_id", json!("")),
        ]
        .map(|row| row.to_string().into_bytes()),
    );
    for mentions in [json!(["bob", "bob"]), json!([""]), json!("bob")] {
        let mut row = message(5);
        row["payload"]["mention_member_ids"] = mentions;
        data.push(row.to_string().into_bytes());
    }
    for data in data {
        let text = String::from_utf8_lossy(&data);
        assert_eq!(damage(&data).await, Some(Damage::Unreadable), "{text}");
    }
}

#[tokio::test]
async fn a_message_that_is_too_large_still_says_who_sent_it() {
    let large = with(message(5), "/payload/body", json!(SECRET.repeat(4000)));
    let data = large.to_string();
    assert_eq!(damage(data.as_bytes()).await, Some(Damage::TooLarge));
    let row = row("5", data.as_bytes()).await.unwrap();
    assert_eq!(row.producer, Some(("ann's stream".into(), 7)));
}

#[tokio::test]
async fn what_does_not_name_this_room_and_its_number_is_no_row() {
    let large = json!("x".repeat(EVENT_LIMIT));
    let mut data = vec![
        "not a row".to_owned(),
        String::new(),
        "[]".to_owned(),
        text(&message(5))[..30].to_owned(),
        // Two rooms in one row, as a body with a quote in it could make them.
        message(5)
            .to_string()
            .replace("\"id\":", "\"correlation_id\":\"other\",\"id\":"),
    ];
    let row_5 = message(5);
    for (pointer, value) in [
        ("/correlation_id", json!("other")),
        ("/virtual_path", json!("/rooms/other")),
        ("/sequence", json!("6")),
        ("/sequence", json!(5)),
        ("/event_type", Value::Null),
    ] {
        let wrong = with(row_5.clone(), pointer, value);
        data.push(wrong.to_string());
        data.push(with(wrong, "/payload/body", large.clone()).to_string());
    }
    for data in data {
        let shown: String = data.chars().take(200).collect();
        assert!(row("5", data.as_bytes()).await.is_none(), "{shown}");
    }
    for id in ["", "05", "x"] {
        let data = with(message(5), "/sequence", json!(id)).to_string();
        assert!(row(id, data.as_bytes()).await.is_none(), "{id}");
    }
}

#[test]
fn the_reason_names_no_word_of_the_message() {
    assert_eq!(Damage::TooLarge.to_string(), "it is larger than 64 KB");
    assert_eq!(Damage::Unreadable.to_string(), "it cannot be read");
}
