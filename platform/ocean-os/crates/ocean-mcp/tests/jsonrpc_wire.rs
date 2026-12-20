use ocean_mcp::jsonrpc::{Incoming, Notification, Request, RpcError};
use serde_json::{from_value, json, to_value};

#[test]
fn request_includes_numeric_id_and_params() {
    let request = Request::new(7, "tools/call", Some(json!({"name": "lookup"})));
    assert_eq!(
        to_value(request).unwrap(),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "lookup"}
        })
    );
}

#[test]
fn request_omits_absent_params() {
    let request = Request::new(8, "tools/list", None);
    assert_eq!(
        to_value(request).unwrap(),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list"})
    );
}

#[test]
fn notification_omits_id_and_absent_params() {
    let notification = Notification::new("notifications/initialized", None);
    assert_eq!(
        to_value(notification).unwrap(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    );
}

#[test]
fn rpc_error_without_data_round_trips_and_displays_code_and_message() {
    let wire = json!({"code": -32601, "message": "Method not found"});
    let error: RpcError = from_value(wire.clone()).unwrap();
    assert!(error.data.is_none());
    assert_eq!(error.to_string(), "JSON-RPC error -32601: Method not found");
    assert_eq!(to_value(error).unwrap(), wire);
}

#[test]
fn incoming_rejects_mismatched_or_absent_ids() {
    for wire in [
        json!({"id": 8}),
        json!({"id": "abc"}),
        json!({"id": -7}),
        json!({"id": null}),
        json!({}),
    ] {
        let incoming: Incoming = from_value(wire.clone()).unwrap();
        assert!(!incoming.matches_id(7), "unexpected match for {wire}");
    }
}
