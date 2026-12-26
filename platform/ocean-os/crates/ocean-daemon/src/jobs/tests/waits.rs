//! What a chat waits for without a command.

use super::*;

impl Fixture {
    /// Ask to wait in a turn of the chat, as the model does.
    async fn wait(&self, turn: &Arc<TurnJobs>, args: Value) -> Result<AgentToolResult, String> {
        let wait = Wait::parse(&args, self.dir.path())?;
        turn.wait_for("wait", wait, self.dir.path()).await
    }

    /// The same where the turn ends for it. Returns the number of the job.
    async fn waits(&self, turn: &Arc<TurnJobs>, args: Value) -> i64 {
        let result = self.wait(turn, args).await.unwrap();
        assert!(result.terminate, "{result:?}");
        turn.saved(&[tool_result("wait", &result)]).await;
        result.details["job"].as_i64().unwrap()
    }

    /// Start a command in the background, and return its number.
    async fn command(&self, turn: &Arc<TurnJobs>, command: &str) -> i64 {
        let turn: Arc<dyn JobHost> = turn.clone();
        self.start(&turn, command).await
    }

    fn own_turn(&self) -> Arc<TurnJobs> {
        self.jobs().of_turn(self.new_turn(self.chat, None))
    }

    /// A chat that nobody wakes, as in Zed.
    fn held_turn(&self) -> Arc<TurnJobs> {
        self.jobs().of_turn(NewTurn {
            woken: false,
            ..self.new_turn(self.chat, None)
        })
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.dir.path().join(file), text).unwrap();
    }

    async fn is_due(&self) -> bool {
        let due = self.jobs().with_store(|store| store.due(i64::MAX)).await;
        due.unwrap().wakes == [self.chat]
    }
}

#[tokio::test]
async fn a_file_that_appears_wakes_the_chat_once() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let number = fixture
        .waits(&turn, json!({"what": "file", "target": "out/done"}))
        .await;
    assert!(!fixture.is_due().await);
    let listed = turn.list().await.unwrap();
    assert!(listed.contains("/out/done` in "), "{listed}");
    assert!(!listed.contains("full output"), "{listed}");

    let file = fixture.dir.path().join("out/done");
    let (_, listed) = fixture.request("GET", "/v1/jobs", Value::Null).await;
    let job = &listed["jobs"][0];
    assert_eq!(
        (&job["job"], &job["state"], &job["background"]),
        (&json!(number), &json!("running"), &json!(true))
    );
    let until = job["wait"]["until_ms"].as_i64().unwrap();
    assert_eq!(until - job["started_ms"].as_i64().unwrap(), 3_600_000);
    assert_eq!(
        job["wait"],
        json!({"what": "file", "target": file, "pattern": null, "until_ms": until})
    );
    let (_, running) = fixture.request("GET", "/v1/running", Value::Null).await;
    assert_eq!(running["running"], json!([]));
    let [wait] = &running["waits"].as_array().unwrap()[..] else {
        panic!("one wait: {running}");
    };
    assert_eq!(
        (&wait["job"], &wait["until_ms"]),
        (&json!(number), &json!(until))
    );
    assert_eq!(wait["chat"], json!(fixture.chat));
    assert_eq!(wait["text"], job["command"]);

    std::fs::create_dir(file.parent().unwrap()).unwrap();
    fixture.write("out/done", "yes");
    assert_eq!(fixture.ended(number).await.state, JobState::Ended);
    assert!(fixture.is_due().await);
    let note = fixture.told().await.unwrap();
    assert!(
        note.contains(&format!("Job {number}, `wait_for ")),
        "{note}"
    );
    assert!(note.contains("ended: the file is there (after "), "{note}");
    assert_eq!(fixture.told().await, None);
    let (_, running) = fixture.request("GET", "/v1/running", Value::Null).await;
    assert_eq!(running["waits"], json!([]));
}

#[tokio::test]
async fn what_happened_before_the_call_is_its_result() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    fixture.write("log", "starting\nready on 3000\n");
    let line = json!({"what": "line", "target": "log", "pattern": "^ready"});
    let result = fixture.wait(&turn, line).await.unwrap();
    assert!(!result.terminate && result.goes_on.is_none());
    assert!(
        text(&result).ends_with("the line is there (after 0 s).\nready on 3000"),
        "{result:?}"
    );
    let done = fixture.command(&turn, "echo built").await;
    fixture.ended(done).await;
    let result = fixture
        .wait(&turn, json!({"what": "job", "target": done}))
        .await
        .unwrap();
    assert!(text(&result).contains("built"), "{result:?}");
    // The chat has it with this call, and not once more.
    assert!(turn.news().await.is_none());
    turn.saved(&[tool_result("wait", &result)]).await;
    assert_eq!(fixture.told().await, None);
    let line = json!({"what": "line", "target": done, "pattern": "failed"});
    let result = fixture.wait(&turn, line).await.unwrap();
    assert!(!result.terminate);
    assert!(text(&result).contains("has ended without such a line"));

    for args in [
        json!({"what": "job", "target": 99}),
        json!({"what": "line", "target": ".", "pattern": "x"}),
        json!({"what": "line", "target": "log", "pattern": "["}),
    ] {
        fixture.wait(&turn, args).await.unwrap_err();
    }
    let jobs = fixture.jobs().with_store(|store| store.running_jobs());
    assert_eq!(jobs.await.unwrap(), []);
}

#[tokio::test]
async fn a_job_that_a_chat_waits_for_tells_its_end_alone() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let command = "until [ -e go ]; do sleep 0.05; done; echo built";
    let job = fixture.command(&turn, command).await;
    let wait = fixture
        .waits(&turn, json!({"what": "job", "target": job}))
        .await;
    // The same with a limit that ends first.
    let short = json!({"what": "job", "target": job, "limit_secs": 1});
    let short = fixture.waits(&turn, short).await;
    fixture.ended(short).await;
    let note = fixture.told().await.unwrap();
    assert!(
        note.contains("`wait_for job 1`, ended: it has not happened within 1 s"),
        "{note}"
    );

    fixture.write("go", "");
    fixture.ended(job).await;
    wait_for("the end of the wait", async || {
        fixture.job(wait).await.is_none().then_some(())
    })
    .await;
    let note = fixture.told().await.unwrap();
    assert!(note.contains("\nbuilt\n"), "{note}");
    assert_eq!(note.matches("<session_message ").count(), 1, "{note}");
    assert!(!note.contains("wait_for"), "{note}");
}

#[tokio::test]
async fn a_line_of_a_job_comes_or_can_come_no_more() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let command = "until [ -e go ]; do sleep 0.05; done; echo listening >&2; \
                   until [ -e stop ]; do sleep 0.05; done";
    let job = fixture.command(&turn, command).await;
    let of = |pattern: &str| json!({"what": "line", "target": job, "pattern": pattern});
    let found = fixture.waits(&turn, of("listen")).await;
    let id = fixture.job(job).await.unwrap().id;
    // A model takes the path from what the call said.
    let log = fixture.jobs().place.as_ref().unwrap().folder(job, id);
    let log = log.path().join("out");
    let never = json!({"what": "line", "target": log, "pattern": "failed"});
    let never = fixture.waits(&turn, never).await;
    fixture.write("go", "");
    fixture.ended(found).await;
    let note = fixture.told().await.unwrap();
    assert!(note.contains("the line is there"), "{note}");
    assert!(note.contains("\nlistening\n"), "{note}");
    fixture.write("stop", "");
    fixture.ended(never).await;
    fixture.ended(job).await;
    let note = fixture.told().await.unwrap();
    assert!(
        note.contains("in job 1`, ended: the job has ended without such a line"),
        "{note}"
    );
}

#[tokio::test]
async fn a_chat_waits_only_for_its_own_jobs() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let job = fixture.command(&turn, "echo secret; sleep 60").await;
    let other = fixture.new_turn(SessionId::new_v4(), None);
    let other = fixture.jobs().of_turn(other);
    for args in [
        json!({"what": "job", "target": job}),
        json!({"what": "line", "target": job, "pattern": "secret"}),
    ] {
        let refused = fixture.wait(&other, args).await.unwrap_err();
        assert_eq!(refused, format!("this chat has no job {job}"));
    }
}

/// Whatever the daemon was doing when it was killed, and whatever happened meanwhile.
#[tokio::test]
async fn the_next_daemon_goes_on_with_a_wait() {
    let mut fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    fixture.write("log", "one\n");
    let line = json!({"what": "line", "target": "log", "pattern": "two"});
    let line = fixture.waits(&turn, line).await;
    let time = json!({"what": "time", "limit_secs": 1});
    let time = fixture.waits(&turn, time).await;
    // The session file does not say that this one runs.
    let file = json!({"what": "file", "target": "done"});
    let cut_off = fixture.own_turn();
    let result = fixture.wait(&cut_off, file).await.unwrap();
    let file = result.details["job"].as_i64().unwrap();
    let command = "until [ -e go ]; do sleep 0.05; done; echo built";
    let job = fixture.command(&turn, command).await;
    let of_job = json!({"what": "job", "target": job});
    let of_job = fixture.waits(&turn, of_job).await;
    fixture.state.shutdown.cancel();
    fixture.write("log", "one\ntwo\n");
    sleep(Duration::from_millis(1_100)).await;
    fixture.restart().await;

    for number in [line, time] {
        fixture.ended(number).await;
    }
    let note = fixture.told().await.unwrap();
    assert!(note.contains("the line is there"), "{note}");
    assert!(note.contains("the time is over"), "{note}");
    assert!(
        note.contains(&format!(
            "do not start them again:\n- job {file}: `wait_for "
        )),
        "{note}"
    );
    fixture.write("done", "");
    fixture.ended(file).await;
    assert!(fixture.told().await.unwrap().contains("the file is there"));
    fixture.write("go", "");
    fixture.ended(job).await;
    wait_for("the end of the wait", async || {
        fixture.job(of_job).await.is_none().then_some(())
    })
    .await;
    assert!(fixture.told().await.unwrap().contains("built"));
    fixture.state.shutdown.cancel();
    fixture.restart().await;
    assert_eq!(fixture.told().await, None);
}

/// It knows jobs, and no job without a command.
#[tokio::test]
async fn an_older_ocean_tells_the_chat_that_its_wait_is_lost() {
    let mut fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let number = fixture
        .waits(&turn, json!({"what": "file", "target": "done"}))
        .await;
    fixture.state.shutdown.cancel();
    let jobs = rusqlite::Connection::open(fixture.dir.path().join("messages.db")).unwrap();
    // That is how it reads the row.
    assert_eq!(jobs.execute("UPDATE jobs SET wait = NULL", []), Ok(1));
    fixture.restart().await;
    assert_eq!(fixture.ended(number).await.state, JobState::Lost);
    assert!(fixture.is_due().await);
    let note = fixture.told().await.unwrap();
    assert!(note.contains("/done`, is lost"), "{note}");
    assert_eq!(fixture.told().await, None);
}

/// Its turn must not end for a wait: nothing would begin the next one.
#[tokio::test]
async fn a_chat_that_nobody_wakes_is_held_and_nothing_is_saved() {
    let fixture = Fixture::new().await;
    let turn = fixture.held_turn();
    assert!(turn.waits() && !turn.goes_on_by_itself());
    let file = json!({"what": "file", "target": "done"});
    let (result, ()) = tokio::join!(fixture.wait(&turn, file), async {
        sleep(Duration::from_millis(300)).await;
        fixture.write("done", "");
    });
    let result = result.unwrap();
    assert!(!result.terminate && result.goes_on.is_none());
    assert!(text(&result).contains("the file is there"), "{result:?}");
    let time = json!({"what": "time", "limit_secs": 1});
    let result = fixture.wait(&turn, time).await.unwrap();
    assert!(text(&result).ends_with("the time is over (after 1 s)."));
    let never = json!({"what": "file", "target": "never", "limit_secs": 1});
    let result = fixture.wait(&turn, never).await.unwrap();
    assert!(text(&result).contains("it has not happened within 1 s"));

    let command = "until [ -e go ]; do sleep 0.05; done; echo built";
    let job = fixture.command(&turn, command).await;
    let of_job = json!({"what": "job", "target": job});
    let (result, ()) = tokio::join!(fixture.wait(&turn, of_job), async {
        sleep(Duration::from_millis(300)).await;
        fixture.write("go", "");
    });
    let result = result.unwrap();
    assert!(text(&result).contains("\nbuilt\n"), "{result:?}");
    turn.saved(&[tool_result("wait", &result)]).await;
    assert_eq!(fixture.told().await, None);

    // The person comes first.
    let long = json!({"what": "time", "limit_secs": 1_200});
    let (result, ()) = tokio::join!(fixture.wait(&turn, long), async {
        sleep(Duration::from_millis(100)).await;
        let (id, text) = ("1".into(), "how is it going?".into());
        let message = ocean_runtime::SteeringMessage { id, text };
        turn.inbox.push(message).unwrap();
    });
    let result = result.unwrap();
    assert!(text(&result).contains("the person has sent a message"));
    assert!(
        text(&result).ends_with("with limit_secs 1199."),
        "{result:?}"
    );
    let jobs = fixture.jobs().with_store(|store| store.jobs(None, 10));
    assert_eq!(jobs.await.unwrap().len(), 1);

    // One that no person could follow has no such tool.
    let phone_call = fixture.jobs().of_turn(NewTurn {
        woken: false,
        runs_commands: false,
        ..fixture.new_turn(fixture.chat, None)
    });
    assert!(!phone_call.waits());
}

/// It cannot be told to call the tool, and its long sleeps stay commands.
#[tokio::test]
async fn an_agent_without_the_tool_does_not_wait() {
    let list = |tools: &[&str]| {
        tools
            .iter()
            .map(|tool| tool.to_string())
            .collect::<Vec<_>>()
    };
    assert!(lists_waits(None));
    assert!(lists_waits(Some(&list(&["jobs", "wait_for"]))));
    assert!(!lists_waits(Some(&list(&["bash", "jobs"]))));

    let fixture = Fixture::new().await;
    let turn = fixture.jobs().of_turn(NewTurn {
        waits: false,
        ..fixture.new_turn(fixture.chat, None)
    });
    assert!(turn.are_there() && !turn.waits());
    let time = json!({"what": "time", "limit_secs": 1});
    fixture.wait(&turn, time).await.unwrap_err();
}

#[tokio::test]
async fn whoever_stops_a_wait_is_obeyed_and_the_chat_hears_of_it() {
    let fixture = Fixture::new().await;
    let dispatcher = tokio::spawn(message_dispatcher::run(fixture.state.clone()));
    let turn = fixture.own_turn();
    let long = || json!({"what": "time", "limit_secs": 600});
    let number = fixture.waits(&turn, long()).await;
    let stop = format!("/v1/jobs/{number}/stop");
    let (_, stopped) = fixture.request("POST", &stop, Value::Null).await;
    assert_eq!(stopped["job"]["state"], "stopped");
    assert!(!fixture.is_due().await, "nobody goes on with it");
    let note = fixture.told().await.unwrap();
    assert!(
        note.contains("`wait_for 10 min 0 s`, was stopped"),
        "{note}"
    );

    // The model does not wait any more.
    let number = fixture.waits(&turn, long()).await;
    let said = turn.stop("stop", number).await.unwrap();
    assert!(said.contains("was stopped"), "{said}");
    turn.saved(&[tool_result("stop", &AgentToolResult::text(said))])
        .await;
    assert_eq!(fixture.told().await, None);

    // `/stop` where no turn runs.
    let number = fixture.waits(&turn, long()).await;
    let chat = json!({"session_id": fixture.chat});
    fixture.request("POST", "/v1/messages/cancel", chat).await;
    assert_eq!(fixture.ended(number).await.state, JobState::Stopped);
    dispatcher.abort();

    // The device is gone, also when that happened while no daemon ran.
    let of_device = fixture.jobs().of_turn(NewTurn {
        device: Some("phone".into()),
        ..fixture.new_turn(fixture.chat, None)
    });
    let number = fixture.waits(&of_device, long()).await;
    let kept = fixture.waits(&turn, long()).await;
    fixture.jobs().stop_without(|_| false);
    assert_eq!(fixture.ended(number).await.state, JobState::Stopped);
    assert_eq!(fixture.job(kept).await.unwrap().state, JobState::Running);
}

/// The turn was stopped while its call was saving the wait.
#[tokio::test]
async fn a_call_that_is_dropped_leaves_no_wait() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    for _ in 0..20 {
        let time = json!({"what": "time", "limit_secs": 600});
        let _ = timeout(Duration::from_millis(1), fixture.wait(&turn, time)).await;
    }
    // Some calls were faster, and those have told their chat.
    let told: HashSet<_> = {
        let told = lock(&turn.told);
        told.gone_on.iter().map(|gone| gone.job.id).collect()
    };
    wait_for("the end of the dropped calls", async || {
        let left = fixture.jobs().with_store(|store| store.running_jobs());
        let left = left.await.unwrap();
        left.iter().all(|job| told.contains(&job.id)).then_some(())
    })
    .await;
}

#[tokio::test]
async fn waits_and_commands_share_one_limit() {
    let fixture = Fixture::new().await;
    let turn = fixture.own_turn();
    let time = || json!({"what": "time", "limit_secs": 600});
    fixture.command(&turn, "sleep 60").await;
    for _ in 1..MAX_JOBS {
        fixture.waits(&turn, time()).await;
    }
    let refused = fixture.wait(&turn, time()).await.unwrap_err();
    assert!(refused.contains("64 jobs of this chat"), "{refused}");
}
