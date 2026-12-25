//! Sections 19.3 and 19.4 of the Stage A manifest for the writer: every change
//! names the revision it is for, what a preview shows is stable, and no secret is
//! ever in a file.

use super::*;

#[test]
fn a_change_for_another_revision_writes_nothing() {
    let _gate_guard = TEST_GATE_LOCK.blocking_lock();
    let h = Harness::new();
    let digest = h.install(0, &h.noop("v1", "1.0.0")).digest.unwrap();
    h.trust(1, &digest);
    let before = h.bytes();
    let next = h.noop("v2", "2.0.0");
    for revision in [1, 3] {
        let everywhere = EnablementScope::Global;
        let enabled = h.writer.enable(ID, revision, everywhere, &HashSet::new());
        assert_eq!(code(enabled), REVISION_CONFLICT);
        let updated = h.writer.update(ID, revision, h.acquire(&next), &Stopped);
        assert_eq!(code(updated), REVISION_CONFLICT);
        let removed = h.writer.remove(ID, revision, true, &Stopped);
        assert_eq!(code(removed), REVISION_CONFLICT);
    }
    assert_eq!(h.bytes(), before);
    h.assert_no_transaction_residue();
}

/// A service is not confined, so Ocean must not let a grant say that it is.
#[test]
fn a_package_that_wants_folders_is_refused_like_one_that_wants_the_network() {
    let _gate_guard = TEST_GATE_LOCK.blocking_lock();
    let h = Harness::new();
    let wants = "filesystem = [\"project-root\"]\nenv = [\"NOOP_TOKEN\"]\n";
    let package = h.package("folders", "1.0.0", "0.1.0", wants);
    let digest = h.install(0, &package).digest.unwrap();
    let mut request = h.trust_request(1, &digest);
    request.service_grants[0].secret_bindings.clear();
    request.capabilities = CapabilitySet {
        filesystem: vec!["project-root".into()],
        ..CapabilitySet::default()
    };
    let refused = "declaration_policy_rejected";
    assert_eq!(code(h.preview(request.clone())), refused);
    request.capabilities = CapabilitySet {
        env: vec!["NOOP_TOKEN".into()],
        ..CapabilitySet::default()
    };
    h.apply(request).unwrap();
    let everywhere = EnablementScope::Global;
    let enabled = h.writer.enable(ID, 2, everywhere, &HashSet::new());
    assert_eq!(code(enabled), refused);
}

/// For each kind of difference, the order in which somebody lists the grants
/// changes neither the preview nor its confirmation.
#[test]
fn a_preview_does_not_depend_on_the_order_of_its_grants() {
    let _gate_guard = TEST_GATE_LOCK.blocking_lock();
    let h = Harness::new();
    let wants = "env = [\"A\", \"B\", \"C\"]\nsecrets = [\"env:OCEAN_A\", \"env:OCEAN_B\", \"env:OCEAN_C\"]\n";
    let digest = h.install(0, &h.package("wide", "1.0.0", "0.1.0", wants));
    let digest = digest.digest.unwrap();
    let secrets = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .map(|name| format!("env:OCEAN_{name}"))
            .collect()
    };
    // Grants these names, and binds a secret to each of `bound` if there is one.
    let apply = |revision, env: &[&str], secret: &[&str], bound: Option<&[&str]>| {
        let request = |reversed: bool| {
            let ordered = |names: &[&str]| -> Vec<String> {
                let mut names: Vec<_> = names.iter().map(ToString::to_string).collect();
                if reversed {
                    names.reverse();
                }
                names
            };
            let bind = |target: &String| SecretBinding {
                target_env: target.clone(),
                reference: format!("env:OCEAN_{target}"),
            };
            TrustRequest {
                expected_state_revision: revision,
                digest: digest.clone(),
                capabilities: CapabilitySet {
                    env: ordered(env),
                    secrets: secrets(&ordered(secret).iter().map(|s| &**s).collect::<Vec<_>>()),
                    ..CapabilitySet::default()
                },
                service_grants: Vec::from_iter(bound.map(|bound| ServiceGrantRequest {
                    service_id: "lifecycle".into(),
                    native_process_ack: true,
                    secret_bindings: ordered(bound).iter().map(bind).collect(),
                })),
                confirm_grant_diff: None,
            }
        };
        let preview = h.preview(request(false)).unwrap();
        assert_eq!(preview, h.preview(request(true)).unwrap());
        let mut confirmed = request(true);
        confirmed.confirm_grant_diff = Some(preview.confirmation.clone());
        let applied = h.writer.trust(ID, confirmed).unwrap();
        assert!(matches!(applied, TrustResult::Applied(_)));
        assert_eq!(h.revision(), revision + 1);
        (preview.added, preview.removed)
    };
    let nothing = CapabilitySet::default();
    let (ab, abc) = (&["A", "B"][..], &["A", "B", "C"][..]);

    apply(1, ab, &[], None);
    // Only the acknowledgement of the service.
    let (added, removed) = apply(2, ab, &[], Some(&[]));
    assert_eq!(added.capabilities, nothing);
    assert_eq!(added.service_grants.len(), 1);
    assert_eq!(removed, GrantSide::default());
    // More rights.
    let (added, removed) = apply(3, abc, abc, Some(&[]));
    assert_eq!(added.capabilities.env, ["C"]);
    assert_eq!(added.capabilities.secrets, secrets(abc));
    assert!(added.service_grants.is_empty());
    assert_eq!(removed, GrantSide::default());
    // Only bindings.
    let (added, removed) = apply(4, abc, abc, Some(abc));
    assert_eq!([&added.capabilities, &removed.capabilities], [&nothing; 2]);
    assert_eq!(added.service_grants[0].secret_bindings.len(), 3);
    assert!(removed.service_grants[0].secret_bindings.is_empty());
    // Fewer rights.
    let (added, removed) = apply(5, ab, ab, Some(ab));
    assert_eq!(added.capabilities, nothing);
    assert_eq!(removed.capabilities.env, ["C"]);
    assert_eq!(removed.capabilities.secrets, secrets(&["C"]));
    let state = h.state().unwrap();
    let bound = state.snapshot.service_grants[0].secret_bindings.iter();
    let bound: Vec<_> = bound.map(|binding| &binding.target_env).collect();
    assert_eq!(bound, ab);
}

/// Whether a file below `folder` has `text` in it, apart from the files `skipped`.
fn is_in_a_file(folder: &Path, text: &str, skipped: &dyn Fn(&Path) -> bool) -> bool {
    fs::read_dir(folder).unwrap().any(|entry| {
        let entry = entry.unwrap();
        let (path, kind) = (entry.path(), entry.file_type().unwrap());
        if skipped(&path) {
            false
        } else if kind.is_dir() {
            is_in_a_file(&path, text, skipped)
        } else {
            kind.is_file() && String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(text)
        }
    })
}

/// A grant names the variable that holds a secret. Whatever change is interrupted,
/// and wherever, the value is in no file.
#[test]
fn an_interrupted_change_leaves_no_secret_in_a_file() {
    let _gate_guard = TEST_GATE_LOCK.blocking_lock();
    let _env = crate::tests::process_env_guard();
    let _before = crate::tests::TestEnvRestore::capture(&["OCEAN_NOOP_TOKEN"]);
    let secret = format!("secret-{}", Uuid::new_v4());
    std::env::set_var("OCEAN_NOOP_TOKEN", &secret);
    let all = |_: &Path| false;
    for scenario in [
        Scenario::Install,
        Scenario::Update,
        Scenario::Trust,
        Scenario::Enable,
        Scenario::Disable,
        Scenario::Remove,
    ] {
        for point in CRASH_POINTS {
            let mut prepared = prepare(scenario);
            let revision = prepared.h.revision();
            prepared.h.writer.crash_at(Some(point));
            let died = perform(&mut prepared, scenario, revision);
            assert_eq!(code(died), "simulated_crash");
            prepared.h.writer.crash_at(None);
            let h = &prepared.h;
            let config = h.config.path();
            assert!(
                !is_in_a_file(config, &secret, &all),
                "{scenario:?} {point:?}"
            );
            if scenario == Scenario::Trust && point == CrashPoint::AfterJournal {
                // What this looks at has the new grant, in files of the change itself.
                let published = |path: &Path| {
                    let name = path.strip_prefix(h.root()).unwrap_or(path);
                    name.starts_with("store")
                        || name
                            .extension()
                            .is_some_and(|_| name.components().count() == 1)
                };
                assert!(is_in_a_file(config, "env:OCEAN_NOOP_TOKEN", &published));
            }
            h.writer.recover().unwrap();
            assert!(
                !is_in_a_file(config, &secret, &all),
                "{scenario:?} {point:?}"
            );
        }
    }
}
