//! Agent-facing local memory tools. Ocean binds the partition and session when
//! assembling a turn; tool arguments supply only fact content or an ID and revision.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_memory::{
    room_memory_owner, MemoryEdit, MemoryError, MemoryId, MemoryKind, MemoryStore, PrincipalId,
    RoomMemoryAdmission, SessionMemoryScope, SqliteMemoryStore, MAX_FACT_CHARS, MAX_FACT_ID_BYTES,
};
use ocean_runtime::capability::SharedTool;
use ocean_runtime::types::{AgentTool, AgentToolResult, Concurrency};
use serde_json::{json, Value};
use uuid::Uuid;

/// Default (and max) matches returned.
const RECALL_DEFAULT_LIMIT: usize = 8;
const RECALL_MAX_LIMIT: usize = 25;
type SharedStore = Arc<Mutex<SqliteMemoryStore>>;

/// One process-wide memory-store handle used to issue mutually exclusive
/// operator and admitted-Room tool authorities.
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

    pub(crate) fn local_tools(
        &self,
        scope: SessionMemoryScope,
        session_id: Uuid,
    ) -> Vec<SharedTool> {
        MemoryToolContext {
            store: self.store.clone(),
            owner: PrincipalId::new("operator"),
            scope,
            session_id,
            authority: None,
        }
        .tools()
    }

    pub(crate) fn admit_room(
        &self,
        admission: &impl RoomMemoryAdmission,
    ) -> anyhow::Result<AdmittedRoomMemory> {
        let scope = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trusted_room_scope(admission)?;
        Ok(AdmittedRoomMemory {
            store: self.store.clone(),
            owner: room_memory_owner(),
            scope,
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
    owner: PrincipalId,
    scope: SessionMemoryScope,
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

    pub(crate) fn tools(&self, session_id: Uuid) -> Vec<SharedTool> {
        MemoryToolContext {
            store: self.store.clone(),
            owner: self.owner.clone(),
            scope: self.scope.clone(),
            session_id,
            authority: self.operation_authority.clone(),
        }
        .tools()
    }
}

/// A read-only view of one retained memory for a surface (the TUI `/memory`
/// picker). Flattens the store's rich `Memory` down to what a browser shows:
/// id, kind, the `text` body, and the last-mutation timestamp.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MemoryView {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub updated_at: i64,
}

/// List the operator's retained memories, newest first, for a read-only
/// surface. Opens the store at `path` (the daemon's `memory.sqlite`), pages
/// through up to `cap` rows, and returns flattened views. A missing/unopenable
/// store yields an empty list rather than an error — the picker shows "no
/// memories yet", never a failure wall.
pub fn list_memories(path: &std::path::Path, cap: usize) -> Vec<MemoryView> {
    let Ok(store) = SqliteMemoryStore::open(path) else {
        return Vec::new();
    };
    let owner = PrincipalId::new("operator");
    let mut out = Vec::new();
    let mut after: Option<u64> = None;
    while out.len() < cap {
        let page = match store.list_page(&owner, after, Some(100)) {
            Ok(p) => p,
            Err(_) => break,
        };
        if page.memories.is_empty() {
            break;
        }
        for mem in &page.memories {
            if mem.id.0.len() > MAX_FACT_ID_BYTES {
                continue;
            }
            out.push(MemoryView {
                id: mem.id.0.clone(),
                kind: mem.kind.as_str().to_string(),
                text: mem
                    .body
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(MAX_FACT_CHARS)
                    .collect(),
                updated_at: mem.updated_at,
            });
            if out.len() >= cap {
                break;
            }
        }
        match page.next_seq {
            Some(seq) if page.has_more => after = Some(seq),
            _ => break,
        }
    }
    out
}

pub(crate) fn is_memory_tool(name: &str) -> bool {
    matches!(name, "retain" | "recall" | "memory_edit")
}

struct MemoryToolContext {
    store: SharedStore,
    owner: PrincipalId,
    scope: SessionMemoryScope,
    session_id: Uuid,
    authority: Option<Arc<dyn RoomMemoryAuthority>>,
}

impl MemoryToolContext {
    fn tools(self) -> Vec<SharedTool> {
        let ctx = Arc::new(self);
        [MemoryVerb::Retain, MemoryVerb::Recall, MemoryVerb::Edit]
            .into_iter()
            .map(|verb| {
                Arc::new(MemoryTool {
                    ctx: ctx.clone(),
                    verb,
                }) as SharedTool
            })
            .collect()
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
            MemoryVerb::Retain => "Save one durable fact in this turn's memory scope. Keep credentials out of memories. Returns an ID and revision.",
            MemoryVerb::Recall => "Search this turn's retained facts by case-insensitive substring, newest first. An empty query returns recent facts. Results include IDs and revisions.",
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
            MemoryVerb::Retain => json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "One self-contained fact"},
                    "kind": {"type": "string", "enum": ["fact", "preference", "relationship", "event", "skill"]}
                },
                "required": ["text"]
            }),
            MemoryVerb::Recall => json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Substring to match"},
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
        let ctx = &self.ctx;
        ctx.authorize()?;
        let mut store = ctx.store.lock().unwrap_or_else(|p| p.into_inner());
        // Revalidate after the mutex wait and before any scoped SQLite operation.
        ctx.authorize()?;
        let mut scoped = store.scoped(&ctx.scope, &ctx.owner).map_err(memory_error)?;
        match self.verb {
            MemoryVerb::Retain => {
                let text = args["text"].as_str().ok_or("missing 'text'")?;
                let kind = match args["kind"].as_str() {
                    Some("preference") => MemoryKind::Preference,
                    Some("relationship") => MemoryKind::Relationship,
                    Some("event") => MemoryKind::Event,
                    Some("skill") => MemoryKind::Skill,
                    _ => MemoryKind::Fact,
                };
                let fact = scoped
                    .retain_fact(text, kind, ctx.session_id, unix_secs())
                    .map_err(memory_error)?;
                let mut result = AgentToolResult::text(format!(
                    "retained ({}, seq {}, id {}, revision {}): {}",
                    fact.kind.as_str(),
                    fact.seq,
                    fact.id,
                    fact.revision,
                    fact.text,
                ));
                result.details = json!({"id": fact.id, "revision": fact.revision});
                Ok(result)
            }
            MemoryVerb::Recall => {
                let query = args["query"].as_str().unwrap_or("").trim();
                let limit = args["limit"]
                    .as_u64()
                    .map(|l| l.clamp(1, RECALL_MAX_LIMIT as u64) as usize)
                    .unwrap_or(RECALL_DEFAULT_LIMIT);
                let hits = scoped
                    .recall_facts(&query.to_lowercase(), limit)
                    .map_err(memory_error)?;
                if hits.is_empty() {
                    let message = if query.is_empty() {
                        "(no memories retained yet)"
                    } else {
                        "(no memories match)"
                    };
                    return Ok(AgentToolResult::text(message.to_string()));
                }
                use std::fmt::Write as _;
                let mut out = String::new();
                for fact in &hits {
                    let _ = writeln!(
                        out,
                        "[{} #{} id={:?} revision={}] {}{}",
                        fact.kind.as_str(),
                        fact.seq,
                        fact.id.0,
                        fact.revision,
                        fact.text,
                        if fact.truncated {
                            " [preview truncated]"
                        } else {
                            ""
                        },
                    );
                }
                let mut result = AgentToolResult::text(out);
                result.details = json!(hits
                    .iter()
                    .map(|fact| { json!({"id": fact.id, "revision": fact.revision}) })
                    .collect::<Vec<_>>());
                Ok(result)
            }
            MemoryVerb::Edit => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct EditArgs {
                    operation: String,
                    id: MemoryId,
                    expected_revision: u64,
                    text: Option<String>,
                }
                let edit: EditArgs =
                    serde_json::from_value(args).map_err(|_| "invalid memory_edit arguments")?;
                let action = match (edit.operation.as_str(), edit.text.as_deref()) {
                    ("update", Some(text)) => MemoryEdit::Update(text),
                    ("invalidate", None) => MemoryEdit::Invalidate,
                    ("forget", None) => MemoryEdit::Forget,
                    _ => return Err("invalid memory_edit operation or text".into()),
                };
                let revision = scoped
                    .edit_fact(
                        &edit.id,
                        edit.expected_revision,
                        action,
                        ctx.session_id,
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
    }
}

fn memory_error(error: MemoryError) -> String {
    match error {
        MemoryError::NotFound => "memory_not_found".into(),
        MemoryError::Conflict => "memory_revision_conflict".into(),
        MemoryError::Credential => "memory_credential_refused".into(),
        MemoryError::Disabled => "memory_disabled".into(),
        MemoryError::BadInput(message) => message,
        MemoryError::Db(_) | MemoryError::Encode(_) => "memory_storage_unavailable".into(),
    }
}

fn unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let tools = factory.local_tools(SessionMemoryScope::Operator, Uuid::new_v4());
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

        // Substring hit, case-insensitive.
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

    #[tokio::test]
    async fn retain_rejects_dumps() {
        let factory = MemoryToolsFactory {
            store: Arc::new(Mutex::new(SqliteMemoryStore::open_in_memory().unwrap())),
        };
        let tools = factory.local_tools(SessionMemoryScope::Operator, Uuid::new_v4());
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
        let session_id = Uuid::new_v4();
        let scope = SessionMemoryScope::for_project(Uuid::new_v4());
        let tools = factory.local_tools(scope.clone(), session_id);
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
        let operator = factory.local_tools(SessionMemoryScope::Operator, session_id);
        for other in [operator, room.tools(session_id)] {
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
        let reopened = factory.local_tools(scope, session_id);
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
        let operator_tools = factory.local_tools(SessionMemoryScope::Operator, Uuid::new_v4());
        let tools_a = room_a.tools(Uuid::new_v4());
        let tools_b = room_b.tools(Uuid::new_v4());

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
        let first_tools = first.tools(Uuid::new_v4());
        let second_tools = second.tools(Uuid::new_v4());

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
        let tools = admitted.tools(Uuid::new_v4());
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
        let tools = admitted.tools(Uuid::new_v4());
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
        assert_eq!(authority.calls.load(Ordering::SeqCst), 7);
        // The unguarded opaque partition-only handle can inspect the synthetic
        // fixture after refusal; no refused retain row was added.
        let check = factory
            .admit_room(&TestAdmission("callback-room".into()))
            .unwrap();
        let recalled = check.tools(Uuid::new_v4())[1]
            .execute("verify", json!({}))
            .await
            .unwrap();
        let text = recalled.content[0].as_text().unwrap();
        assert!(text.contains("room fact"));
        assert!(!text.contains("revoked fact"));
        let ordinary = factory.local_tools(SessionMemoryScope::Operator, Uuid::new_v4());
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
        assert_eq!(authority.calls.load(Ordering::SeqCst), 7);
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
            let tool = admitted.tools(Uuid::new_v4()).remove(tool_index);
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
                .block_on(check.tools(Uuid::new_v4())[1].execute("verify", json!({})))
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

    #[test]
    fn list_memories_missing_store_returns_empty_not_error() {
        let temp = tempfile::tempdir().unwrap();
        // SQLite cannot open or create a file inside a nonexistent directory,
        // so this exercises the unopenable-store contract of the picker.
        let missing = temp.path().join("no-such-dir").join("memory.sqlite");
        assert!(!missing.parent().unwrap().exists());
        let views = list_memories(&missing, 5);
        assert!(views.is_empty(), "missing store must list no memories");
    }

    #[test]
    fn list_memories_caps_pages_and_flattens_views() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("memory.sqlite");
        let mut store = SqliteMemoryStore::open(&path).unwrap();
        let owner = PrincipalId::new("operator");
        let session = Uuid::new_v4();
        let now = unix_secs();
        let retained = [
            ("deploys the daemon from main only", MemoryKind::Fact),
            ("the health path is /health", MemoryKind::Preference),
            ("pairs with Jake weekly", MemoryKind::Relationship),
        ];
        let mut facts = Vec::new();
        {
            let mut scoped = store.scoped(&SessionMemoryScope::Operator, &owner).unwrap();
            for (text, kind) in retained {
                facts.push(scoped.retain_fact(text, kind, session, now).unwrap());
            }
        }

        let capped = list_memories(&path, 2);
        assert_eq!(capped.len(), 2, "cap must bound the returned page");
        let full = list_memories(&path, 10);
        assert_eq!(
            full.len(),
            3,
            "cap above the row count returns every memory"
        );

        // Newest first: the last-retained fact leads both lists.
        assert_eq!(capped[0].id, facts[2].id.0);
        assert_eq!(full[0].id, facts[2].id.0);

        // Each view flattens the stored row to id, kind string and text.
        for fact in &facts {
            let view = full
                .iter()
                .find(|v| v.id == fact.id.0)
                .expect("every retained memory must be listed");
            assert_eq!(view.kind, fact.kind.as_str());
            assert_eq!(view.text, fact.text);
        }
    }
}
