//! Agent-facing local memory tools. Ocean binds the notes in reach and the source of
//! new ones when assembling a turn; tool arguments supply only a note or an ID and
//! revision.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use ocean_memory::{
    FoundNote, MemoryEdit, MemoryError, MemoryId, MemoryKind, NoteQuery, NoteReach, Retained,
    RoomMemoryAdmission, SessionMemoryScope, SqliteMemoryStore,
};
use ocean_runtime::capability::SharedTool;
use ocean_runtime::types::{AgentTool, AgentToolResult, Concurrency};
use serde_json::{json, Value};

use crate::{
    git_project::NoteProject,
    notes::{doubt, origin, unix_secs, words, NoteChat},
};

/// Default (and max) matches returned.
const RECALL_DEFAULT_LIMIT: usize = 8;
const RECALL_MAX_LIMIT: usize = 25;
type SharedStore = Arc<Mutex<SqliteMemoryStore>>;

/// The one open memory store of this process. It issues mutually exclusive
/// authorities for ordinary chats and admitted Rooms.
#[derive(Clone)]
pub(crate) struct MemoryToolsFactory {
    store: SharedStore,
}

impl std::fmt::Debug for MemoryToolsFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryToolsFactory")
    }
}

impl MemoryToolsFactory {
    pub(crate) fn open(path: &std::path::Path) -> anyhow::Result<Self> {
        Ok(Self {
            store: Arc::new(Mutex::new(SqliteMemoryStore::open(path)?)),
        })
    }

    /// Wait for the store and hold it. Only for a thread that may wait. Never ask about the
    /// folder of a chat meanwhile: its disk may not answer, and all chats use this store.
    pub(crate) fn lock(&self) -> MutexGuard<'_, SqliteMemoryStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn is_free(&self) -> bool {
        self.store.try_lock().is_ok()
    }

    /// Use the store as with [`Self::lock`], on a thread that may wait.
    pub(crate) async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut SqliteMemoryStore) -> ocean_memory::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let factory = self.clone();
        Ok(tokio::task::spawn_blocking(move || work(&mut factory.lock())).await??)
    }

    /// The notes of a chat in this project, or in none.
    pub(crate) async fn reach(&self, project: Option<NoteProject>) -> anyhow::Result<NoteReach> {
        let Some(project) = project else {
            return Ok(SessionMemoryScope::Operator.into());
        };
        self.with_store(move |store| project.reach(store)).await
    }

    pub(crate) fn local_tools(&self, reach: NoteReach, chat: NoteChat) -> Vec<SharedTool> {
        self.local(reach, chat).tools(&MemoryVerb::ALL)
    }

    /// A job only looks for notes. What it learned waits in `crate::lessons` until its
    /// work is merged, and must not reach other chats some other way.
    pub(crate) fn job_tools(&self, reach: NoteReach, chat: NoteChat) -> Vec<SharedTool> {
        self.local(reach, chat).tools(&[MemoryVerb::Recall])
    }

    pub(crate) fn local(&self, reach: NoteReach, chat: NoteChat) -> MemoryToolContext {
        MemoryToolContext {
            store: self.store.clone(),
            reach,
            chat,
            is_room: false,
            authority: None,
        }
    }

    pub(crate) fn admit_room(
        &self,
        admission: &impl RoomMemoryAdmission,
    ) -> anyhow::Result<AdmittedRoomMemory> {
        Ok(AdmittedRoomMemory {
            store: self.store.clone(),
            reach: self.lock().trusted_room_scope(admission)?.into(),
            operation_authority: None,
        })
    }
}

/// Opaque, non-serializable authority for one admitted Room's shared memory.
///
/// Its fields are private and its only constructor is
/// [`MemoryToolsFactory::admit_room`], which requires final admission evidence.
#[derive(Clone)]
pub struct AdmittedRoomMemory {
    store: SharedStore,
    reach: NoteReach,
    operation_authority: Option<Arc<dyn RoomMemoryAuthority>>,
}

/// Daemon-owned operation-start authority. Handles retain partition custody;
/// this callback observes execution revocation before each new memory operation.
pub trait RoomMemoryAuthority: Send + Sync {
    fn authorize_operation(&self) -> Result<(), RoomMemoryAuthorityError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomMemoryAuthorityError {
    AuthorityChanged,
    Unavailable,
}

impl RoomMemoryAuthorityError {
    pub fn code(self) -> &'static str {
        match self {
            Self::AuthorityChanged => "room_memory_authority_changed",
            Self::Unavailable => "room_memory_authority_unavailable",
        }
    }
}

impl std::fmt::Debug for AdmittedRoomMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdmittedRoomMemory")
    }
}

impl AdmittedRoomMemory {
    /// Attach the authority layer's callback without exposing scope construction.
    /// Validation and memory I/O are separate stores, not an atomic transaction.
    pub fn with_operation_authority(mut self, authority: Arc<dyn RoomMemoryAuthority>) -> Self {
        self.operation_authority = Some(authority);
        self
    }

    /// `local_only` when this agent stays on its owner's own computers.
    pub(crate) fn tools(&self, chat: NoteChat, local_only: bool) -> Vec<SharedTool> {
        MemoryToolContext {
            store: self.store.clone(),
            reach: self.reach.clone().for_local_chat(local_only),
            chat,
            is_room: true,
            authority: self.operation_authority.clone(),
        }
        .tools(&MemoryVerb::ALL)
    }
}

pub(crate) fn is_memory_tool(name: &str) -> bool {
    matches!(name, "retain" | "recall" | "memory_edit")
}

pub(crate) struct MemoryToolContext {
    store: SharedStore,
    reach: NoteReach,
    chat: NoteChat,
    is_room: bool,
    authority: Option<Arc<dyn RoomMemoryAuthority>>,
}

impl MemoryToolContext {
    fn tools(self, verbs: &[MemoryVerb]) -> Vec<SharedTool> {
        let ctx = Arc::new(self);
        verbs
            .iter()
            .map(|&verb| {
                Arc::new(MemoryTool {
                    ctx: ctx.clone(),
                    verb,
                }) as SharedTool
            })
            .collect()
    }

    /// Revalidate after the wait for the store and before anything is done with it.
    fn lock(&self) -> Result<MutexGuard<'_, SqliteMemoryStore>, String> {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        self.authorize()?;
        Ok(store)
    }

    fn authorize(&self) -> Result<(), String> {
        if let Some(authority) = &self.authority {
            authority
                .authorize_operation()
                .map_err(|error| error.code().to_string())?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum MemoryVerb {
    Retain,
    Recall,
    Edit,
}

impl MemoryVerb {
    const ALL: [Self; 3] = [Self::Retain, Self::Recall, Self::Edit];
}

struct MemoryTool {
    ctx: Arc<MemoryToolContext>,
    verb: MemoryVerb,
}

#[async_trait]
impl AgentTool for MemoryTool {
    fn name(&self) -> &str {
        match self.verb {
            MemoryVerb::Retain => "retain",
            MemoryVerb::Recall => "recall",
            MemoryVerb::Edit => "memory_edit",
        }
    }

    fn description(&self) -> &str {
        match self.verb {
            MemoryVerb::Retain if self.ctx.is_room => "Save one durable fact in this Room's shared memory. Keep credentials out of memories. Returns an ID and revision. A fact that is saved already, or nearly, is not saved again: the answer names the old one.",
            MemoryVerb::Retain => "Save one durable fact for later chats in this project, or with `personal` for the operator's chats in every project. Keep credentials out of memories. Returns an ID and revision. A fact that is saved already, or nearly, is not saved again: the answer names the old one.",
            MemoryVerb::Recall => "Search the retained facts in this turn's reach. Any word of the query matches, in any form, and facts with more of the words come first. An empty query returns recent facts. Results include IDs and revisions, and say what may be out of date.",
            MemoryVerb::Edit => "Update, invalidate, or forget a retained fact in this turn's memory scope using its exact ID and current revision. Update replaces the full text. Invalidate hides the fact from recall. Forget removes its stored content.",
        }
    }

    fn requires_permission(&self) -> bool {
        matches!(self.verb, MemoryVerb::Edit)
    }

    fn concurrency(&self) -> Concurrency {
        match self.verb {
            MemoryVerb::Recall => Concurrency::Shared,
            MemoryVerb::Retain | MemoryVerb::Edit => Concurrency::Exclusive,
        }
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        match self.verb {
            MemoryVerb::Retain => {
                let mut parameters = json!({
                    "type": "object",
                    "properties": {
                        "text": {"type": "string", "description": "One self-contained fact"},
                        "kind": {"type": "string", "enum": ["fact", "preference", "relationship", "event", "skill"]}
                    },
                    "required": ["text"]
                });
                if !self.ctx.is_room {
                    parameters["properties"]["personal"] = json!({
                        "type": "boolean",
                        "description": "Save it for every project, not only for this one"
                    });
                }
                parameters
            }
            MemoryVerb::Recall => json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to look for, in a few words"},
                    "limit": {"type": "integer", "description": "Max results (default 8, max 25)"}
                }
            }),
            MemoryVerb::Edit => json!({
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": ["update", "invalidate", "forget"]},
                    "id": {"type": "string", "description": "Exact ID returned by retain or recall"},
                    "expected_revision": {"type": "integer", "minimum": 1},
                    "text": {"type": "string", "description": "Complete replacement fact, required for update"}
                },
                "required": ["operation", "id", "expected_revision"],
                "additionalProperties": false
            }),
        }
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.ctx.authorize()?;
        let (ctx, verb) = (self.ctx.clone(), self.verb);
        let work = move || match verb {
            MemoryVerb::Retain => ctx.retain(&args),
            MemoryVerb::Recall => ctx.recall(&args),
            MemoryVerb::Edit => ctx.edit(args),
        };
        let done = tokio::task::spawn_blocking(work).await;
        done.map_err(|_| "memory_storage_unavailable".to_owned())?
    }
}

impl MemoryToolContext {
    /// The notes that fit best. While the disk is asked for the files that they name, the
    /// store is free: all chats use it, and the disk of this one may not answer.
    pub(crate) fn find(&self, query: &NoteQuery<'_>, now: i64) -> Result<Vec<FoundNote>, String> {
        let found = self.lock()?.find_notes(&self.reach, query, now);
        let found = Arc::new(found.map_err(memory_error)?);
        let gone = self.chat.gone(&found);
        let taken = self.lock()?.take_notes(&found, &gone, now);
        taken.map_err(memory_error)
    }

    fn retain(&self, args: &Value) -> Result<AgentToolResult, String> {
        let text = args["text"].as_str().ok_or("missing 'text'")?;
        let kind = match args["kind"].as_str() {
            Some("preference") => MemoryKind::Preference,
            Some("relationship") => MemoryKind::Relationship,
            Some("event") => MemoryKind::Event,
            Some("skill") => MemoryKind::Skill,
            _ => MemoryKind::Fact,
        };
        let personal = args["personal"].as_bool().unwrap_or(false);
        let source = self.chat.source(text);
        let mut store = self.lock()?;
        let retained = store
            .retain_note(&self.reach, personal, text, kind, source, unix_secs())
            .map_err(memory_error)?;
        let (what, fact) = match retained {
            Retained::New(fact) => ("retained", fact),
            Retained::Known(fact) => ("this was retained before", fact),
            Retained::Similar(fact) => (
                "not retained, because this fact says nearly the same. Edit this one if it \
                 needs a change",
                fact,
            ),
        };
        let mut result = AgentToolResult::text(format!(
            "{what} ({}, seq {}, id {}, revision {}): {}",
            fact.kind.as_str(),
            fact.seq,
            fact.id,
            fact.revision,
            fact.text,
        ));
        result.details = json!({"id": fact.id, "revision": fact.revision});
        Ok(result)
    }

    fn recall(&self, args: &Value) -> Result<AgentToolResult, String> {
        let limit = args["limit"].as_u64();
        let limit = limit.map_or(RECALL_DEFAULT_LIMIT, |limit| {
            limit.clamp(1, RECALL_MAX_LIMIT as u64) as usize
        });
        let words = words(args["query"].as_str().unwrap_or_default());
        let query = NoteQuery {
            words: &words,
            limit,
            only_fitting: false,
        };
        let now = unix_secs();
        let found = self.find(&query, now)?;
        if found.is_empty() {
            return Ok(AgentToolResult::text(match words.is_empty() {
                true => "(no memories retained yet)",
                false => "(no memories match)",
            }));
        }
        let lines = found.iter().map(|note| {
            let fact = &note.fact;
            // A Room's members see what was saved, not who works in which chat.
            let origin = match self.is_room {
                true => String::new(),
                false => format!("; {}", origin(note, now)),
            };
            format!(
                "[{} #{} id={:?} revision={}{origin}{}] {}{}\n",
                fact.kind.as_str(),
                fact.seq,
                fact.id.0,
                fact.revision,
                doubt(note),
                fact.text,
                if fact.truncated {
                    " [preview truncated]"
                } else {
                    ""
                },
            )
        });
        let mut result = AgentToolResult::text(lines.collect::<String>());
        let ids = found
            .iter()
            .map(|note| json!({"id": note.fact.id, "revision": note.fact.revision}));
        result.details = ids.collect();
        Ok(result)
    }

    fn edit(&self, args: Value) -> Result<AgentToolResult, String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct EditArgs {
            operation: String,
            id: MemoryId,
            expected_revision: u64,
            text: Option<String>,
        }
        let text = args["text"].as_str();
        let source = text.map_or_else(|| self.chat.session_id.into(), |it| self.chat.source(it));
        let mut store = self.lock()?;
        let edit: EditArgs =
            serde_json::from_value(args).map_err(|_| "invalid memory_edit arguments")?;
        let action = match (edit.operation.as_str(), edit.text.as_deref()) {
            ("update", Some(text)) => MemoryEdit::Update(text),
            ("invalidate", None) => MemoryEdit::Invalidate,
            ("forget", None) => MemoryEdit::Forget,
            _ => return Err("invalid memory_edit operation or text".into()),
        };
        let revision = store
            .edit_note(
                &self.reach,
                &edit.id,
                edit.expected_revision,
                action,
                source,
                unix_secs(),
            )
            .map_err(memory_error)?;
        Ok(AgentToolResult::text(
            json!({
                "operation": edit.operation,
                "id": edit.id,
                "revision": revision,
            })
            .to_string(),
        ))
    }
}

fn memory_error(error: MemoryError) -> String {
    match error {
        MemoryError::NotFound => "memory_not_found".into(),
        MemoryError::Conflict => "memory_revision_conflict".into(),
        MemoryError::Credential => "memory_credential_refused".into(),
        MemoryError::Disabled => "memory_disabled".into(),
        MemoryError::BadInput(message) => message,
        MemoryError::Db(_) | MemoryError::Encode(_) => {
            tracing::warn!(%error, "the saved notes cannot be used");
            "memory_storage_unavailable".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn chat() -> NoteChat {
        NoteChat {
            session_id: Uuid::new_v4(),
            client: None,
            root: None,
            disk: Default::default(),
        }
    }

    fn own() -> NoteReach {
        SessionMemoryScope::Operator.into()
    }

    struct TestAdmission(String);

    impl RoomMemoryAdmission for TestAdmission {
        fn admitted_room_key(&self) -> &str {
            &self.0
        }
    }

    #[tokio::test]
    async fn retain_then_recall_round_trips() {
        let factory = MemoryToolsFactory {
            store: Arc::new(Mutex::new(SqliteMemoryStore::open_in_memory().unwrap())),
        };
        let tools = factory.local_tools(own(), chat());
        let retain = tools.iter().find(|t| t.name() == "retain").unwrap();
        let recall = tools.iter().find(|t| t.name() == "recall").unwrap();

        retain
            .execute(
                "1",
                json!({ "text": "John deploys the daemon from main only", "kind": "preference" }),
            )
            .await
            .unwrap();
        retain
            .execute(
                "2",
                json!({ "text": "the health path is /health not /v1/health" }),
            )
            .await
            .unwrap();

        // Any word, in any case.
        let r = recall
            .execute("3", json!({ "query": "HEALTH PATH" }))
            .await
            .unwrap();
        let text = r.content[0].as_text().unwrap();
        assert!(text.contains("/health"), "{text}");
        assert!(
            !text.contains("deploys"),
            "non-matching memory must not appear: {text}"
        );

        // Empty query → newest first, both present.
        let all = recall.execute("4", json!({})).await.unwrap();
        let all_text = all.content[0].as_text().unwrap();
        assert!(all_text.contains("deploys") && all_text.contains("/health"));
        // Newest (seq 2) listed before oldest (seq 1).
        assert!(
            all_text.find("/health").unwrap() < all_text.find("deploys").unwrap(),
            "newest-first ordering: {all_text}"
        );

        // No match is a clear miss, not an error.
        let miss = recall
            .execute("5", json!({ "query": "zebra" }))
            .await
            .unwrap();
        assert!(miss.content[0]
            .as_text()
            .unwrap()
            .contains("no memories match"));
    }

    /// Only one of the agents in a Room stays on its owner's own computers.
    #[tokio::test]
    async fn an_agent_on_a_hosted_model_hears_no_note_of_a_local_one_in_its_room() {
        let factory = MemoryToolsFactory {
            store: Arc::new(Mutex::new(SqliteMemoryStore::open_in_memory().unwrap())),
        };
        let room = factory.admit_room(&TestAdmission("one".into())).unwrap();
        let [local, hosted] = [true, false].map(|local_only| room.tools(chat(), local_only));
        for (tools, text) in [(&local, "A secret lemon."), (&hosted, "A yellow lemon.")] {
            tools[0]
                .execute("a", json!({ "text": text }))
                .await
                .unwrap();
        }
        for (tools, count) in [(local, 2), (hosted, 1)] {
            let found = tools[1].execute("b", json!({ "query": "lemon" })).await;
            let found = found.unwrap().content[0].as_text().unwrap().to_owned();
            assert_eq!(found.lines().count(), count, "{found}");
            assert!(found.contains("yellow"), "{found}");
        }
    }

    #[tokio::test]
    async fn retain_rejects_dumps() {
        let factory = MemoryToolsFactory {
            store: Arc::new(Mutex::new(SqliteMemoryStore::open_in_memory().unwrap())),
        };
        let tools = factory.local_tools(own(), chat());
        let retain = tools.iter().find(|t| t.name() == "retain").unwrap();
        let err = retain
            .execute(
                "1",
                json!({ "text": "x".repeat(ocean_memory::MAX_FACT_CHARS + 1) }),
            )
            .await
            .expect_err("oversized retain must be rejected");
        assert!(err.contains("durable facts"), "{err}");
    }

    #[tokio::test]
    async fn memory_edit_uses_recalled_revision_and_refuses_out_of_scope_id() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("memory.sqlite");
        let factory = MemoryToolsFactory::open(&path).unwrap();
        let reach: NoteReach = SessionMemoryScope::for_project(Uuid::new_v4()).into();
        let tools = factory.local_tools(reach.clone(), chat());
        let retained = tools[0]
            .execute("retain", json!({"text": "old decision"}))
            .await
            .unwrap();
        let edit = &tools[2];
        assert_eq!(edit.name(), "memory_edit");
        assert!(edit.requires_permission());
        let update = json!({
            "operation": "update",
            "id": retained.details["id"],
            "expected_revision": retained.details["revision"],
            "text": "current decision"
        });
        let room = factory
            .admit_room(&TestAdmission("unrelated-room".into()))
            .unwrap();
        let operator = factory.local_tools(own(), chat());
        for other in [operator, room.tools(chat(), false)] {
            assert_eq!(
                other[2].execute("edit", update.clone()).await.unwrap_err(),
                "memory_not_found"
            );
        }
        edit.execute("edit", update.clone()).await.unwrap();
        assert_eq!(
            edit.execute("edit", update).await.unwrap_err(),
            "memory_revision_conflict"
        );
        let recalled = tools[1].execute("recall", json!({})).await.unwrap();
        assert_eq!(recalled.details[0]["revision"], 2);
        assert!(recalled.content[0]
            .as_text()
            .unwrap()
            .contains("current decision"));
        edit.execute(
            "invalidate",
            json!({
                "operation": "invalidate", "id": recalled.details[0]["id"], "expected_revision": 2
            }),
        )
        .await
        .unwrap();
        drop((tools, factory, room));
        let factory = MemoryToolsFactory::open(&path).unwrap();
        let reopened = factory.local_tools(reach, chat());
        let recalled = reopened[1].execute("recall", json!({})).await.unwrap();
        assert!(recalled.content[0]
            .as_text()
            .unwrap()
            .contains("no memories retained"));
    }

    #[tokio::test]
    async fn admitted_room_tools_cannot_see_operator_or_another_room() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let factory = MemoryToolsFactory::open(temp.path()).unwrap();
        let room_a = factory.admit_room(&TestAdmission("room-a".into())).unwrap();
        let room_b = factory.admit_room(&TestAdmission("room-b".into())).unwrap();
        let operator_tools = factory.local_tools(own(), chat());
        let tools_a = room_a.tools(chat(), false);
        let tools_b = room_b.tools(chat(), false);

        operator_tools
            .iter()
            .find(|tool| tool.name() == "retain")
            .unwrap()
            .execute("operator", json!({"text": "operator secret"}))
            .await
            .unwrap();
        tools_a
            .iter()
            .find(|tool| tool.name() == "retain")
            .unwrap()
            .execute("a", json!({"text": "room a fact"}))
            .await
            .unwrap();
        tools_b
            .iter()
            .find(|tool| tool.name() == "retain")
            .unwrap()
            .execute("b", json!({"text": "room b fact"}))
            .await
            .unwrap();

        let recalled_a = tools_a
            .iter()
            .find(|tool| tool.name() == "recall")
            .unwrap()
            .execute("recall-a", json!({}))
            .await
            .unwrap();
        let text_a = recalled_a.content[0].as_text().unwrap();
        assert!(text_a.contains("room a fact"), "{text_a}");
        assert!(!text_a.contains("room b fact"), "{text_a}");
        assert!(!text_a.contains("operator secret"), "{text_a}");

        let recalled_b = tools_b
            .iter()
            .find(|tool| tool.name() == "recall")
            .unwrap()
            .execute("recall-b", json!({}))
            .await
            .unwrap();
        let text_b = recalled_b.content[0].as_text().unwrap();
        assert!(text_b.contains("room b fact"), "{text_b}");
        assert!(!text_b.contains("room a fact"), "{text_b}");
        assert!(!text_b.contains("operator secret"), "{text_b}");

        let operator_recall = operator_tools
            .iter()
            .find(|tool| tool.name() == "recall")
            .unwrap()
            .execute("recall-operator", json!({}))
            .await
            .unwrap();
        let operator_text = operator_recall.content[0].as_text().unwrap();
        assert!(operator_text.contains("operator secret"), "{operator_text}");
        assert!(!operator_text.contains("room a fact"), "{operator_text}");
        assert!(!operator_text.contains("room b fact"), "{operator_text}");
    }

    #[tokio::test]
    async fn two_admissions_to_one_room_share_memory() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let factory = MemoryToolsFactory::open(temp.path()).unwrap();
        let first = factory
            .admit_room(&TestAdmission("shared-room".into()))
            .unwrap();
        let second = factory
            .admit_room(&TestAdmission("shared-room".into()))
            .unwrap();
        let first_tools = first.tools(chat(), false);
        let second_tools = second.tools(chat(), false);

        first_tools
            .iter()
            .find(|tool| tool.name() == "retain")
            .unwrap()
            .execute("retain", json!({"text": "shared room decision"}))
            .await
            .unwrap();
        let recalled = second_tools
            .iter()
            .find(|tool| tool.name() == "recall")
            .unwrap()
            .execute("recall", json!({}))
            .await
            .unwrap();
        assert!(recalled.content[0]
            .as_text()
            .unwrap()
            .contains("shared room decision"));
    }
    struct OperationAuthority {
        active: std::sync::atomic::AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl RoomMemoryAuthority for OperationAuthority {
        fn authorize_operation(&self) -> Result<(), RoomMemoryAuthorityError> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.active.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(RoomMemoryAuthorityError::AuthorityChanged)
            }
        }
    }

    #[test]
    fn revoked_room_retain_and_recall_refuse_before_acquiring_memory_store() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let factory = MemoryToolsFactory::open(tmp.path()).unwrap();
        let authority = Arc::new(OperationAuthority {
            active: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        });
        let admitted = factory
            .admit_room(&TestAdmission("callback-room".into()))
            .unwrap()
            .with_operation_authority(authority.clone());
        let tools = admitted.tools(chat(), false);
        // A refusal must complete while the store is deliberately unavailable.
        // Always release before joining/asserting, so a regression fails boundedly.
        let store = factory.store.clone();
        let guard = store.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let results = rt.block_on(async {
                let mut results = Vec::new();
                for tool in tools {
                    results.push(
                        tool.execute("refused", json!({"text":"must not persist"}))
                            .await
                            .map(|_| ()),
                    );
                }
                results
            });
            tx.send(results).unwrap();
        });
        let early = rx.recv_timeout(std::time::Duration::from_secs(1));
        drop(guard);
        worker.join().unwrap();
        let results = early.expect("refused operations must not wait on the memory store");
        assert_eq!(
            results,
            vec![Err("room_memory_authority_changed".into()); 3]
        );
        assert_eq!(authority.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn room_memory_callback_observes_revocation_between_operations() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let factory = MemoryToolsFactory::open(tmp.path()).unwrap();
        let authority = Arc::new(OperationAuthority {
            active: AtomicBool::new(true),
            calls: AtomicUsize::new(0),
        });
        let admitted = factory
            .admit_room(&TestAdmission("callback-room".into()))
            .unwrap()
            .with_operation_authority(authority.clone());
        let tools = admitted.tools(chat(), false);
        tools[0]
            .execute("before", json!({"text":"room fact"}))
            .await
            .unwrap();
        let recalled = tools[1].execute("before", json!({})).await.unwrap();
        assert!(recalled.content[0].as_text().unwrap().contains("room fact"));
        authority.active.store(false, Ordering::SeqCst);
        for tool in &tools {
            assert_eq!(
                tool.execute("after", json!({"text":"revoked fact"}))
                    .await
                    .unwrap_err(),
                "room_memory_authority_changed"
            );
        }
        // Two for `retain` and three for `recall`, which takes the store twice.
        assert_eq!(authority.calls.load(Ordering::SeqCst), 5 + tools.len());
        // The unguarded opaque partition-only handle can inspect the synthetic
        // fixture after refusal; no refused retain row was added.
        let check = factory
            .admit_room(&TestAdmission("callback-room".into()))
            .unwrap();
        let recalled = check.tools(chat(), false)[1]
            .execute("verify", json!({}))
            .await
            .unwrap();
        let text = recalled.content[0].as_text().unwrap();
        assert!(text.contains("room fact"));
        assert!(!text.contains("revoked fact"));
        let ordinary = factory.local_tools(own(), chat());
        ordinary[0]
            .execute("operator", json!({"text":"operator fact"}))
            .await
            .unwrap();
        let recalled = ordinary[1].execute("operator", json!({})).await.unwrap();
        assert!(recalled.content[0]
            .as_text()
            .unwrap()
            .contains("operator fact"));
        assert!(!recalled.content[0].as_text().unwrap().contains("room fact"));
        assert_eq!(authority.calls.load(Ordering::SeqCst), 5 + tools.len());
    }

    struct LockWaitAuthority {
        active: std::sync::atomic::AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
        first: std::sync::mpsc::SyncSender<()>,
    }
    impl RoomMemoryAuthority for LockWaitAuthority {
        fn authorize_operation(&self) -> Result<(), RoomMemoryAuthorityError> {
            use std::sync::atomic::Ordering;
            let allowed = self.active.load(Ordering::SeqCst);
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // This result was observed before the owner cancels it.
                self.first.send(()).unwrap();
            }
            if allowed {
                Ok(())
            } else {
                Err(RoomMemoryAuthorityError::AuthorityChanged)
            }
        }
    }

    #[test]
    fn retain_and_recall_recheck_after_the_memory_lock_wait() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        for tool_index in [0, 1, 2] {
            let tmp = tempfile::NamedTempFile::new().unwrap();
            let factory = MemoryToolsFactory::open(tmp.path()).unwrap();
            let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(0);
            let authority = Arc::new(LockWaitAuthority {
                active: AtomicBool::new(true),
                calls: AtomicUsize::new(0),
                first: entered_tx,
            });
            let admitted = factory
                .admit_room(&TestAdmission("lock-wait-room".into()))
                .unwrap()
                .with_operation_authority(authority.clone());
            let tool = admitted.tools(chat(), false).remove(tool_index);
            let store = factory.store.clone();
            let held = store.lock().unwrap();
            let worker = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap()
                    .block_on(tool.execute(
                        "waited",
                        json!({"text": "must not be written", "query": ""}),
                    ))
                    .map(|_| ())
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            authority.active.store(false, Ordering::SeqCst);
            drop(held);
            assert_eq!(
                worker.join().unwrap(),
                Err("room_memory_authority_changed".into())
            );
            assert_eq!(authority.calls.load(Ordering::SeqCst), 2);
            // Inspect the actual scoped partition after the refused operation.
            // No retain row exists, and recall returned no memory content.
            let check = factory
                .admit_room(&TestAdmission("lock-wait-room".into()))
                .unwrap();
            let result = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(check.tools(chat(), false)[1].execute("verify", json!({})))
                .unwrap();
            assert!(!result.content[0]
                .as_text()
                .unwrap()
                .contains("must not be written"));
        }
    }

    #[test]
    fn memory_error_formats_every_variant() {
        assert_eq!(memory_error(MemoryError::NotFound), "memory_not_found");
        assert_eq!(
            memory_error(MemoryError::Conflict),
            "memory_revision_conflict"
        );
        assert_eq!(
            memory_error(MemoryError::Credential),
            "memory_credential_refused"
        );
        assert_eq!(memory_error(MemoryError::Disabled), "memory_disabled");
        assert_eq!(
            memory_error(MemoryError::BadInput("invalid scope".into())),
            "invalid scope"
        );
        assert_eq!(
            memory_error(MemoryError::Db("sqlite busy".into())),
            "memory_storage_unavailable"
        );
        assert_eq!(
            memory_error(MemoryError::Encode("malformed json".into())),
            "memory_storage_unavailable"
        );
    }
}
