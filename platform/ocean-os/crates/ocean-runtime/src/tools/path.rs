use std::path::{Path, PathBuf};

/// Resolve a model-supplied filesystem path against the turn's bound cwd.
///
/// Absolute paths are left untouched. Relative paths are interpreted relative to
/// the session/turn cwd, not the daemon process cwd. If a tool is used outside a
/// session context (tests/ad-hoc default_tools), it preserves the historical
/// process-cwd behaviour by returning the relative path unchanged.
pub(crate) fn resolve_against_cwd(cwd: Option<&Path>, path: &str) -> PathBuf {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        p
    } else if let Some(cwd) = cwd {
        cwd.join(p)
    } else {
        p
    }
}

/// [`AgentTool::places`] for a tool that works in `cwd` and gets these paths.
///
/// [`AgentTool::places`]: crate::types::AgentTool::places
pub(crate) fn places<'a>(
    cwd: Option<&Path>,
    named: impl IntoIterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let named = named.into_iter().map(|path| resolve_against_cwd(cwd, path));
    cwd.map(Path::to_owned).into_iter().chain(named).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = if cfg!(windows) {
        "C:/session"
    } else {
        "/session"
    };

    #[test]
    fn absolute_path_is_unchanged_with_or_without_cwd() {
        let path = if cfg!(windows) {
            "C:/other/file"
        } else {
            "/other/file"
        };
        for cwd in [Some(Path::new(CWD)), None] {
            assert_eq!(resolve_against_cwd(cwd, path).as_os_str(), path);
        }
    }

    #[test]
    fn relative_path_uses_session_cwd() {
        let cwd = Path::new(CWD);
        assert_eq!(
            resolve_against_cwd(Some(cwd), "src/file"),
            cwd.join("src/file")
        );
    }

    #[test]
    fn relative_path_without_cwd_stays_relative() {
        assert_eq!(resolve_against_cwd(None, "src/file"), Path::new("src/file"));
    }

    #[test]
    fn joining_preserves_parent_and_current_directory_components() {
        let cwd = Path::new(CWD);
        for path in ["../x", "."] {
            // Path equality ignores a trailing dot component.
            assert_eq!(
                resolve_against_cwd(Some(cwd), path).as_os_str(),
                cwd.join(path).as_os_str()
            );
        }
    }
}
