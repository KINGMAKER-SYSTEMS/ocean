//! Which files and folders hold credentials, by their names.

use std::ffi::OsStr;
use std::path::Path;

/// Folders under home whose whole contents are private.
pub const PRIVATE_FOLDERS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".config/gcloud",
    ".config/gh",
    ".config/anthropic",
    ".codex",
    ".claude",
    ".kube",
    ".docker",
    ".local/state/ocean",
    "Library/Keychains",
];

/// The names of private files, without the variants of `.env`.
pub const PRIVATE_NAMES: &[&str] = &[
    ".env",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "auth.json",
    "mcp-logins.json",
];

/// How the names of private files can end.
pub const PRIVATE_ENDINGS: &[&str] = &[".pem", ".key", ".p12", ".pfx"];

/// Every other `.env.<name>` is private.
pub const PUBLIC_ENV_FILES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// `name` for a comparison that ignores case.
pub fn fold_case(name: &OsStr) -> String {
    // Upper then lower also folds characters such as `ſ` that a
    // case-insensitive filesystem treats as ASCII letters.
    name.to_string_lossy().to_uppercase().to_lowercase()
}

/// True when the file name of `path` is one that conventionally holds
/// credentials, so Ocean must neither serve, list nor copy it. Matching is
/// case-insensitive.
pub fn is_private_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = fold_case(name);
    if PUBLIC_ENV_FILES.contains(&name.as_str()) {
        return false;
    }
    PRIVATE_NAMES.contains(&name.as_str())
        || name.starts_with(".env.")
        || PRIVATE_ENDINGS.iter().any(|ending| name.ends_with(ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_file_is_known_by_its_name() {
        for name in [
            ".env",
            "a/.ENV.local",
            "auth.json",
            "keys/site.pem",
            ".npmrc",
        ] {
            assert!(is_private_path(Path::new(name)), "{name}");
        }
        for name in [".env.example", "env.rs", "a.pem/b.rs", "auth.json.rs", "/"] {
            assert!(!is_private_path(Path::new(name)), "{name}");
        }
    }
}
