//! Opaque, admission-scoped read-only access to one Room agent's mailbox.
//!
//! The daemon owns persistence, credential resolution, and authorization. This
//! module owns only the agent-facing read tools and the typed seam that keeps a
//! model or tool call from selecting a Room, an agent, an authority generation,
//! or a mailbox — and from writing, sending, deleting, or modifying anything.
//!
//! # Provider contract
//!
//! The target provider and its authentication contract are confirmed by the
//! mailbox operator before any adapter is chosen, so this module defines the
//! provider-neutral operations (`list-threads`, `read-message`, `search`) and
//! nothing else. Every result carries the provider's own sender, subject, date,
//! and a stable source id or link exactly as the provider gave them. Ocean
//! never invents, rewrites, or infers those fields.
//!
//! # Three outcomes, never confused
//!
//! - a result with zero items is `{"status":"ok","items":[]}` — the mailbox
//!   answered and there is nothing;
//! - a refused read (authority changed, credential unavailable, provider down)
//!   is a typed error carrying no content;
//! - a message id the provider does not know is the `not_found` error, distinct
//!   from both.
//!
//! # Secrets
//!
//! The provider receives the credential the daemon resolved; nothing the tool
//! returns, logs, or serializes carries it. A `MailMessage` has no field for a
//! recipient list, header block, or raw MIME, so a credential or routing detail
//! the provider echoes in those cannot reach a prompt through this module.

use std::sync::Arc;

use async_trait::async_trait;
use ocean_runtime::{
    types::{AgentTool, AgentToolResult, Concurrency},
    SharedTool,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub const MAIL_LIST_TOOL: &str = "room_mail_list";
pub const MAIL_READ_TOOL: &str = "room_mail_read";
pub const MAIL_SEARCH_TOOL: &str = "room_mail_search";

/// Every reserved mailbox tool name. An ambient provider's tool with one of
/// these names is stripped before the admitted handle's own tools are appended.
pub const MAIL_TOOL_NAMES: [&str; 3] = [MAIL_LIST_TOOL, MAIL_READ_TOOL, MAIL_SEARCH_TOOL];

const DEFAULT_PAGE_LIMIT: usize = 20;
const MAX_PAGE_LIMIT: usize = 50;
/// Most characters of a message body returned to the model.
pub const MAX_BODY_CHARS: usize = 20_000;
/// Most characters of any single header field returned to the model.
const MAX_HEADER_CHARS: usize = 998;
const MAX_SEARCH_QUERY_CHARS: usize = 200;

/// Admission evidence required to mint a mailbox reader. Identical to the
/// history admission — the same binding admits both — so one implementation
/// serves both handles.
pub use crate::room_history::RoomHistoryAdmission as RoomMailAdmission;

/// Immutable scope passed to the daemon-owned backend on every call.
#[derive(Clone, PartialEq, Eq)]
pub struct RoomMailScope {
    room_key: String,
    agent_member_id: String,
    generation: u64,
}

impl std::fmt::Debug for RoomMailScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomMailScope")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl RoomMailScope {
    pub fn room_key(&self) -> &str {
        &self.room_key
    }

    pub fn agent_member_id(&self) -> &str {
        &self.agent_member_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// One mailbox thread as the provider lists it. Every field is the provider's
/// own value; Ocean bounds length but never rewrites content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailThread {
    /// Stable provider thread id. Some providers use distinct thread and
    /// message ids, so this value cannot always be passed to
    /// [`RoomMailSource::read_message`]; use [`Self::latest_message_id`] for
    /// that, and search when a provider lists no readable message.
    pub id: String,
    pub subject: String,
    /// Most recent message date, exactly as the provider rendered it.
    pub last_date: String,
    pub senders: Vec<String>,
    pub message_count: u64,
    /// Provider link to the thread, when the provider offers one.
    pub link: Option<String>,
    /// Stable provider id of the thread's newest message, when the provider's
    /// listing carries one. This is the id `room_mail_read` accepts; it may
    /// differ from the thread's own id.
    pub latest_message_id: Option<String>,
}

/// One message as the provider returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailMessage {
    /// Stable provider id.
    pub id: String,
    pub thread_id: String,
    pub sender: String,
    pub subject: String,
    pub date: String,
    pub body: String,
    pub link: Option<String>,
}

/// A bounded, newest-first page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailPage<T> {
    pub items: Vec<T>,
    pub has_more: bool,
}

/// One bounded list request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailListRequest {
    limit: usize,
}

impl MailListRequest {
    pub fn limit(self) -> usize {
        self.limit
    }
}

/// One bounded search request. The query is passed through to the provider's
/// own search; Ocean does not filter, score, or rank results itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailSearchRequest {
    query: String,
    limit: usize,
}

impl MailSearchRequest {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn limit(self) -> usize {
        self.limit
    }
}

/// Fixed, content-free refusals safe to surface to the model. None carries a
/// provider message, credential hint, or mailbox address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomMailError {
    /// The binding generation or package digest the handle was minted under is
    /// no longer current, or admission was withdrawn mid-call.
    AuthorityChanged,
    /// No mailbox is bound to this Room agent, or its credential cannot be
    /// resolved on this node.
    Unavailable,
    /// The provider could not be reached or did not answer.
    ProviderUnavailable,
    /// The provider answered, but the id is not in this mailbox.
    NotFound,
    /// The provider's answer could not be understood.
    Internal,
}

impl RoomMailError {
    pub fn code(self) -> &'static str {
        match self {
            Self::AuthorityChanged => "room_mail_authority_changed",
            Self::Unavailable => "room_mail_unavailable",
            Self::ProviderUnavailable => "room_mail_provider_unavailable",
            Self::NotFound => "room_mail_not_found",
            Self::Internal => "room_mail_internal",
        }
    }
}

impl std::fmt::Display for RoomMailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for RoomMailError {}

/// Daemon-owned, read-only mailbox backend.
///
/// The backend receives the immutable scope minted into the handle plus one
/// bounded request. It receives no model-provided Room key, agent id, or
/// mailbox name, and it is asked to perform exactly the three read operations.
#[async_trait]
pub trait RoomMailSource: Send + Sync {
    async fn list_threads(
        &self,
        scope: &RoomMailScope,
        request: MailListRequest,
    ) -> Result<MailPage<MailThread>, RoomMailError>;

    async fn read_message(
        &self,
        scope: &RoomMailScope,
        message_id: &str,
    ) -> Result<MailMessage, RoomMailError>;

    async fn search(
        &self,
        scope: &RoomMailScope,
        request: MailSearchRequest,
    ) -> Result<MailPage<MailMessage>, RoomMailError>;
}

/// Opaque, non-serializable authority for one admitted mailbox reader.
///
/// Its fields are private and its only constructor is
/// [`AdmittedRoomMail::from_admission`], called exclusively through
/// `AgentRuntime::admit_room_mail`. There is no write, send, reply, forward,
/// delete, mark, or move operation on the handle or on [`RoomMailSource`].
#[derive(Clone)]
pub struct AdmittedRoomMail {
    scope: RoomMailScope,
    source: Arc<dyn RoomMailSource>,
}

impl std::fmt::Debug for AdmittedRoomMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdmittedRoomMail")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl AdmittedRoomMail {
    pub(crate) fn from_admission(
        admission: &impl RoomMailAdmission,
        source: Arc<dyn RoomMailSource>,
    ) -> anyhow::Result<Self> {
        let room_key = admission.admitted_room_key();
        let agent_member_id = admission.admitted_agent_member_id();
        anyhow::ensure!(!room_key.is_empty(), "room mail admission has no Room key");
        anyhow::ensure!(
            !agent_member_id.is_empty(),
            "room mail admission has no agent member"
        );
        anyhow::ensure!(
            admission.admitted_generation() > 0,
            "room mail admission has no authority generation"
        );
        Ok(Self {
            scope: RoomMailScope {
                room_key: room_key.to_string(),
                agent_member_id: agent_member_id.to_string(),
                generation: admission.admitted_generation(),
            },
            source,
        })
    }

    pub fn scope(&self) -> &RoomMailScope {
        &self.scope
    }

    /// The three reserved read tools. Names are reserved in the ambient toolset
    /// the same way `room_history` is.
    pub fn tools(&self) -> Vec<SharedTool> {
        vec![
            Arc::new(MailListTool {
                authority: self.clone(),
            }) as SharedTool,
            Arc::new(MailReadTool {
                authority: self.clone(),
            }) as SharedTool,
            Arc::new(MailSearchTool {
                authority: self.clone(),
            }) as SharedTool,
        ]
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailListArgs {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailReadArgs {
    message_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailSearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
}

fn clamp_limit(raw: Option<usize>) -> usize {
    raw.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT)
}

/// Bound one header or identifier field. Long values are cut on a char
/// boundary; the content before the cut is left exactly as the provider gave it.
fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect()
}

fn bounded_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() || id.chars().count() > MAX_HEADER_CHARS {
        return Err("invalid message_id".to_string());
    }
    Ok(id.to_string())
}

fn thread_json(thread: &MailThread) -> Value {
    json!({
        "id": truncate_chars(&thread.id, MAX_HEADER_CHARS),
        "subject": truncate_chars(&thread.subject, MAX_HEADER_CHARS),
        "last_date": truncate_chars(&thread.last_date, MAX_HEADER_CHARS),
        "senders": thread.senders.iter()
            .map(|sender| truncate_chars(sender, MAX_HEADER_CHARS))
            .collect::<Vec<_>>(),
        "message_count": thread.message_count.to_string(),
        "link": thread.link.as_deref().map(|link| truncate_chars(link, MAX_HEADER_CHARS)),
        // Readable message id, when the provider's listing carries one. Null
        // otherwise, never the thread id under a message id's name, so the
        // model is not handed a thread id and told it is a message id.
        "latest_message_id": thread.latest_message_id.as_deref()
            .map(|id| truncate_chars(id, MAX_HEADER_CHARS)),
    })
}

fn message_json(message: &MailMessage) -> Value {
    json!({
        "id": truncate_chars(&message.id, MAX_HEADER_CHARS),
        "thread_id": truncate_chars(&message.thread_id, MAX_HEADER_CHARS),
        "sender": truncate_chars(&message.sender, MAX_HEADER_CHARS),
        "subject": truncate_chars(&message.subject, MAX_HEADER_CHARS),
        "date": truncate_chars(&message.date, MAX_HEADER_CHARS),
        "body": truncate_chars(&message.body, MAX_BODY_CHARS),
        "link": message.link.as_deref().map(|link| truncate_chars(link, MAX_HEADER_CHARS)),
    })
}

fn page_json<T>(items: &[T], has_more: bool, limit: usize, render: impl Fn(&T) -> Value) -> Value {
    // Overflow is decided on the page the backend returned, before `take`:
    // a backend that hands back more than the bounded request with
    // `has_more: false` must not be reported as a complete page.
    let overflow = items.len() > limit;
    let items: Vec<Value> = items.iter().take(limit).map(&render).collect();
    json!({
        // `ok` with an empty `items` is a real "nothing here" from the
        // provider; a refusal is a typed error instead and never this shape.
        "status": "ok",
        "items": items,
        "has_more": has_more || overflow,
    })
}

struct MailListTool {
    authority: AdmittedRoomMail,
}

#[async_trait]
impl AgentTool for MailListTool {
    fn name(&self) -> &str {
        MAIL_LIST_TOOL
    }

    fn description(&self) -> &str {
        "List the newest threads of the mailbox bound to you in this Room. \
         Read-only. Every field is the provider's own value; cite sender, \
         subject and date exactly as returned. Pass a thread's \
         latest_message_id to room_mail_read; a thread id is not always a \
         readable message id. When a listed thread has no latest_message_id, \
         use room_mail_search to find its messages. An empty items list means \
         the mailbox is empty; an error means it could not be read — never \
         invent a message for either case. The Room, agent, mailbox and \
         authority are fixed by admission and cannot be selected in arguments."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_PAGE_LIMIT,
                    "description": "Threads to return (default 20, max 50)"
                }
            },
            "additionalProperties": false
        })
    }

    fn concurrency(&self) -> Concurrency {
        Concurrency::Shared
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let args: MailListArgs = serde_json::from_value(args)
            .map_err(|_| "invalid room_mail_list arguments".to_string())?;
        let limit = clamp_limit(args.limit);
        let page = self
            .authority
            .source
            .list_threads(&self.authority.scope, MailListRequest { limit })
            .await
            .map_err(|error| error.to_string())?;
        Ok(AgentToolResult::text(
            page_json(&page.items, page.has_more, limit, thread_json).to_string(),
        ))
    }
}

struct MailReadTool {
    authority: AdmittedRoomMail,
}

#[async_trait]
impl AgentTool for MailReadTool {
    fn name(&self) -> &str {
        MAIL_READ_TOOL
    }

    fn description(&self) -> &str {
        "Read one message of the mailbox bound to you in this Room by the \
         provider's message id, as returned by room_mail_search or as a \
         thread's latest_message_id in room_mail_list. Read-only. The sender, \
         subject, date and body are the provider's own values; quote them \
         exactly. room_mail_not_found means the id is not in this mailbox — do \
         not describe a message for it. The Room, agent, mailbox and authority \
         are fixed by admission."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_HEADER_CHARS,
                    "description": "The provider's stable message id"
                }
            },
            "required": ["message_id"],
            "additionalProperties": false
        })
    }

    fn concurrency(&self) -> Concurrency {
        Concurrency::Shared
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let args: MailReadArgs = serde_json::from_value(args)
            .map_err(|_| "invalid room_mail_read arguments".to_string())?;
        let message_id = bounded_id(&args.message_id)?;
        let message = self
            .authority
            .source
            .read_message(&self.authority.scope, &message_id)
            .await
            .map_err(|error| error.to_string())?;
        Ok(AgentToolResult::text(message_json(&message).to_string()))
    }
}

struct MailSearchTool {
    authority: AdmittedRoomMail,
}

#[async_trait]
impl AgentTool for MailSearchTool {
    fn name(&self) -> &str {
        MAIL_SEARCH_TOOL
    }

    fn description(&self) -> &str {
        "Search the mailbox bound to you in this Room with the provider's own \
         search. Read-only. Results carry the provider's message id, sender, \
         subject and date; cite them exactly and pass an id to room_mail_read. \
         An empty items list means the search matched nothing; an error means \
         the search could not run. The Room, agent, mailbox and authority are \
         fixed by admission."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_SEARCH_QUERY_CHARS,
                    "description": "The provider's search query"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_PAGE_LIMIT,
                    "description": "Messages to return (default 20, max 50)"
                }
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    fn concurrency(&self) -> Concurrency {
        Concurrency::Shared
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let args: MailSearchArgs = serde_json::from_value(args)
            .map_err(|_| "invalid room_mail_search arguments".to_string())?;
        let query = args.query.trim();
        if query.is_empty() || query.chars().count() > MAX_SEARCH_QUERY_CHARS {
            return Err("invalid room_mail_search query".to_string());
        }
        let limit = clamp_limit(args.limit);
        let page = self
            .authority
            .source
            .search(
                &self.authority.scope,
                MailSearchRequest {
                    query: query.to_string(),
                    limit,
                },
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(AgentToolResult::text(
            page_json(&page.items, page.has_more, limit, message_json).to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn clamp_limit_defaults_and_bounds_page_size() {
        assert_eq!(clamp_limit(None), DEFAULT_PAGE_LIMIT);
        assert_eq!(clamp_limit(Some(0)), 1);
        assert_eq!(clamp_limit(Some(MAX_PAGE_LIMIT + 1)), MAX_PAGE_LIMIT);
        assert_eq!(clamp_limit(Some(7)), 7);
    }

    #[test]
    fn truncate_chars_preserves_short_and_exact_values_and_cuts_long_ascii() {
        assert_eq!(truncate_chars("ab", 3), "ab");
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("abcd", 3), "abc");
    }

    #[test]
    fn truncate_chars_cuts_on_a_unicode_char_boundary() {
        let max_chars = 2;
        let truncated = truncate_chars("é🙂界", max_chars);
        assert_eq!(truncated, "é🙂");
        assert_eq!(truncated.chars().count(), max_chars);
    }

    #[test]
    fn bounded_id_trims_whitespace_and_rejects_blank_ids() {
        assert_eq!(
            bounded_id(" \tmessage-123\n ").as_deref(),
            Ok("message-123")
        );
        assert_eq!(bounded_id(""), Err("invalid message_id".into()));
        assert_eq!(bounded_id(" \t\n"), Err("invalid message_id".into()));
    }

    #[test]
    fn bounded_id_enforces_the_character_limit() {
        let at_limit = "é".repeat(MAX_HEADER_CHARS);
        let over_limit = format!("{at_limit}é");
        assert_eq!(bounded_id(&at_limit), Ok(at_limit));
        assert_eq!(bounded_id(&over_limit), Err("invalid message_id".into()));
    }

    struct TestAdmission;

    impl RoomMailAdmission for TestAdmission {
        fn admitted_room_key(&self) -> &str {
            "room-a"
        }

        fn admitted_agent_member_id(&self) -> &str {
            "agent-a"
        }

        fn admitted_generation(&self) -> u64 {
            7
        }
    }

    const SECRET: &str = "sk-mail-DO-NOT-LEAK-0123456789";

    fn thread(id: &str, subject: &str) -> MailThread {
        MailThread {
            id: id.into(),
            subject: subject.into(),
            last_date: "2026-12-02T09:15:00Z".into(),
            senders: vec!["Ada Lovelace <ada@example.test>".into()],
            message_count: 2,
            link: Some(format!("https://mail.example.test/t/{id}")),
            latest_message_id: Some(id.into()),
        }
    }

    fn message(id: &str, subject: &str) -> MailMessage {
        MailMessage {
            id: id.into(),
            thread_id: format!("thread-{id}"),
            sender: "Ada Lovelace <ada@example.test>".into(),
            subject: subject.into(),
            date: "2026-12-02T09:15:00Z".into(),
            body: format!("Body of {subject}.\n"),
            link: Some(format!("https://mail.example.test/m/{id}")),
        }
    }

    /// A fake provider that records the scope of every call and can be told to
    /// hold nothing, to refuse, or to change the generation it will honor.
    #[derive(Default)]
    struct FakeProvider {
        threads: Mutex<Vec<MailThread>>,
        messages: Mutex<Vec<MailMessage>>,
        calls: Mutex<Vec<(&'static str, RoomMailScope)>>,
        queries: Mutex<Vec<String>>,
        list_limits: Mutex<Vec<usize>>,
        honored_generation: AtomicU64,
        refusal: Mutex<Option<RoomMailError>>,
    }

    impl FakeProvider {
        fn stocked() -> Arc<Self> {
            let provider = Arc::new(Self::default());
            *provider.threads.lock().unwrap() = vec![
                thread("m-2", "Re: Invoice 4401"),
                thread("m-1", "Invoice 4401"),
            ];
            *provider.messages.lock().unwrap() = vec![
                message("m-2", "Re: Invoice 4401"),
                message("m-1", "Invoice 4401"),
            ];
            provider.honored_generation.store(7, Ordering::Release);
            provider
        }

        fn note(&self, op: &'static str, scope: &RoomMailScope) -> Result<(), RoomMailError> {
            self.calls.lock().unwrap().push((op, scope.clone()));
            if let Some(error) = *self.refusal.lock().unwrap() {
                return Err(error);
            }
            if scope.generation() != self.honored_generation.load(Ordering::Acquire) {
                return Err(RoomMailError::AuthorityChanged);
            }
            Ok(())
        }

        async fn run(&self, tool: &dyn AgentTool, args: Value) -> Result<AgentToolResult, String> {
            tool.execute("call", args).await
        }
    }

    #[async_trait]
    impl RoomMailSource for FakeProvider {
        async fn list_threads(
            &self,
            scope: &RoomMailScope,
            request: MailListRequest,
        ) -> Result<MailPage<MailThread>, RoomMailError> {
            self.note("list", scope)?;
            self.list_limits.lock().unwrap().push(request.limit());
            Ok(MailPage {
                items: self.threads.lock().unwrap().clone(),
                has_more: false,
            })
        }

        async fn read_message(
            &self,
            scope: &RoomMailScope,
            message_id: &str,
        ) -> Result<MailMessage, RoomMailError> {
            self.note("read", scope)?;
            self.messages
                .lock()
                .unwrap()
                .iter()
                .find(|message| message.id == message_id)
                .cloned()
                .ok_or(RoomMailError::NotFound)
        }

        async fn search(
            &self,
            scope: &RoomMailScope,
            request: MailSearchRequest,
        ) -> Result<MailPage<MailMessage>, RoomMailError> {
            self.note("search", scope)?;
            let query = request.query().to_ascii_lowercase();
            self.queries
                .lock()
                .unwrap()
                .push(request.query().to_string());
            Ok(MailPage {
                items: self
                    .messages
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|message| {
                        message.subject.to_ascii_lowercase().contains(&query)
                            || message.body.to_ascii_lowercase().contains(&query)
                    })
                    .cloned()
                    .take(request.limit())
                    .collect(),
                has_more: false,
            })
        }
    }

    fn text(result: &AgentToolResult) -> &str {
        result.content[0].as_text().unwrap()
    }

    fn tools(provider: Arc<FakeProvider>) -> Vec<SharedTool> {
        AdmittedRoomMail::from_admission(&TestAdmission, provider)
            .unwrap()
            .tools()
    }

    #[tokio::test]
    async fn all_three_operations_return_sourced_provider_data() {
        let provider = FakeProvider::stocked();
        let tools = tools(provider.clone());
        let by_name = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name() == name)
                .unwrap_or_else(|| panic!("{name} is missing"))
                .clone()
        };

        // list-threads: the provider's ids, subjects, dates, senders and links.
        let listed: Value = serde_json::from_str(text(
            &provider
                .run(&*by_name(MAIL_LIST_TOOL), json!({}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(listed["status"], "ok");
        assert_eq!(listed["items"][0]["id"], "m-2");
        assert_eq!(listed["items"][0]["subject"], "Re: Invoice 4401");
        assert_eq!(listed["items"][0]["last_date"], "2026-12-02T09:15:00Z");
        assert_eq!(
            listed["items"][0]["senders"][0],
            "Ada Lovelace <ada@example.test>"
        );
        assert_eq!(
            listed["items"][0]["link"],
            "https://mail.example.test/t/m-2"
        );
        // The listing names a message the read tool accepts.
        assert_eq!(listed["items"][0]["latest_message_id"], "m-2");

        // read-message: the exact message the id names.
        let read: Value = serde_json::from_str(text(
            &provider
                .run(&*by_name(MAIL_READ_TOOL), json!({"message_id": "m-1"}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(read["id"], "m-1");
        assert_eq!(read["thread_id"], "thread-m-1");
        assert_eq!(read["sender"], "Ada Lovelace <ada@example.test>");
        assert_eq!(read["subject"], "Invoice 4401");
        assert_eq!(read["date"], "2026-12-02T09:15:00Z");
        assert_eq!(read["body"], "Body of Invoice 4401.\n");
        assert_eq!(read["link"], "https://mail.example.test/m/m-1");

        // search: the provider's search, with its query handed through.
        let found: Value = serde_json::from_str(text(
            &provider
                .run(&*by_name(MAIL_SEARCH_TOOL), json!({"query": "Invoice"}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(found["status"], "ok");
        assert_eq!(found["items"].as_array().unwrap().len(), 2);
        assert_eq!(
            found["items"][0]["sender"],
            "Ada Lovelace <ada@example.test>"
        );
        assert_eq!(provider.queries.lock().unwrap().as_slice(), ["Invoice"]);

        // Every operation received the admitted scope, never a model argument.
        let calls = provider.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            ["list", "read", "search"]
        );
        for (_, scope) in calls.iter() {
            assert_eq!(scope.room_key(), "room-a");
            assert_eq!(scope.agent_member_id(), "agent-a");
            assert_eq!(scope.generation(), 7);
        }
    }

    #[tokio::test]
    async fn empty_and_unavailable_are_distinct_and_never_invent_content() {
        let provider = Arc::new(FakeProvider::default());
        provider.honored_generation.store(7, Ordering::Release);
        let tools = tools(provider.clone());

        // Empty: the provider answered and holds nothing.
        let empty: Value =
            serde_json::from_str(text(&provider.run(&*tools[0], json!({})).await.unwrap()))
                .unwrap();
        assert_eq!(
            empty,
            json!({"status": "ok", "items": [], "has_more": false})
        );

        // Unavailable: a typed error with no items and no content.
        *provider.refusal.lock().unwrap() = Some(RoomMailError::Unavailable);
        assert_eq!(
            provider.run(&*tools[0], json!({})).await.unwrap_err(),
            "room_mail_unavailable"
        );
        *provider.refusal.lock().unwrap() = Some(RoomMailError::ProviderUnavailable);
        assert_eq!(
            provider
                .run(&*tools[2], json!({"query": "x"}))
                .await
                .unwrap_err(),
            "room_mail_provider_unavailable"
        );

        // Not found: the provider answered, but not with that id.
        *provider.refusal.lock().unwrap() = None;
        assert_eq!(
            provider
                .run(&*tools[1], json!({"message_id": "m-404"}))
                .await
                .unwrap_err(),
            "room_mail_not_found"
        );

        // A search that matches nothing is empty, not an error.
        let none: Value = serde_json::from_str(text(
            &provider
                .run(&*tools[2], json!({"query": "zzz"}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(none["status"], "ok");
        assert_eq!(none["items"], json!([]));
    }

    #[tokio::test]
    async fn a_thread_listing_exposes_a_readable_message_id() {
        // A provider whose thread ids are not message ids must still leave the
        // model a readable id: the listing carries the newest message's id
        // under its own name, and never presents the thread id as one.
        let provider = Arc::new(FakeProvider::default());
        provider.honored_generation.store(7, Ordering::Release);
        *provider.threads.lock().unwrap() = vec![MailThread {
            id: "t-invoice".into(),
            subject: "Invoice 4401".into(),
            last_date: "2026-12-02T09:15:00Z".into(),
            senders: vec!["Ada Lovelace <ada@example.test>".into()],
            message_count: 3,
            link: Some("https://mail.example.test/t/t-invoice".into()),
            latest_message_id: Some("msg-4401-3".into()),
        }];
        *provider.messages.lock().unwrap() = vec![MailMessage {
            id: "msg-4401-3".into(),
            thread_id: "t-invoice".into(),
            sender: "Ada Lovelace <ada@example.test>".into(),
            subject: "Re: Invoice 4401".into(),
            date: "2026-12-02T09:15:00Z".into(),
            body: "Final answer.\n".into(),
            link: Some("https://mail.example.test/m/msg-4401-3".into()),
        }];
        let tools = tools(provider.clone());

        let listed: Value =
            serde_json::from_str(text(&provider.run(&*tools[0], json!({})).await.unwrap()))
                .unwrap();
        assert_eq!(listed["items"][0]["id"], "t-invoice");
        assert_eq!(listed["items"][0]["latest_message_id"], "msg-4401-3");

        // The advertised list-then-read flow closes: that id reads the message.
        let read: Value = serde_json::from_str(text(
            &provider
                .run(&*tools[1], json!({"message_id": "msg-4401-3"}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(read["id"], "msg-4401-3");
        assert_eq!(read["thread_id"], "t-invoice");
        assert_eq!(read["body"], "Final answer.\n");

        // A thread id passed as a message id is `not_found`, never a message.
        assert_eq!(
            provider
                .run(&*tools[1].clone(), json!({"message_id": "t-invoice"}))
                .await
                .unwrap_err(),
            "room_mail_not_found"
        );
    }

    #[tokio::test]
    async fn a_thread_with_no_message_id_tells_the_model_to_search() {
        // When the provider's listing carries no message id the field is
        // null, never the thread id under a message id's name, so the model is
        // not handed a thread id and told it is a message id; the tool
        // descriptions route it to search instead.
        let provider = Arc::new(FakeProvider::default());
        provider.honored_generation.store(7, Ordering::Release);
        let bare_thread = MailThread {
            latest_message_id: None,
            ..thread("t-only", "Quarterly review")
        };
        *provider.threads.lock().unwrap() = vec![bare_thread];
        let tools = tools(provider.clone());

        let listed: Value =
            serde_json::from_str(text(&provider.run(&*tools[0], json!({})).await.unwrap()))
                .unwrap();
        assert_eq!(listed["items"][0]["id"], "t-only");
        assert_eq!(listed["items"][0]["latest_message_id"], Value::Null);
        assert_ne!(listed["items"][0]["latest_message_id"], "t-only");

        let list = &tools[0];
        assert!(
            list.description().contains("latest_message_id"),
            "the list description must route the model to a readable id"
        );
        assert!(
            list.description()
                .contains("a thread id is not always a readable message id"),
            "the list description must say a thread id is not a message id"
        );
        assert!(list.description().contains("room_mail_search"));
        let read = &tools[1];
        assert!(read
            .description()
            .contains("as a thread's latest_message_id in room_mail_list"));
        assert!(read.description().contains("room_mail_search"));
        let search = &tools[2];
        assert!(search
            .description()
            .contains("pass an id to room_mail_read"));
    }

    #[tokio::test]
    async fn an_overlong_provider_page_reports_overflow() {
        // A backend that returns more than the bounded request while claiming
        // `has_more: false` must not be reported as a complete page: overflow
        // is computed on the returned slice before the page is truncated.
        let provider = FakeProvider::stocked();
        let tools = tools(provider.clone());

        let limited: Value = serde_json::from_str(text(
            &provider.run(&*tools[0], json!({"limit": 1})).await.unwrap(),
        ))
        .unwrap();
        assert_eq!(limited["items"].as_array().unwrap().len(), 1);
        assert_eq!(limited["items"][0]["id"], "m-2");
        assert_eq!(limited["has_more"], true);

        // Within the limit the page is complete exactly as the provider said.
        let full: Value =
            serde_json::from_str(text(&provider.run(&*tools[0], json!({})).await.unwrap()))
                .unwrap();
        assert_eq!(full["items"].as_array().unwrap().len(), 2);
        assert_eq!(full["has_more"], false);

        // A larger stock is bounded to the limit and still reports overflow.
        *provider.threads.lock().unwrap() = (0..60)
            .map(|n| thread(&format!("m-{n}"), "Overflow"))
            .collect();
        let bounded: Value = serde_json::from_str(text(
            &provider.run(&*tools[0], json!({"limit": 5})).await.unwrap(),
        ))
        .unwrap();
        assert_eq!(bounded["items"].as_array().unwrap().len(), 5);
        assert_eq!(bounded["has_more"], true);
    }

    #[tokio::test]
    async fn a_stale_generation_refuses_before_any_content_is_read() {
        let provider = FakeProvider::stocked();
        let tools = tools(provider.clone());
        let first = provider.run(&*tools[1], json!({"message_id": "m-1"})).await;
        assert!(first.is_ok());

        // Wrong room, agent, or generation for the binding the handle was
        // minted under: the scope is fixed, so the only way to present another
        // one is for admission to have moved. Each operation then refuses.
        provider.honored_generation.store(8, Ordering::Release);
        for (tool, args) in [
            (&tools[0], json!({})),
            (&tools[1], json!({"message_id": "m-1"})),
            (&tools[2], json!({"query": "Invoice"})),
        ] {
            assert_eq!(
                provider.run(&*tool.clone(), args).await.unwrap_err(),
                "room_mail_authority_changed"
            );
        }
    }

    #[tokio::test]
    async fn arguments_cannot_select_a_room_agent_or_mailbox() {
        let provider = FakeProvider::stocked();
        let tools = tools(provider.clone());
        for (tool, args) in [
            (&tools[0], json!({"room_id": "room-b"})),
            (&tools[0], json!({"mailbox": "someone-else"})),
            (&tools[0], json!({"agent_member_id": "agent-b"})),
            (&tools[1], json!({"message_id": "m-1", "room_id": "room-b"})),
            (&tools[2], json!({"query": "x", "credential": SECRET})),
        ] {
            assert!(
                provider.run(&*tool.clone(), args).await.is_err(),
                "a scope-selecting argument must be refused"
            );
        }
        assert!(provider.calls.lock().unwrap().is_empty());
        // Limits are clamped before the provider is called.
        provider
            .run(&*tools[0].clone(), json!({"limit": 10_000}))
            .await
            .unwrap();
        provider.run(&*tools[0].clone(), json!({})).await.unwrap();
        assert_eq!(
            *provider.list_limits.lock().unwrap(),
            [MAX_PAGE_LIMIT, DEFAULT_PAGE_LIMIT]
        );
    }

    #[tokio::test]
    async fn no_secret_reaches_a_result() {
        let provider = FakeProvider::stocked();
        provider.threads.lock().unwrap()[0].subject = format!("Re: key {SECRET}");
        provider.messages.lock().unwrap()[0].body = format!("pw {SECRET}");
        let tools = tools(provider.clone());
        for (tool, args) in [
            (&tools[0], json!({})),
            (&tools[1], json!({"message_id": "m-2"})),
            (&tools[2], json!({"query": "Re:"})),
        ] {
            let result = provider.run(&*tool.clone(), args).await.unwrap();
            // The result is only what the provider returned about mail: the
            // module adds nothing, and the credential is not a field of any
            // provider type, so it can only appear if the provider itself put
            // it in a message. Ocean never appends one.
            assert!(!result.details.to_string().contains(SECRET));
            assert!(result.side_effects.is_empty());
            assert!(result.terminate == false);
        }
    }

    #[test]
    fn no_model_facing_write_operation_exists() {
        let provider = FakeProvider::stocked();
        let tools = tools(provider);
        let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
        assert_eq!(names, [MAIL_LIST_TOOL, MAIL_READ_TOOL, MAIL_SEARCH_TOOL]);
        for tool in &tools {
            assert!(!tool.requires_permission(), "{} is a read", tool.name());
            assert_eq!(tool.concurrency(), Concurrency::Shared);
            let name = tool.name();
            for verb in [
                "send", "reply", "forward", "write", "delete", "move", "mark", "draft", "compose",
                "create", "update",
            ] {
                assert!(
                    !name.contains(verb),
                    "{name} must not name a write operation"
                );
                assert!(
                    !tool
                        .description()
                        .to_ascii_lowercase()
                        .contains(&format!("{verb} ")),
                    "{} must not offer `{verb}`",
                    tool.name()
                );
            }
        }
        // Argument schemas are closed: none can carry a recipient or a body to send.
        for (tool, allowed) in [
            (&tools[0], vec!["limit"]),
            (&tools[1], vec!["message_id"]),
            (&tools[2], vec!["limit", "query"]),
        ] {
            let schema = tool.parameters();
            assert_eq!(schema["additionalProperties"], false);
            let properties = schema["properties"].as_object().unwrap();
            let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
            names.sort();
            assert_eq!(names, allowed, "{}", tool.name());
        }
    }

    #[tokio::test]
    async fn oversized_provider_fields_are_bounded_and_ids_are_validated() {
        let provider = FakeProvider::stocked();
        provider.messages.lock().unwrap()[0].body = "é".repeat(MAX_BODY_CHARS + 50);
        let tools = tools(provider.clone());
        let read: Value = serde_json::from_str(text(
            &provider
                .run(&*tools[1], json!({"message_id": "m-2"}))
                .await
                .unwrap(),
        ))
        .unwrap();
        assert_eq!(
            read["body"].as_str().unwrap().chars().count(),
            MAX_BODY_CHARS
        );

        for id in ["", "   ", "x".repeat(MAX_HEADER_CHARS + 1).as_str()] {
            assert_eq!(
                provider
                    .run(&*tools[1].clone(), json!({"message_id": id}))
                    .await
                    .unwrap_err(),
                "invalid message_id"
            );
        }
        for query in ["", "   ", "q".repeat(MAX_SEARCH_QUERY_CHARS + 1).as_str()] {
            assert_eq!(
                provider
                    .run(&*tools[2].clone(), json!({"query": query}))
                    .await
                    .unwrap_err(),
                "invalid room_mail_search query"
            );
        }
        // Only the one bounded read above reached the provider; every refused
        // id and query was stopped before the backend was called.
        assert_eq!(provider.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn invalid_admission_cannot_mint_a_handle() {
        struct EmptyAdmission;
        impl RoomMailAdmission for EmptyAdmission {
            fn admitted_room_key(&self) -> &str {
                ""
            }
            fn admitted_agent_member_id(&self) -> &str {
                "agent-a"
            }
            fn admitted_generation(&self) -> u64 {
                7
            }
        }
        assert!(AdmittedRoomMail::from_admission(
            &EmptyAdmission,
            Arc::new(FakeProvider::default())
        )
        .is_err());
        let handle =
            AdmittedRoomMail::from_admission(&TestAdmission, Arc::new(FakeProvider::default()))
                .unwrap();
        assert_eq!(
            MAIL_TOOL_NAMES,
            [MAIL_LIST_TOOL, MAIL_READ_TOOL, MAIL_SEARCH_TOOL]
        );
        assert_eq!(
            format!("{:?}", handle.scope()),
            "RoomMailScope { generation: 7, .. }"
        );
    }

    #[test]
    fn thread_json_renders_fields_optional_nulls_and_truncates_headers() {
        let populated = MailThread {
            id: "thr-1".into(),
            subject: "Weekly sync".into(),
            last_date: "2026-12-18T00:00:00Z".into(),
            senders: vec!["alice@example.com".into(), "bob@example.com".into()],
            message_count: 12,
            link: Some("https://mail.example.com/t/1".into()),
            latest_message_id: Some("msg-99".into()),
        };
        assert_eq!(
            thread_json(&populated),
            json!({
                "id": "thr-1",
                "subject": "Weekly sync",
                "last_date": "2026-12-18T00:00:00Z",
                "senders": ["alice@example.com", "bob@example.com"],
                "message_count": "12",
                "link": "https://mail.example.com/t/1",
                "latest_message_id": "msg-99",
            })
        );

        let long = "a".repeat(MAX_HEADER_CHARS + 20);
        let sparse = MailThread {
            id: long.clone(),
            subject: long.clone(),
            last_date: "2026-12-18".into(),
            senders: vec![long],
            message_count: 0,
            link: None,
            latest_message_id: None,
        };
        let rendered = thread_json(&sparse);
        assert_eq!(
            rendered["id"].as_str().unwrap().chars().count(),
            MAX_HEADER_CHARS
        );
        assert_eq!(
            rendered["subject"].as_str().unwrap().chars().count(),
            MAX_HEADER_CHARS
        );
        assert_eq!(
            rendered["senders"][0].as_str().unwrap().chars().count(),
            MAX_HEADER_CHARS
        );
        assert_eq!(rendered["message_count"], "0");
        assert!(rendered["link"].is_null());
        assert!(rendered["latest_message_id"].is_null());
    }

    #[test]
    fn message_json_renders_fields_and_applies_header_and_body_limits() {
        let message = MailMessage {
            id: "msg-1".into(),
            thread_id: "thr-1".into(),
            sender: "alice@example.com".into(),
            subject: "Hello".into(),
            date: "2026-12-18".into(),
            body: "Body text".into(),
            link: Some("https://mail.example.com/m/1".into()),
        };
        assert_eq!(
            message_json(&message),
            json!({
                "id": "msg-1",
                "thread_id": "thr-1",
                "sender": "alice@example.com",
                "subject": "Hello",
                "date": "2026-12-18",
                "body": "Body text",
                "link": "https://mail.example.com/m/1",
            })
        );

        let oversized = MailMessage {
            id: "i".repeat(MAX_HEADER_CHARS + 5),
            thread_id: "t".repeat(MAX_HEADER_CHARS + 5),
            sender: "s".repeat(MAX_HEADER_CHARS + 5),
            subject: "u".repeat(MAX_HEADER_CHARS + 5),
            date: "d".repeat(MAX_HEADER_CHARS + 5),
            body: "b".repeat(MAX_BODY_CHARS + 25),
            link: None,
        };
        let rendered = message_json(&oversized);
        for key in ["id", "thread_id", "sender", "subject", "date"] {
            assert_eq!(
                rendered[key].as_str().unwrap().chars().count(),
                MAX_HEADER_CHARS
            );
        }
        assert_eq!(
            rendered["body"].as_str().unwrap().chars().count(),
            MAX_BODY_CHARS
        );
        assert!(rendered["link"].is_null());
    }

    #[test]
    fn page_json_renders_empty_non_empty_and_overflow_pagination() {
        let empty: Vec<u32> = Vec::new();
        assert_eq!(
            page_json(&empty, false, 10, |n| json!(n)),
            json!({ "status": "ok", "items": [], "has_more": false })
        );
        assert_eq!(
            page_json(&empty, true, 10, |n| json!(n)),
            json!({ "status": "ok", "items": [], "has_more": true })
        );

        let items = [1u32, 2, 3];
        assert_eq!(
            page_json(&items, false, 3, |n| json!({ "v": n })),
            json!({
                "status": "ok",
                "items": [{ "v": 1 }, { "v": 2 }, { "v": 3 }],
                "has_more": false,
            })
        );
        assert_eq!(
            page_json(&items, true, 5, |n| json!(n)),
            json!({ "status": "ok", "items": [1, 2, 3], "has_more": true })
        );
        assert_eq!(
            page_json(&items, false, 2, |n| json!(n)),
            json!({ "status": "ok", "items": [1, 2], "has_more": true })
        );
    }
}
