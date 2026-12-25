//! Section 19.4 of the Stage A manifest for state that somebody else wrote: grants
//! that say too much, files that are too large and payload files with a second name.

use super::*;

#[test]
fn a_service_grant_has_to_be_in_order_trusted_declared_and_asked_for() {
    let fixture = fixture(true, true);
    let read = |fixture: &Fixture, grants: &[(&str, Value)]| {
        let rows: Vec<Value> = grants
            .iter()
            .map(|(service, bindings)| {
                json!({
                    "id": ID,
                    "digest": fixture.digest,
                    "service_id": service,
                    "native_process_ack": true,
                    "secret_bindings": bindings,
                })
            })
            .collect();
        write_json(
            &fixture.config.path().join("extensions/service-grants.json"),
            &json!({"schema_version": 1, "state_revision": 7, "service_grants": rows}),
        );
        read_locked_state(fixture.config.path()).err()
    };
    assert_eq!(read(&fixture, &[("bridge", json!([]))]), None);
    let binding = |target, source| json!({"target_env": target, "reference": source});
    let twice = [
        binding("ALPHA", "env:SHARED"),
        binding("BRAVO", "env:SHARED"),
    ];
    for (grants, record) in [
        (
            &[("zeta", json!([])), ("bridge", json!([]))][..],
            "service-grant-order",
        ),
        (&[("ghost", json!([]))], "service-grant-service"),
        (
            &[("bridge", json!([binding("EXAMPLE_ENV", "env:OTHER")]))],
            "secret-binding-authority",
        ),
        (&[("bridge", json!(twice))], "secret-binding"),
        (
            &[(
                "bridge",
                json!([binding("OCEAN_EXTENSION_ID", "env:SOURCE")]),
            )],
            "secret-binding",
        ),
        (
            &[("bridge", json!([binding("TMPDIR", "env:SOURCE")]))],
            "secret-binding",
        ),
    ] {
        let refused = Some(StateError::InvalidRecord(record));
        assert_eq!(read(&fixture, grants), refused, "{grants:?}");
    }
    let untrusted = super::fixture(false, true);
    let refused = Some(StateError::InvalidRecord("service-grant-trust"));
    assert_eq!(read(&untrusted, &[("bridge", json!([]))]), refused);
}

#[test]
fn a_state_file_or_a_manifest_that_is_too_large_is_not_read() {
    let fixture = fixture(true, true);
    let trust = fixture.config.path().join("extensions/trust.json");
    let mut content: Value = serde_json::from_slice(&fs::read(&trust).unwrap()).unwrap();
    content["padding"] = json!("x".repeat(STATE_FILE_LIMIT as usize));
    write_json(&trust, &content);
    assert_eq!(
        read_locked_state(fixture.config.path()).err(),
        Some(StateError::Oversized("trust.json"))
    );

    let package = tempfile::tempdir().unwrap();
    let padding = "x".repeat(MANIFEST_FILE_LIMIT as usize);
    let manifest = format!("{}# {padding}\n", package_manifest());
    fs::write(package.path().join("ocean-extension.toml"), manifest).unwrap();
    assert_eq!(
        snapshot_package(&File::open(package.path()).unwrap()).err(),
        Some(StateError::Oversized("ocean-extension.toml"))
    );
}

/// Whoever has the other name could change the file after it was checked.
#[cfg(unix)]
#[test]
fn a_payload_file_with_a_second_name_makes_the_package_invalid() {
    let fixture = fixture(true, true);
    let store = fixture.config.path().join("extensions/store").join(ID);
    let payload = store.join(digest_hex(&fixture.digest).unwrap());
    let snapshot = || snapshot_package(&File::open(&payload).unwrap()).err();
    assert_eq!(snapshot(), None);
    fs::hard_link(payload.join("run-me"), store.join("second-name")).unwrap();
    assert_eq!(
        snapshot(),
        Some(StateError::InvalidComponent("extension payload"))
    );
}
