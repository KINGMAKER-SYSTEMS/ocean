use ocean_context::okf::{concept_type, PROFILE};
use std::collections::HashSet;

#[test]
fn every_profile_entry_is_found_by_its_own_name() {
    for entry in PROFILE {
        let found = concept_type(entry.name).unwrap_or_else(|| panic!("{} not found", entry.name));
        assert_eq!(found.name, entry.name);
        assert_eq!(found.backs, entry.backs);
        assert_eq!(found.required, entry.required);
        assert_eq!(found.recommended, entry.recommended);
        assert_eq!(found.maps_from, entry.maps_from);
        assert_eq!(found.links, entry.links);
    }
}

#[test]
fn profile_names_are_unique_and_include_core_types() {
    let names: Vec<&str> = PROFILE.iter().map(|c| c.name).collect();
    let unique: HashSet<&str> = names.iter().copied().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "duplicate PROFILE names: {names:?}"
    );
    for core in ["handoff", "claim", "memory", "agent", "event", "note"] {
        assert!(unique.contains(core), "PROFILE missing {core}");
    }
}

#[test]
fn unknown_empty_uppercase_and_prefix_names_are_none() {
    for name in [
        "unknown", "", "Claim", "CLAIM", "clai", "claim ", " claim", "handoffs",
    ] {
        assert!(concept_type(name).is_none(), "{name:?} should not resolve");
    }
}
