//! Rules of sections 7 and 9 to 11 of the Stage A manifest that no other test of
//! the supervisor pins down one by one.

use super::*;

const HELLO: &str = r#"printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["daemon_started"],"resume":null}'"#;

fn session_created(dispatcher: &LifecycleDispatcher) {
    dispatcher.publish(LifecycleSource::ExplicitSessionCreated {
        succeeded: true,
        scope: dispatcher.source_scope(None, Some(Uuid::new_v4()), None, None, None),
        stamp: crate::extension_lifecycle::event_stamp(),
        title: String::new(),
        cwd: String::new(),
    });
}

/// Section 9.2: which place of a service leads to which reason for a reset.
#[test]
fn every_reason_for_a_reset_has_its_own_rule() {
    let (boot, epoch) = (Uuid::new_v4(), Uuid::new_v4());
    let dispatcher = LifecycleDispatcher::new(boot, HashSet::new());
    for _ in 0..5 {
        session_created(&dispatcher);
    }
    let floor = Sequence(1);
    let everywhere = ActivationScope {
        global: true,
        projects: HashSet::new(),
    };
    let kinds = [LifecycleEventKind::SessionStarted];
    let eligible = eligible_events(&dispatcher.attach(), &everywhere, &kinds, floor);
    // The oldest is gone from the history, and one between never was for this service.
    let kept = |sequences: &[u64]| -> Vec<LifecycleEvent> {
        let kept = eligible.iter();
        kept.filter(|event| sequences.contains(&event.sequence.0))
            .cloned()
            .collect()
    };
    for (boot_of_place, epoch_of_place, after, history, reason) in [
        (
            Uuid::new_v4(),
            epoch,
            3,
            &[2, 3, 4, 5][..],
            ResetReason::BootChanged,
        ),
        (
            boot,
            Uuid::new_v4(),
            3,
            &[2, 3, 4, 5],
            ResetReason::ActivationChanged,
        ),
        (
            boot,
            epoch,
            0,
            &[2, 3, 4, 5],
            ResetReason::ActivationChanged,
        ),
        (boot, epoch, 2, &[3, 4, 5], ResetReason::RetentionExceeded),
        (boot, epoch, 3, &[2, 4, 5], ResetReason::InvalidCursor),
        (boot, epoch, 99, &[2, 3, 4, 5], ResetReason::InvalidCursor),
    ] {
        let place = ResumeCursor {
            daemon_boot_id: boot_of_place,
            activation_epoch: epoch_of_place,
            after_sequence: Sequence(after),
        };
        let (reset, replay) = replay_plan(Some(&place), boot, epoch, floor, &kept(history));
        let reset = reset.expect("a reset");
        assert_eq!(reset.reason, reason, "after {after}");
        assert_eq!(reset.oldest_available, Some(Sequence(history[0])));
        assert_eq!(reset.latest_available, Some(Sequence(5)));
        assert!(replay.is_empty());
    }

    let place = ResumeCursor {
        daemon_boot_id: boot,
        activation_epoch: epoch,
        after_sequence: Sequence(3),
    };
    let (reset, replay) = replay_plan(Some(&place), boot, epoch, floor, &eligible);
    assert!(reset.is_none());
    let replay: Vec<_> = replay.iter().map(|event| event.sequence.0).collect();
    assert_eq!(replay, [4, 5]);
}

/// Section 9.2: lost events are told before a ping, as one range, and only the
/// newest ping counts. After a shutdown nothing follows.
#[test]
fn a_lag_goes_before_a_ping_and_nothing_after_a_shutdown() {
    let controls = ControlLane::default();
    let newest = Uuid::new_v4();
    controls.ping(Uuid::new_v4());
    controls.lag(Sequence(10), Sequence(12), 3, false);
    controls.ping(newest);
    controls.lag(Sequence(8), Sequence(20), 5, true);
    let Some(HostControl::Lag(lag)) = controls.pop() else {
        panic!("the lag comes first");
    };
    assert_eq!((lag.first_lost, lag.last_lost), (Sequence(8), Sequence(20)));
    assert_eq!((lag.lost_count, lag.replay_available), (8, true));
    let Some(HostControl::Ping(ping)) = controls.pop() else {
        panic!("the ping comes second");
    };
    assert_eq!(ping.nonce, newest);
    assert!(controls.pop().is_none());

    controls.shutdown(ShutdownReason::Disabled);
    controls.ping(Uuid::new_v4());
    controls.lag(Sequence(30), Sequence(30), 1, true);
    controls.reset(reset_frame(ResetReason::InvalidCursor, &[]));
    assert!(matches!(controls.pop(), Some(HostControl::Shutdown(_))));
    assert!(controls.pop().is_none());
}

/// Section 10.4: five failures within a minute open the circuit. Older ones do not
/// count, and five healthy minutes begin the waits again.
#[test]
fn old_failures_and_a_long_healthy_time_are_forgiven() {
    let begun = tokio::time::Instant::now();
    let at = |seconds| begun + Duration::from_secs(seconds);
    let fails = |history: &mut RestartHistory, now, healthy_for| {
        history.failed(now, healthy_for, RuntimeReason::UnexpectedExit)
    };

    let mut history = RestartHistory::default();
    for (second, delay) in [(0, 250), (1, 500), (2, 1_000), (3, 2_000)] {
        let wait = fails(&mut history, at(second), Duration::ZERO);
        assert_eq!(wait, Some(Duration::from_millis(delay)));
    }
    // The first is older than a minute by now, so this is the fourth.
    let wait = fails(&mut history, at(61), Duration::ZERO);
    assert_eq!(wait, Some(Duration::from_secs(4)));
    let almost = STABLE_RESET - Duration::from_millis(1);
    let wait = fails(&mut history, at(400), almost);
    assert_eq!(wait, Some(Duration::from_secs(8)));
    for wait in [250, 500, 1_000, 2_000] {
        let healthy_for = if wait == 250 {
            STABLE_RESET
        } else {
            Duration::ZERO
        };
        let waits = fails(&mut history, at(401), healthy_for);
        assert_eq!(waits, Some(Duration::from_millis(wait)));
    }
    assert!(!history.circuit_open);
    assert_eq!(fails(&mut history, at(461), Duration::ZERO), None);
    assert!(history.circuit_open);
    assert_eq!(history.blocked_reason, Some(RuntimeReason::UnexpectedExit));
    assert_eq!(history.restart_count, 11);
}

/// Runs a service without a restart until Ocean gives it up. Returns why, and
/// whether the file "ready" was written by then.
async fn given_up(
    script: &str,
    lifecycle: Arc<LifecycleDispatcher>,
    change: impl FnOnce(&mut ServiceActivation),
) -> (Option<RuntimeReason>, bool) {
    let (temp, mut activation) = executable_fixture(script);
    install_fixture_store(&temp, &mut activation);
    activation.startup_timeout = Duration::from_secs(30);
    change(&mut activation);
    let state = activation.config_dir.join("extensions/state/example.noop");
    let status = RuntimeStatusCache::default();
    let run = run_service_a2b(
        activation,
        lifecycle,
        CancellationToken::new(),
        status.clone(),
    );
    let ended = tokio::time::timeout(Duration::from_secs(60), run).await;
    assert!(ended.expect("Ocean waits for it").is_none());
    let row = status.snapshot().pop().unwrap();
    assert_eq!((row.state, row.pid), (RuntimeState::Unhealthy, None));
    let left = fs::read_dir(state.join("tmp/lifecycle")).unwrap();
    assert_eq!(left.count(), 0, "its temporary folder is left");
    (row.reason, state.join("data/ready").exists())
}

fn quiet() -> Arc<LifecycleDispatcher> {
    LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new())
}

/// Sections 7.1 and 7.2: a service introduces itself once, in time, in the version
/// that Ocean speaks, and asks for no more than its manifest says.
#[tokio::test]
async fn a_wrong_introduction_ends_the_service() {
    let introduced = |hello: &str, then: &str| {
        format!(
            "#!/bin/sh\nread -r hello\n{hello}\nread -r ready\ncase $ready in *'\"ready\"'*) printf ready > \"$HOME/ready\" ;; esac\n{then}\nwhile read -r frame; do :; done\n"
        )
    };
    let wider = HELLO.replace(
        "[\"daemon_started\"]",
        "[\"daemon_started\",\"turn_started\"]",
    );
    let newer = HELLO.replace("\"version\":1", "\"version\":2");
    for (script, was_ready) in [
        (introduced(HELLO, HELLO), true),
        (introduced(&wider, ""), false),
        (introduced(&newer, ""), false),
    ] {
        let ended = given_up(&script, quiet(), |_| ()).await;
        let reason = Some(RuntimeReason::ProtocolViolation);
        assert_eq!(ended, (reason, was_ready), "{script}");
    }
    let late = introduced(&format!("sleep 30\n{HELLO}"), "");
    let ended = given_up(&late, quiet(), |activation| {
        activation.startup_timeout = Duration::from_millis(300);
    });
    let reason = Some(RuntimeReason::StartupTimeout);
    assert_eq!(ended.await, (reason, false));
}

/// Section 7.2: a service listens. It can neither tell Ocean of an event nor ask it
/// to do anything.
#[tokio::test]
async fn a_service_cannot_publish_or_give_an_order() {
    for frame in [
        r#""event","daemon_boot_id":"00000000-0000-4000-8000-000000000000","sequence":"9","event_id":"00000000-0000-4000-8000-000000000001","occurred_at":"2026-07-27T18:00:00.000Z","kind":"turn_started","scope":{"project_id":null,"session_id":null,"turn_id":null,"request_id":null,"tool_call_id":null,"permission_id":null},"metadata":{}"#,
        r#""cancel","request_id":"00000000-0000-4000-8000-000000000002""#,
        r#""subscribe","subscriptions":["turn_started"]"#,
    ] {
        let lifecycle = quiet();
        session_created(&lifecycle);
        let script = format!(
            "#!/bin/sh\nread -r hello\n{HELLO}\nread -r ready\nprintf ready > \"$HOME/ready\"\nprintf '%s\\n' '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":{frame}}}'\nwhile read -r frame; do :; done\n"
        );
        let ended = given_up(&script, Arc::clone(&lifecycle), |_| ()).await;
        let reason = Some(RuntimeReason::ProtocolViolation);
        assert_eq!(ended, (reason, true), "{frame}");
        assert_eq!(lifecycle.attach().retained.len(), 1, "{frame}");
    }
}

/// Section 11.4.
#[tokio::test]
async fn a_service_without_its_secret_is_never_started() {
    let script = "#!/bin/sh\nprintf ready > \"$HOME/ready\"\n";
    let ended = given_up(script, quiet(), |activation| {
        activation.secret_bindings = vec![SecretBinding {
            target_env: "TOKEN".to_owned(),
            reference: "env:OCEAN_TEST_ABSENT_SECRET".to_owned(),
        }];
    });
    assert_eq!(ended.await, (Some(RuntimeReason::SecretMissing), false));
}

/// Section 9.2: 256 frames or 1 MiB wait for a service. The rest becomes one lag,
/// which says whether the events can still be read again.
#[tokio::test]
async fn what_does_not_fit_the_queue_is_told_as_one_lag() {
    let dispatcher = quiet();
    let everywhere = ActivationScope {
        global: true,
        projects: HashSet::new(),
    };
    let kinds = [LifecycleEventKind::SessionStarted];
    // What is queued, and the lag, after `events` events beside `waiting` bytes.
    let feed = async |waiting: usize, events: u64| {
        let attach = dispatcher.attach();
        let (tx, mut rx) = mpsc::channel(OUTBOUND_MAX_MESSAGES);
        let controls = Arc::new(ControlLane::default());
        let cancel = CancellationToken::new();
        let feeder = tokio::spawn(feed_live_events(
            Arc::clone(&dispatcher),
            attach.live,
            attach.boundary,
            everywhere.clone(),
            kinds.to_vec(),
            tx,
            Arc::new(AtomicUsize::new(waiting)),
            Arc::clone(&controls),
            cancel.clone(),
        ));
        for _ in 0..events {
            session_created(&dispatcher);
        }
        let queue = OUTBOUND_MAX_MESSAGES as u64;
        let fits = if waiting == 0 { queue.min(events) } else { 0 };
        wait_until("every event is queued or lost", || {
            controls.lag_total.load(Ordering::Relaxed) == events - fits
        })
        .await;
        cancel.cancel();
        feeder.await.unwrap();
        let mut queued = Vec::new();
        while let Ok(event) = rx.try_recv() {
            queued.push(event.event.sequence.0);
        }
        let Some(HostControl::Lag(lag)) = controls.pop() else {
            panic!("a lag");
        };
        assert!(controls.pop().is_none());
        (queued, lag)
    };

    let (queued, lag) = feed(0, 300).await;
    assert_eq!(queued, (1..=256).collect::<Vec<_>>());
    assert_eq!(
        (lag.first_lost, lag.last_lost),
        (Sequence(257), Sequence(300))
    );
    assert_eq!((lag.lost_count, lag.replay_available), (44, true));

    let (queued, lag) = feed(OUTBOUND_MAX_BYTES - 1, 1).await;
    assert_eq!(queued, Vec::<u64>::new());
    assert_eq!((lag.first_lost, lag.lost_count), (Sequence(301), 1));
    let full = AtomicUsize::new(OUTBOUND_MAX_BYTES - 512);
    assert!(!try_reserve_bytes(&full, 513));
    assert!(try_reserve_bytes(&full, 512));

    // It can be read again until newer events take its place.
    for _ in 0..crate::extension_lifecycle::BOOT_RING_MAX_EVENTS {
        session_created(&dispatcher);
    }
    let again = |scope: &ActivationScope, kind, first, last| {
        dispatcher.replay_available(scope, &[kind], first, last)
    };
    let session = LifecycleEventKind::SessionStarted;
    let latest = dispatcher.current_sequence();
    assert!(again(&everywhere, session, latest, latest));
    assert!(!again(&everywhere, session, Sequence(257), Sequence(300)));
    assert!(!again(
        &everywhere,
        LifecycleEventKind::TurnStarted,
        latest,
        latest
    ));
    let elsewhere = ActivationScope {
        global: false,
        projects: HashSet::from([Uuid::new_v4()]),
    };
    assert!(!again(&elsewhere, session, latest, latest));
}

/// Section 9.2: two seconds are the limit of one frame, not of a slow service that
/// takes one after the other. The manifest does not say which of the two it means.
#[tokio::test(start_paused = true)]
async fn each_frame_has_two_seconds_of_its_own() {
    let frame = serde_json::json!({"payload": "x"});
    let length = encode_frame(&frame).unwrap().len();
    let (mut host, mut service) = tokio::io::duplex(1);
    let slow = tokio::spawn(async move {
        let mut taken = vec![0; length];
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            service.read_exact(&mut taken).await.unwrap();
        }
        service
    });
    let begun = tokio::time::Instant::now();
    for _ in 0..4 {
        write_frame(&mut host, &frame).await.unwrap();
    }
    assert_eq!(begun.elapsed(), Duration::from_secs(6));
    let _service = slow.await.unwrap();
    let begun = tokio::time::Instant::now();
    assert!(write_frame(&mut host, &frame).await.is_err());
    assert_eq!(begun.elapsed(), WRITE_TIMEOUT);
}

/// Section 11.2: a service runs in the folder that was checked, also when another
/// one has its name by then.
#[tokio::test]
async fn a_replaced_package_folder_is_not_where_the_service_runs() {
    let (temp, mut activation) = executable_fixture("#!/bin/sh\ncat proof > \"$HOME/proof\"\n");
    fs::write(activation.package_path.join("proof"), "checked").unwrap();
    install_fixture_store(&temp, &mut activation);
    let roots = assigned_roots(
        &activation.config_dir,
        &activation.package_id,
        &activation.service_id,
        Uuid::new_v4(),
    )
    .unwrap();
    let package = &activation.package_path;
    fs::rename(package, temp.path().join("checked")).unwrap();
    fs::create_dir(package).unwrap();
    fs::write(package.join("proof"), "replaced").unwrap();
    let mut service = spawn_service(&activation, &roots, &[]).unwrap();
    assert!(service.wait().await.unwrap().success());
    let proof = activation
        .config_dir
        .join("extensions/state/example.noop/data/proof");
    assert_eq!(fs::read_to_string(proof).unwrap(), "checked");
}
