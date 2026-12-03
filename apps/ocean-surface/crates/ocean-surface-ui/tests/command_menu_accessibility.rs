//! Pin the CSR view wiring; selection edge cases also have slash_menu unit tests.
const PALETTE: &str = include_str!("../src/palette.rs");
const SLASH: &str = include_str!("../src/slash_menu.rs");
const APP: &str = include_str!("../src/app.rs");

#[test]
fn palette_exposes_dialog_combobox_and_selected_options() {
    for attribute in [
        "role=\"dialog\"",
        "aria-modal=\"true\"",
        "aria-label=\"Command palette\"",
        "role=\"combobox\"",
        "aria-label=\"Search commands\"",
        "aria-autocomplete=\"list\"",
        "aria-expanded=\"true\"",
        "aria-controls=\"palette-results\"",
        "id=\"palette-results\" role=\"listbox\"",
        "role=\"option\"",
        "id=palette_option_id(cmd_id)",
        "aria-selected=move || is_selected().to_string()",
        "aria-disabled=\"false\"",
        "role=\"status\"",
    ] {
        assert!(PALETTE.contains(attribute), "missing {attribute}");
    }
    let active = PALETTE
        .split("aria-activedescendant=move ||")
        .nth(1)
        .unwrap()
        .split("type=\"text\"")
        .next()
        .unwrap();
    assert!(active.contains("commands.get(selected_index.get())"));
    assert!(active.contains(".map(|sc| palette_option_id(sc.command.id))"));
    // Same-scope filtering must refresh the keyed group's actual option nodes.
    assert!(PALETTE.contains("cmds.iter().map(|sc| sc.command.id).collect::<Vec<_>>()"));
}

#[test]
fn slash_options_and_focused_composer_share_ids_and_selection() {
    for attribute in [
        "id=SLASH_LISTBOX_ID role=\"listbox\"",
        "aria-label=\"Slash commands\"",
        "role=\"option\"",
        "id=slash_option_id(&row.id)",
        "aria-selected=is_selected.to_string()",
        "aria-disabled=is_disabled.to_string()",
    ] {
        assert!(SLASH.contains(attribute), "missing {attribute}");
    }
    for attribute in [
        "role=move || if slash_open.get() { \"combobox\" } else { \"textbox\" }",
        "aria-label=\"Message Ocean\"",
        "aria-expanded=move || slash_open.get().to_string()",
        "aria-controls=move || slash_open.get().then_some(SLASH_LISTBOX_ID)",
        "slash_items.with(|items| slash_active_descendant(items, slash_selected.get()))",
    ] {
        assert!(APP.contains(attribute), "missing {attribute}");
    }
    assert!(APP.contains("aria-activedescendant=move ||"));
    assert!(
        SLASH.contains("if enabled {\n                                on_pick.run(id.clone());")
    );
}
