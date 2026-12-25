//! What a runtime says about each request that it sends.
use super::logins::{call, codex, login, machine, open_issuer, runtime_on, sse, FAR};
use super::*;
use ocean_core::usage::{ModelRequest, Pays, Tokens};
use serde_json::json;
use std::sync::Mutex;

fn answer(text: &str) -> String {
    sse(&[
        json!({"type": "response.output_text.delta", "delta": text}),
        json!({"type": "response.completed", "response": {"usage": {
            "input_tokens": 30, "output_tokens": 4, "total_tokens": 34,
            "input_tokens_details": {"cached_tokens": 20},
        }}}),
    ])
}

#[tokio::test]
async fn every_request_names_its_turn_its_purpose_and_the_login_that_was_asked() {
    let dir = tempfile::tempdir().unwrap();
    let rounds = std::sync::atomic::AtomicUsize::new(0);
    let next = move || rounds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (url, _) = codex(
        move |token| match token {
            // The plan of the first login has ended.
            "one" => Err(402),
            _ if next() == 0 => Ok(call("bash", json!({"command": "true"}))),
            _ => Ok(answer("done")),
        },
        open_issuer(),
    )
    .await;
    let logins = json!({
        "openai-codex": login("one", "refresh", FAR),
        "openai-codex#work": login("two", "refresh-2", FAR),
    });
    let env = machine(dir.path(), &url, logins);
    let rows = Arc::new(Mutex::new(Vec::<ModelRequest>::new()));
    let kept = rows.clone();
    let sink = ocean_protocol::MeterSink::new(move |row| kept.lock().unwrap().push(row));
    let runtime = runtime_on(dir.path(), &env).with_meter(sink);
    let taken = || std::mem::take(&mut *rows.lock().unwrap());

    let mut request = prompt_req("go on", None);
    request.cwd = dir.path().display().to_string();
    request.client_type = Some("ocean-tui".into());
    let turn = RequestId::new_v4();
    request.request_id = Some(turn);
    let control = PromptControl::yolo(true).with_person(true);
    let response = runtime.prompt(request, control).await;
    assert!(response.ok, "{}", response.stderr);
    let session = response.session_id.unwrap().to_string();

    let turn_rows = taken();
    let seen: Vec<_> = turn_rows
        .iter()
        .map(|row| {
            let failure = row.failure.as_ref().map(|failure| failure.class);
            (row.login.label.as_deref(), row.asker.round, failure)
        })
        .collect();
    let expected = [
        (Some("main"), Some(1), Some("no balance")),
        (Some("work"), Some(1), None),
        (Some("work"), Some(2), None),
    ];
    assert_eq!(seen, expected);
    for (row, token) in turn_rows.iter().zip(["one", "two", "two"]) {
        assert_eq!(row.asker.purpose, Purpose::Turn);
        assert_eq!(row.asker.session.as_deref(), Some(&*session));
        assert_eq!(row.asker.turn.as_deref(), Some(&*turn.to_string()));
        assert_eq!(row.asker.client.as_deref(), Some("ocean-tui"));
        assert!(row.asker.for_person);
        // Not `openai`, which is billed by token.
        assert_eq!(row.login.provider, "openai-codex");
        assert_eq!(row.login.pays, Some(Pays::Plan));
        let token = SecretString::new(token).unwrap();
        let login = LoginKey::new(&ProviderId::OpenAiCodex, &token);
        assert_eq!(row.login.key.as_deref(), Some(login.as_str()));
    }
    assert_eq!(turn_rows[1].tokens, None, "the reply did not say");
    let tokens = Tokens {
        fresh: 10,
        cached: 20,
        output: 4,
        ..Tokens::default()
    };
    assert_eq!(turn_rows[2].tokens, Some(tokens));

    let model = "openai-codex/gpt-6-astra";
    let advisor = Asker::new(Purpose::Advisor);
    let advice = runtime.complete_once(model, "", "advise", false, advisor.clone());
    advice.await.unwrap();
    let (chat, _) = seeded_session(&runtime, (0..30).map(|_| big_user(600)).collect());
    let compacted = runtime.compact_session(chat).await.unwrap();
    assert!(compacted.ok, "{}", compacted.stderr);
    let [advice, summary] = &taken()[..] else {
        panic!("one row for the advice and one for the summary");
    };
    assert_eq!(advice.asker, advisor);
    assert_eq!(advice.login.label.as_deref(), Some("work"));
    assert_eq!(summary.asker.purpose, Purpose::Summary);
    assert_eq!(summary.asker.session, Some(chat.to_string()));
    assert!(!summary.asker.for_person);
}
