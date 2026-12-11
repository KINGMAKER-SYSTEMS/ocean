//! Daemon-only approved-mail dispatch. This module intentionally registers no
//! model tool or HTTP route. Sending is opt-in, requires a configured transport,
//! and uses ocean-store's atomic exact-draft/quota reservation.

use async_trait::async_trait;
use ocean_core::RoomMailDraftKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailSendRequest {
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub reply_to_thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailSendConfirmation {
    pub provider_delivery_id: String,
}

/// The same provider/mailbox object used by a daemon reader may implement this
/// daemon-only extension. It is never exposed through `RoomMailSource`.
#[async_trait]
pub(crate) trait RoomMailTransport: Send + Sync {
    fn mailbox_id(&self) -> &str;
    async fn send(&self, request: MailSendRequest) -> Result<MailSendConfirmation, ()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MailDispatchPolicy {
    /// Operator enable switch. False is the fail-closed default and stops all
    /// connector sends.
    pub connector_sends_enabled: bool,
    /// Per sending mailbox, across rooms, for a documented UTC calendar day.
    pub daily_cap: u32,
}

impl Default for MailDispatchPolicy {
    fn default() -> Self {
        Self {
            connector_sends_enabled: false,
            daily_cap: 0,
        }
    }
}

pub(crate) fn send_request(mail: ocean_store::ReservedRoomMail) -> MailSendRequest {
    let reply_to_thread_id = match mail.kind {
        RoomMailDraftKind::Reply { source_thread_id } => Some(source_thread_id),
        RoomMailDraftKind::Compose => None,
    };
    MailSendRequest {
        recipient: mail.recipient,
        subject: mail.subject,
        body: mail.body,
        reply_to_thread_id,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::Utc;
    use ocean_core::{RoomKey, RoomMailDraftDecision, RoomMailDraftKind};
    use ocean_store::{
        ActivationPolicy, AuthorizeAgentInput, ContextPolicy, MailDraftDecisionOutcome,
        MemoryScope, RoomMailDraftInput, RoomStore, SqliteRoomStore,
    };

    use super::*;
    use crate::persistent_rooms::{
        dispatch_approved_room_mail, MailDispatchOutcome, RoomStoreHandle,
    };

    #[derive(Default)]
    struct FakeTransport {
        sent: Mutex<Vec<MailSendRequest>>,
        fail: bool,
    }

    #[async_trait]
    impl RoomMailTransport for FakeTransport {
        fn mailbox_id(&self) -> &str {
            "mailbox@example.test"
        }
        async fn send(&self, request: MailSendRequest) -> Result<MailSendConfirmation, ()> {
            self.sent.lock().unwrap().push(request);
            if self.fail {
                Err(())
            } else {
                Ok(MailSendConfirmation {
                    provider_delivery_id: "provider-1".into(),
                })
            }
        }
    }

    fn authority() -> AuthorizeAgentInput {
        AuthorizeAgentInput {
            agent_member_id: "kobe".into(),
            agent_package_id: "pkg.kobe".into(),
            agent_definition_digest: "sha256:def".into(),
            agent_definition_revision: None,
            display_name: "Kobe".into(),
            owner_member_id: "owner".into(),
            authorized_by: "operator".into(),
            activation_policy: ActivationPolicy::default(),
            context_policy: ContextPolicy::default(),
            memory_scope: MemoryScope::default(),
            requested_capabilities: vec![],
            room_capability_grants: vec![],
            decision_id: "agent-decision".into(),
            request_digest: "agent-digest".into(),
        }
    }

    fn setup(
        kind: RoomMailDraftKind,
        decision: RoomMailDraftDecision,
    ) -> (RoomStoreHandle, RoomKey, String) {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let room = RoomKey::new("mail-room");
        store
            .create(room.clone(), "Mail", None, Utc::now())
            .unwrap();
        store
            .authorize_room_agent(&room, authority(), Utc::now())
            .unwrap();
        let version = store
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    draft_id: "draft".into(),
                    agent_member_id: "kobe".into(),
                    run_id: "run".into(),
                    kind,
                    recipient: "to@example.test".into(),
                    subject: "Full subject".into(),
                    body: "Full body, second line".into(),
                },
                Utc::now(),
            )
            .unwrap();
        let card = ocean_store::room_mail_draft_card_of(&version);
        assert!(matches!(
            store
                .decide_room_mail_draft(&room, &card, decision, "owner", "operator", Utc::now())
                .unwrap(),
            MailDraftDecisionOutcome::Decided(_)
        ));
        (Arc::new(Mutex::new(store)), room, version.version_id)
    }

    #[tokio::test]
    async fn approved_fake_send_is_fail_closed_by_default_and_preserves_reply() {
        let (rooms, room, version) = setup(
            RoomMailDraftKind::Reply {
                source_thread_id: "thread-read-1".into(),
            },
            RoomMailDraftDecision::Approve,
        );
        let fake = FakeTransport::default();
        assert_eq!(
            dispatch_approved_room_mail(
                &rooms,
                Some(&fake),
                MailDispatchPolicy::default(),
                &room,
                "draft",
                &version,
            )
            .await
            .unwrap(),
            MailDispatchOutcome::Disabled
        );
        assert!(fake.sent.lock().unwrap().is_empty());

        let enabled = MailDispatchPolicy {
            connector_sends_enabled: true,
            daily_cap: 2,
        };
        assert_eq!(
            dispatch_approved_room_mail(&rooms, Some(&fake), enabled, &room, "draft", &version,)
                .await
                .unwrap(),
            MailDispatchOutcome::Confirmed
        );
        let sent = fake.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].reply_to_thread_id.as_deref(), Some("thread-read-1"));
        assert_eq!(sent[0].recipient, "to@example.test");
        assert_eq!(sent[0].subject, "Full subject");
        assert_eq!(sent[0].body, "Full body, second line");
    }

    #[tokio::test]
    async fn rejection_supersession_cap_unconfigured_and_duplicates_never_send() {
        let enabled = MailDispatchPolicy {
            connector_sends_enabled: true,
            daily_cap: 1,
        };
        let fake = FakeTransport::default();
        let (rejected, room, version) =
            setup(RoomMailDraftKind::Compose, RoomMailDraftDecision::Reject);
        assert_eq!(
            dispatch_approved_room_mail(&rejected, Some(&fake), enabled, &room, "draft", &version)
                .await
                .unwrap(),
            MailDispatchOutcome::Refused
        );
        assert_eq!(
            dispatch_approved_room_mail(&rejected, None, enabled, &room, "draft", &version)
                .await
                .unwrap(),
            MailDispatchOutcome::Unconfigured
        );
        assert!(fake.sent.lock().unwrap().is_empty());

        let (rooms, room, version) =
            setup(RoomMailDraftKind::Compose, RoomMailDraftDecision::Approve);
        // A later immutable version supersedes the approved version.
        rooms
            .lock()
            .unwrap()
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    draft_id: "draft".into(),
                    agent_member_id: "kobe".into(),
                    run_id: "run-2".into(),
                    kind: RoomMailDraftKind::Compose,
                    recipient: "other@example.test".into(),
                    subject: "Changed".into(),
                    body: "Changed".into(),
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!(
            dispatch_approved_room_mail(&rooms, Some(&fake), enabled, &room, "draft", &version)
                .await
                .unwrap(),
            MailDispatchOutcome::Refused
        );

        let (rooms, room, version) =
            setup(RoomMailDraftKind::Compose, RoomMailDraftDecision::Approve);
        assert_eq!(
            dispatch_approved_room_mail(&rooms, Some(&fake), enabled, &room, "draft", &version)
                .await
                .unwrap(),
            MailDispatchOutcome::Confirmed
        );
        assert_eq!(
            dispatch_approved_room_mail(&rooms, Some(&fake), enabled, &room, "draft", &version)
                .await
                .unwrap(),
            MailDispatchOutcome::AlreadyAttempted
        );
        let second = rooms
            .lock()
            .unwrap()
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    draft_id: "second".into(),
                    agent_member_id: "kobe".into(),
                    run_id: "run-2".into(),
                    kind: RoomMailDraftKind::Compose,
                    recipient: "two@example.test".into(),
                    subject: "Two".into(),
                    body: "Two".into(),
                },
                Utc::now(),
            )
            .unwrap();
        let card = ocean_store::room_mail_draft_card_of(&second);
        rooms
            .lock()
            .unwrap()
            .decide_room_mail_draft(
                &room,
                &card,
                RoomMailDraftDecision::Approve,
                "owner",
                "operator",
                Utc::now(),
            )
            .unwrap();
        assert_eq!(
            dispatch_approved_room_mail(
                &rooms,
                Some(&fake),
                enabled,
                &room,
                "second",
                &second.version_id
            )
            .await
            .unwrap(),
            MailDispatchOutcome::CapReached
        );
        assert_eq!(fake.sent.lock().unwrap().len(), 1);

        let (rooms, room, version) =
            setup(RoomMailDraftKind::Compose, RoomMailDraftDecision::Approve);
        let ambiguous = FakeTransport {
            fail: true,
            ..FakeTransport::default()
        };
        assert_eq!(
            dispatch_approved_room_mail(
                &rooms,
                Some(&ambiguous),
                enabled,
                &room,
                "draft",
                &version
            )
            .await
            .unwrap(),
            MailDispatchOutcome::ProviderOutcomeUnknown
        );
        assert_eq!(
            dispatch_approved_room_mail(
                &rooms,
                Some(&ambiguous),
                enabled,
                &room,
                "draft",
                &version
            )
            .await
            .unwrap(),
            MailDispatchOutcome::AlreadyAttempted
        );
        assert_eq!(ambiguous.sent.lock().unwrap().len(), 1);
    }
}
