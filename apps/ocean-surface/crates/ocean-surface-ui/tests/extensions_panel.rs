//! The extensions panel: how a phone reaches it through a proxy, and that it only
//! reads.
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

/// Ocean shows them only on its own computer.
#[test]
fn a_connected_device_does_not_offer_it() {
    let app = code("app.rs");
    let row =
        "<Showwhen=move||device.offers(Feature::Extensions)><buttonclass=\"ocean-more__item\"\
               type=\"button\"role=\"menuitem\"on:click=move|_|{ifletSome(d)=more_ref.get()\
               {let_=d.remove_attribute(\"open\");}extensions.show();}";
    assert!(app.contains(row));
    let command = "slash:Some(\"/extensions\"),\
                   enabled:Signal::derive(move||device.offers(Feature::Extensions)),";
    assert!(app.contains(command));
}

#[test]
fn its_one_request_is_a_read() {
    let panel = code("extensions_panel.rs");
    assert_eq!(panel.matches("Request::").count(), 1);
    assert!(panel.contains("Request::get("));
}
