use ocean_extension::{ExternalKind, RestartPolicy, ServiceHealthKind};
use serde_json::json;

#[test]
fn restart_policy_wire_names() {
    let variant = RestartPolicy::OnFailure;
    assert_eq!(variant.as_str(), "on-failure");
    assert_eq!(variant.to_string(), variant.as_str());
    assert_eq!(
        serde_json::from_value::<RestartPolicy>(json!(variant.as_str())).unwrap(),
        variant
    );
    assert!(serde_json::from_value::<RestartPolicy>(json!("always")).is_err());
}

#[test]
fn service_health_kind_wire_names() {
    let variant = ServiceHealthKind::Process;
    assert_eq!(variant.as_str(), "process");
    assert_eq!(variant.to_string(), variant.as_str());
    assert_eq!(
        serde_json::from_value::<ServiceHealthKind>(json!(variant.as_str())).unwrap(),
        variant
    );
    assert!(serde_json::from_value::<ServiceHealthKind>(json!("http")).is_err());
}

#[test]
fn external_kind_wire_names() {
    let variant = ExternalKind::Herdr;
    assert_eq!(variant.as_str(), "herdr");
    assert_eq!(variant.to_string(), variant.as_str());
    assert_eq!(
        serde_json::from_value::<ExternalKind>(json!(variant.as_str())).unwrap(),
        variant
    );
    assert!(serde_json::from_value::<ExternalKind>(json!("tmux")).is_err());
}
