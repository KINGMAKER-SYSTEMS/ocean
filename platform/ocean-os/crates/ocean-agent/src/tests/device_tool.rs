use super::session_goal::{goal_runtime, Requests};
use super::*;

/// The daemon's own tool, which its description tells from a namesake.
struct Machines;

#[async_trait]
impl ocean_runtime::AgentTool for Machines {
    fn name(&self) -> &str {
        DEVICE_ACTION_TOOL
    }
    fn description(&self) -> &str {
        "the owner's machines"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object" })
    }
    async fn execute(&self, _: &str, _: Value) -> Result<ocean_runtime::AgentToolResult, String> {
        unreachable!("no model calls it")
    }
}

/// Name and description of each tool that a turn offers the model.
async fn offered(control: PromptControl) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let runtime = goal_runtime(dir.path(), &requests);
    let mut request = prompt_req("go on", None);
    request.cwd = dir.path().display().to_string();
    let answer = runtime.prompt(request, control).await;
    assert!(answer.ok, "{}", answer.stderr);
    let request = requests.0.lock().unwrap().remove(0);
    let tools = request.tools.into_iter();
    tools.map(|tool| (tool.name, tool.description)).collect()
}

fn chat() -> PromptControl {
    PromptControl::yolo(true)
}

fn with_machines(control: PromptControl) -> PromptControl {
    let handle = DeviceToolHandle::new(Arc::new(Machines)).unwrap();
    control.with_device_tool(Some(handle))
}

fn list(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[tokio::test]
async fn the_owners_machines_come_after_the_tools_a_chat_has_anyway() {
    assert!(DeviceToolHandle::new(tool("bash")).is_none());
    let plain = offered(chat()).await;
    let mut tools = offered(with_machines(chat())).await;
    let last = tools.pop().unwrap();
    assert_eq!(last.0, DEVICE_ACTION_TOOL);
    assert_eq!(last.1, "the owner's machines");
    assert_eq!(tools, plain);
}

#[tokio::test]
async fn an_ordinary_tool_never_passes_for_the_machines() {
    // As from an extension or an MCP server, with and without machines.
    let namesake = || vec![tool(DEVICE_ACTION_TOOL)];
    let plain = offered(chat()).await;
    assert_eq!(offered(chat().with_extra_tools(namesake())).await, plain);
    let tools = offered(with_machines(chat().with_extra_tools(namesake()))).await;
    let devices: Vec<_> = tools
        .iter()
        .filter(|(name, _)| name == DEVICE_ACTION_TOOL)
        .collect();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].1, "the owner's machines");
}

#[tokio::test]
async fn a_turn_that_does_not_name_the_machines_has_none() {
    let read = || list(&["read"]);
    let both = || list(&["read", DEVICE_ACTION_TOOL]);
    for (control, names) in [
        (chat().without_tools(), &[][..]),
        (chat().with_tool_allowlist(read()), &["read"]),
        (chat().with_strict_tool_allowlist(read()), &["read"]),
        (chat().with_authorized_capabilities(read()), &["read"]),
        (
            chat().with_authorized_capabilities(list(&["read", "device:box:status"])),
            &["read"],
        ),
        (
            chat().with_tool_allowlist(both()),
            &["read", DEVICE_ACTION_TOOL],
        ),
        (
            chat().with_strict_tool_allowlist(both()),
            &["read", DEVICE_ACTION_TOOL],
        ),
        (
            chat().with_authorized_capabilities(both()),
            &["read", DEVICE_ACTION_TOOL],
        ),
    ] {
        let tools = offered(with_machines(control)).await;
        let tools: Vec<_> = tools.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(tools, names);
    }
}

/// A list may name the tool on a computer without machines: that is no mistake
/// in the list.
#[tokio::test]
async fn a_list_may_name_the_machines_where_there_are_none() {
    let both = list(&["read", DEVICE_ACTION_TOOL]);
    let tools = offered(chat().with_tool_allowlist(both)).await;
    assert_eq!(tools.len(), 1);
}

/// A room turn has the version that checks its grants, or none.
#[tokio::test]
async fn a_room_turn_never_has_the_machines_of_a_chat() {
    let room = |tools| {
        let tools = AdmittedRoomTurnTools::from_admission(&TestRoomHistoryAdmission, tools);
        with_machines(chat()).with_room_turn_tools(tools.unwrap())
    };
    let devices = async |control| {
        let mut tools = offered(control).await;
        tools.retain(|(name, _)| name == DEVICE_ACTION_TOOL);
        tools
    };
    assert_eq!(devices(room(vec![tool("room_ask")])).await, []);
    let granted = devices(room(vec![tool(DEVICE_ACTION_TOOL)])).await;
    assert_eq!(granted.len(), 1);
    assert_ne!(granted[0].1, "the owner's machines");
    let bare_room = with_machines(chat()).without_operator_memory();
    assert_eq!(devices(bare_room).await, []);
}
