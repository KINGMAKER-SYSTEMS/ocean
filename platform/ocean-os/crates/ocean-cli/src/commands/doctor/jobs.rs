//! The launchd or systemd jobs of Ocean. Only names, states and the paths of
//! programs are read: the other settings of a job can be keys.

use std::path::Path;
use std::process::Command;

use super::{fail, ok, warn, Finding};

const CHECK: &str = "jobs";

/// One finding for each job with a problem, or one for all of them.
pub(super) fn check() -> Vec<Finding> {
    let (number, problems) = problems();
    if problems.is_empty() {
        return vec![ok(CHECK, format!("{number} of Ocean, none of them fails"))];
    }
    problems
}

/// What a program prints, or nothing when it fails.
fn output(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output();
    let output = output.ok().filter(|output| output.status.success());
    let output = output.map(|output| output.stdout).unwrap_or_default();
    String::from_utf8_lossy(&output).into_owned()
}

fn gone(job: &str, program: &str) -> Finding {
    fail(
        CHECK,
        format!("{job} starts {program}, which is gone"),
        "install it again, or remove the job",
    )
}

#[cfg(target_os = "macos")]
fn problems() -> (usize, Vec<Finding>) {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let folder = Path::new(&home).join("Library/LaunchAgents");
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut jobs: Vec<String> = files
        .filter_map(|file| file.path().to_str().map(str::to_owned))
        .filter(|path| path.ends_with(".plist") && label(path).contains("ocean"))
        .collect();
    jobs.sort();

    let list = output("launchctl", &["list"]);
    let mut problems = Vec::new();
    for path in &jobs {
        let label = label(path);
        // The second is a script when the first is a shell or an interpreter.
        let started = ["Program", "ProgramArguments.0", "ProgramArguments.1"]
            .map(|key| output("plutil", &["-extract", key, "raw", "-o", "-", path]));
        let missing = started
            .iter()
            .map(|program| program.trim_end())
            .find(|program| program.starts_with('/') && !Path::new(program).exists());
        if let Some(program) = missing {
            problems.push(gone(label, program));
        } else if let Some(code) = failed(&list, label) {
            problems.push(warn(
                CHECK,
                format!("{label} does not run, and ended with {code}"),
                format!("see `launchctl print gui/$(id -u)/{label}` and its log"),
            ));
        }
    }
    (jobs.len(), problems)
}

/// The file of a job has its name.
#[cfg(target_os = "macos")]
fn label(path: &str) -> &str {
    let name = Path::new(path).file_stem().unwrap_or_default();
    name.to_str().unwrap_or_default()
}

/// The last exit code of a job that does not run and did not end well. `launchctl
/// list` has a line `<process or -> <code> <label>` for each. 0 is a success, and
/// -15 is a job that was told to stop.
#[cfg(any(target_os = "macos", test))]
fn failed<'a>(list: &'a str, label: &str) -> Option<&'a str> {
    list.lines().find_map(|line| {
        let mut fields = line.split('\t');
        let (process, code, name) = (fields.next()?, fields.next()?, fields.next()?);
        (name == label && process == "-" && !matches!(code, "0" | "-15")).then_some(code)
    })
}

#[cfg(target_os = "linux")]
fn problems() -> (usize, Vec<Finding>) {
    let properties = "--property=Id,ActiveState,SubState,ExecStart";
    let show = ["--user", "show", properties, "ocean*.service"];
    units(&output("systemctl", &show))
}

/// Reads `systemctl show`: lines of `<property>=<value>`, and an empty line between
/// two units.
#[cfg(any(target_os = "linux", test))]
fn units(list: &str) -> (usize, Vec<Finding>) {
    let units: Vec<&str> = list.split("\n\n").filter(|unit| !unit.is_empty()).collect();
    let mut problems = Vec::new();
    for unit in &units {
        let value = |property: &str| {
            let mut lines = unit.lines();
            lines.find_map(|line| line.strip_prefix(property)?.strip_prefix('='))
        };
        let name = value("Id").unwrap_or("a unit");
        // `{ path=/usr/bin/x ; argv[]=/usr/bin/x --flag ; ...`
        let program = value("ExecStart")
            .and_then(|start| start.split_once("path="))
            .and_then(|(_, start)| start.split(" ;").next());
        let failed = value("ActiveState") == Some("failed");
        let starts_again = value("SubState") == Some("auto-restart");
        if let Some(program) = program.filter(|program| !Path::new(program).exists()) {
            problems.push(gone(name, program));
        } else if failed || starts_again {
            problems.push(warn(
                CHECK,
                format!("{name} fails"),
                format!("see `journalctl --user -u {name}`"),
            ));
        }
    }
    (units.len(), problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_names_the_job_that_keeps_failing() {
        let list = "PID\tStatus\tLabel\n812\t1\tocean-a\n-\t0\tocean-b\n-\t78\tocean-c\n\
                    -\t-15\tocean-d\n-\t-9\tocean-e\n";
        assert_eq!(failed(list, "ocean-a"), None, "it runs again");
        assert_eq!(failed(list, "ocean-b"), None);
        assert_eq!(failed(list, "ocean-c"), Some("78"));
        assert_eq!(failed(list, "ocean-d"), None, "it was told to stop");
        assert_eq!(failed(list, "ocean-e"), Some("-9"));
        assert_eq!(failed(list, "ocean"), None, "it is not loaded");
    }

    #[test]
    fn systemd_units_that_fail_or_have_no_program_are_named() {
        let list = "Id=ocean-a.service\nActiveState=active\nSubState=running\n\
                    ExecStart={ path=/ ; argv[]=/ --flag ; }\n\n\
                    Id=ocean-b.service\nActiveState=failed\nSubState=failed\n\
                    ExecStart={ path=/ ; argv[]=/ ; }\n\n\
                    Id=ocean-c.service\nActiveState=activating\nSubState=auto-restart\n\
                    ExecStart={ path=/not/there ; argv[]=/not/there --flag ; }\n";
        let (number, problems) = units(list);
        assert_eq!(number, 3);
        let messages: Vec<_> = problems
            .iter()
            .map(|problem| &problem.message[..])
            .collect();
        let expected = [
            "ocean-b.service fails",
            "ocean-c.service starts /not/there, which is gone",
        ];
        assert_eq!(messages, expected);
        assert_eq!(units("").0, 0);
    }
}
