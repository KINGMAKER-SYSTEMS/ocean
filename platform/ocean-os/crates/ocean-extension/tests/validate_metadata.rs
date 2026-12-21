use ocean_extension::{ExtensionManifestError, RawOceanExtensionManifest};
use semver::Version;
use std::path::PathBuf;

const MINIMAL: &str = r#"
schema_version = 1
id = "example.valid"
name = "Valid"
version = "1.2.3"
min_ocean_version = "0.8.0"
"#;

fn validate(input: &str, host: &str) -> Result<(), ExtensionManifestError> {
    RawOceanExtensionManifest::parse(input)
        .expect("manifest literal parses")
        .validate_metadata(&Version::parse(host).unwrap())
        .map(|_| ())
}

#[test]
fn schema_version_two_is_rejected() {
    let input = MINIMAL.replace("schema_version = 1", "schema_version = 2");
    assert!(matches!(
        validate(&input, "1.0.0"),
        Err(ExtensionManifestError::UnsupportedSchemaVersion { found: 2 })
    ));
}

#[test]
fn host_older_than_minimum_is_incompatible() {
    match validate(MINIMAL, "0.7.9") {
        Err(ExtensionManifestError::IncompatibleHost { host, minimum }) => {
            assert_eq!(host, Version::new(0, 7, 9));
            assert_eq!(minimum, Version::new(0, 8, 0));
        }
        other => panic!("expected IncompatibleHost, got {other:?}"),
    }
}

#[test]
fn host_equal_to_minimum_or_newer_is_accepted() {
    validate(MINIMAL, "0.8.0").expect("host equal to minimum is compatible");
    validate(MINIMAL, "0.10.0").expect("newer host is compatible");
}

#[test]
fn resources_of_different_kinds_sharing_an_id_are_rejected() {
    let input = format!(
        "{MINIMAL}\n[[plugins]]\nid = \"shared\"\npath = \"plugins/a\"\n\n[[agents]]\nid = \"shared\"\npath = \"agents/a\"\n"
    );
    match validate(&input, "1.0.0") {
        Err(ExtensionManifestError::DuplicateResourceId { id }) => assert_eq!(id, "shared"),
        other => panic!("expected DuplicateResourceId, got {other:?}"),
    }
}

#[test]
fn escaping_or_absolute_resource_paths_are_rejected_without_filesystem_access() {
    for path in ["../outside", "plugins/../../outside", "/etc/passwd"] {
        let input = format!("{MINIMAL}\n[[plugins]]\nid = \"tools\"\npath = \"{path}\"\n");
        match validate(&input, "1.0.0") {
            Err(ExtensionManifestError::InvalidResourcePath {
                kind,
                id,
                path: reported,
                ..
            }) => {
                assert_eq!(kind, "plugin", "{path}");
                assert_eq!(id.as_deref(), Some("tools"), "{path}");
                assert_eq!(reported, PathBuf::from(path));
            }
            other => panic!("expected InvalidResourcePath for {path}, got {other:?}"),
        }
    }
}
