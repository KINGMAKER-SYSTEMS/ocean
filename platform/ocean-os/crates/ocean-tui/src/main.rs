use std::{env, path::PathBuf, process::ExitCode};

use clap::Parser;

mod shell;
mod splash;

const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:4780";

/// Without a command, Ocean's terminal workbench opens.
#[derive(Debug, Parser)]
#[command(name = "ocean", about = "Ocean terminal workbench")]
struct Cli {
    #[arg(
        long,
        env = "OCEAN_DAEMON_URL",
        default_value = DEFAULT_DAEMON_URL
    )]
    url: String,

    /// Working directory / project root. Overrides OCEAN_PROJECT and the
    /// current directory. Switch projects at runtime with `/cd <path>` or from
    /// the session rail.
    #[arg(long, env = "OCEAN_PROJECT")]
    project: Option<String>,

    /// Resume an Ocean session by exact id or unambiguous id prefix.
    #[arg(long, env = "OCEAN_SESSION")]
    session: Option<String>,

    /// Resume the most recently updated interactive TUI session.
    #[arg(short = 'c', long = "continue", conflicts_with = "session")]
    continue_session: bool,

    #[command(subcommand)]
    command: Option<ocean_cli::Command>,
}

fn main() -> anyhow::Result<ExitCode> {
    if version_requested(env::args_os().skip(1)) {
        println!("{}", version_line());
        return Ok(ExitCode::SUCCESS);
    }
    let cli = Cli::parse();
    if let Some(command) = cli.command {
        let revision = Some(env!("OCEAN_BUILD_REVISION"));
        return ocean_cli::run(command, &cli.url, cli.project.as_deref(), revision);
    }
    let root = resolve_project_root(cli.project.as_deref());
    shell::run(
        &cli.url,
        root.to_string_lossy().into_owned(),
        cli.session.as_deref(),
        cli.continue_session,
    )?;
    Ok(ExitCode::SUCCESS)
}

fn version_requested(mut args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    matches!(args.next(), Some(arg) if arg == "--version" || arg == "-V")
}

fn version_line() -> String {
    let revision = env!("OCEAN_BUILD_REVISION");
    let short = revision.get(..revision.len().min(9)).unwrap_or(revision);
    let release = match env!("OCEAN_RELEASE_VERSION") {
        "" => "dev",
        version => version,
    };
    format!("ocean {release} ({short})")
}

fn resolve_project_root(cli_project: Option<&str>) -> PathBuf {
    let requested = cli_project
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var("OCEAN_PROJECT")
                .ok()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        });

    match requested {
        Some(path) if path.is_absolute() => path,
        Some(path) => env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path),
        None => env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_project_passes_through() {
        assert_eq!(
            resolve_project_root(Some("/tmp/ocean-project")),
            PathBuf::from("/tmp/ocean-project")
        );
    }

    #[test]
    fn relative_project_resolves_from_launch_cwd() {
        let cwd = env::current_dir().expect("current dir");
        assert_eq!(
            resolve_project_root(Some("nested/project")),
            cwd.join("nested/project")
        );
    }

    #[test]
    fn session_flag_targets_the_native_workbench() {
        let cli = Cli::try_parse_from(["ocean", "--session", "abc123"]).expect("valid CLI");
        assert_eq!(cli.session.as_deref(), Some("abc123"));
        assert!(!cli.continue_session);
    }

    #[test]
    fn continue_flag_parses_long_and_short_forms() {
        let long = Cli::try_parse_from(["ocean", "--continue"]).expect("valid --continue");
        assert!(long.continue_session);
        assert!(long.session.is_none());

        let short = Cli::try_parse_from(["ocean", "-c"]).expect("valid -c");
        assert!(short.continue_session);
        assert!(short.session.is_none());
    }

    #[test]
    fn continue_flag_conflicts_with_session() {
        assert!(Cli::try_parse_from(["ocean", "--continue", "--session", "x"]).is_err());
        assert!(Cli::try_parse_from(["ocean", "-c", "--session", "x"]).is_err());
    }

    #[test]
    fn version_text_identifies_the_release_and_revision() {
        let release = match env!("OCEAN_RELEASE_VERSION") {
            "" => "dev",
            version => version,
        };
        let revision = env!("OCEAN_BUILD_REVISION");
        let short = revision.get(..revision.len().min(9)).unwrap_or(revision);
        assert_eq!(version_line(), format!("ocean {release} ({short})"));
        assert!(version_requested(
            [std::ffi::OsString::from("--version")].into_iter()
        ));
    }

    #[test]
    fn a_known_command_runs_instead_of_the_terminal() {
        let command = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
        assert!(command(&["ocean"]).is_none());
        assert!(command(&["ocean", "--project", "/work", "-c"]).is_none());
        for args in [
            &["ocean", "doctor", "--json"][..],
            &["ocean", "restore", "12", "--use"],
            &["ocean", "--url", "http://127.0.0.1:1", "health"],
            &["ocean", "prompt", "hello", "there"],
        ] {
            assert!(command(args).is_some(), "{args:?}");
        }
        assert!(command(&["ocean", "hooks", "add", "tell-me"]).is_some());
        assert!(command(&["ocean", "notify"]).is_some());
    }

    #[test]
    fn removed_legacy_and_mesh_surfaces_are_rejected() {
        assert!(Cli::try_parse_from(["ocean", "--legacy"]).is_err());
        assert!(Cli::try_parse_from(["ocean", "mesh"]).is_err());
    }
}
