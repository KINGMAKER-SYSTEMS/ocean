use ocean_agent::{resolve_new_session_client_type, HEADLESS_CLIENT_TYPE};

#[test]
fn preserves_present_client_type() {
    assert_eq!(
        resolve_new_session_client_type(Some("factory-console".to_string())),
        "factory-console"
    );
}

#[test]
fn preserves_surrounding_whitespace() {
    assert_eq!(
        resolve_new_session_client_type(Some(" tui ".to_string())),
        " tui "
    );
}

#[test]
fn defaults_absent_client_type_to_headless() {
    assert_eq!(resolve_new_session_client_type(None), HEADLESS_CLIENT_TYPE);
}

#[test]
fn defaults_empty_client_type_to_headless() {
    assert_eq!(
        resolve_new_session_client_type(Some(String::new())),
        HEADLESS_CLIENT_TYPE
    );
}

#[test]
fn defaults_whitespace_only_client_type_to_headless() {
    assert_eq!(
        resolve_new_session_client_type(Some("  \t".to_string())),
        HEADLESS_CLIENT_TYPE
    );
}
