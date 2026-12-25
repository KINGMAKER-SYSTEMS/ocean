//! A turn waits for its folder before it and its hooks do anything there.
use super::step_hooks::{hook, Fixture};
use super::*;
use crate::dead_disk::DeadDisk;
use serde_json::json;
use std::time::Duration;

const FOREVER: Duration = Duration::from_secs(60);

/// A chat whose project is on a disk of its own.
struct Chat {
    fixture: Fixture,
    lease: SessionOperationLease,
    turn: RequestId,
    silence: Duration,
    disk: Option<DeadDisk>,
    cancel: CancellationToken,
}

impl Chat {
    /// The model writes a file and is done.
    async fn new(settings: impl Fn(&Fixture) -> String, answers_after: Duration) -> Self {
        let fixture = Fixture::that_writes("");
        fixture.settings(&settings(&fixture));
        let folder = fixture.project().display().to_string();
        let lease = fixture.runtime.session_operation(SessionId::new_v4());
        Self {
            lease: lease.await,
            turn: RequestId::new_v4(),
            silence: Duration::from_millis(50),
            disk: Some(DeadDisk::slow(folder.leak(), answers_after)),
            cancel: CancellationToken::new(),
            fixture,
        }
    }

    /// Run the turn as the daemon does, and return the phases that everybody saw as well.
    async fn run(&self) -> (PromptResponse, Vec<&'static str>) {
        let runtime = &self.fixture.runtime;
        let mut request = self.fixture.request("go", Some(self.lease.session_id()));
        request.request_id = Some(self.turn);
        let client = request.client_type.clone();
        let (agent, cwd) = (Some("builder".to_owned()), &request.cwd);
        runtime
            .record_new_provenanced_turn_started_with_lease(
                &self.lease,
                self.turn,
                "go",
                cwd,
                client,
                agent,
                false,
                None,
                None,
                None,
            )
            .unwrap();
        let hooks = &runtime.turn_hooks;
        let notices = hooks.notices(self.turn, self.lease.session_id(), self.silence);
        let (sink, mut events) = mpsc::unbounded_channel();
        let control = PromptControl::yolo(true)
            .with_cancel(self.cancel.clone())
            .with_notices(Some(notices))
            .with_event_sink(sink);
        let turn = runtime.prompt_with_lease(request, control, &self.lease);
        let response = tokio::time::timeout(Duration::from_secs(60), turn);
        let response = response.await.expect("the turn ends");
        let mut phases = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let AgentEvent::ProviderWaiting { phase, .. } = event {
                phases.push(phase.as_str());
            }
        }
        (response, phases)
    }

    /// Returns once everybody can see that the turn waits for its disk.
    async fn waits(&self) {
        let limit = tokio::time::timeout(Duration::from_secs(60), async {
            let signs = || self.fixture.runtime.turn_signs(self.turn);
            while !signs().is_some_and(|signs| signs.waits_for_disk) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        limit.await.expect("the turn waits");
    }
}

/// A hook that has to check the message would refuse the turn if it ran before the disk
/// answers, or while it does not.
#[tokio::test]
async fn a_turn_and_its_hooks_wait_for_the_disk() {
    let settings = |fixture: &Fixture| {
        let checks = hook("UserPromptSubmit", "touch checked") + "on_failure = 'block'\n";
        checks + &fixture.listener("Notification")
    };
    let mut chat = Chat::new(settings, FOREVER).await;
    let disk = chat.disk.take().unwrap();
    let owner = async {
        chat.waits().await;
        let told = chat.fixture.wait_for(1).await;
        assert_eq!(told[0]["notification_type"], "silent");
        assert!(!chat.fixture.project().join("checked").exists());
        assert_eq!(disk.looks().0, 1, "all of them ask once");
        drop(disk);
    };
    let ((response, phases), ()) = tokio::join!(chat.run(), owner);
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(phases, ["folder", "over"]);
    assert!(chat.fixture.project().join("checked").exists());
    assert!(chat.fixture.wrote());
}

/// Its hooks are told, although their folder says nothing either.
#[tokio::test]
async fn a_turn_that_waits_for_its_disk_can_be_stopped() {
    let settings = |fixture: &Fixture| fixture.listener("TurnEnd");
    let chat = Chat::new(settings, FOREVER).await;
    let owner = async {
        chat.waits().await;
        chat.cancel.cancel();
    };
    let ((response, phases), ()) = tokio::join!(chat.run(), owner);
    assert_eq!(
        (&*response.stop_reason, &*phases),
        ("cancelled", &["folder"][..])
    );
    let Chat {
        fixture,
        lease,
        disk,
        ..
    } = chat;
    drop(lease);
    let told = fixture.wait_for(1).await;
    assert_eq!(told[0]["outcome"], "cancelled");
    assert_eq!(told[0]["cwd"], json!(fixture.project()));
    assert!(!fixture.wrote());
    drop(disk);
}

/// Nobody hears of a disk that only has to wake up, and nothing fails because of it.
#[tokio::test]
async fn a_disk_that_wakes_up_is_not_worth_a_word() {
    let settings = |fixture: &Fixture| {
        let checks = hook("UserPromptSubmit", "touch checked") + "on_failure = 'block'\n";
        checks + "timeout_secs = 1\n" + &fixture.listener("Notification")
    };
    let mut chat = Chat::new(settings, Duration::from_secs(5)).await;
    chat.silence = FOREVER;
    let (response, phases) = chat.run().await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!((phases, chat.fixture.told()), (vec![], vec![]));
    assert!(chat.fixture.project().join("checked").exists());
    assert!(chat.fixture.wrote());
}
