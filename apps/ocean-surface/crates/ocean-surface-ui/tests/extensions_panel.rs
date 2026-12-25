//! The extensions panel: how a phone reaches it, and that it only reads.
//!
//! The header row and the command palette both open it, so the compiler does not
//! miss the row when it goes, and a phone has no palette.

fn code(file: &str) -> String {
    let path = format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(&path).unwrap();
    let (code, _) = source.split_once("#[cfg(test)]").unwrap();
    code.split_whitespace().collect()
}

#[test]
fn the_header_menu_opens_it() {
    assert!(code("app.rs").contains("extensions.show();}>\"Extensions\"</button>"));
}

#[test]
fn its_one_request_is_a_read() {
    let panel = code("extensions_panel.rs");
    assert_eq!(panel.matches("Request::").count(), 1);
    assert!(panel.contains("Request::get("));
}
