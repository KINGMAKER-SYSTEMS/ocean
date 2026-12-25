//! The page asks `GET /v1/agent/events` for one session, never for the
//! operator's firehose (`?all=1`): every session of the daemon would reach it.

use std::path::Path;

/// The lines of code under `folder` that name the route, without comments and
/// without the unit tests at the bottom of a file.
fn requests(folder: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            requests(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            let code = source.split("\n#[cfg(test)]").next().unwrap();
            let named = code
                .lines()
                .map(str::trim)
                .filter(|line| !line.starts_with("//") && line.contains("/v1/agent/events"));
            found.extend(named.map(|line| format!("{}: {line}", path.display())));
        }
    }
}

#[test]
fn the_page_reads_the_events_of_one_session() {
    let mut found = Vec::new();
    requests(
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")),
        &mut found,
    );
    assert!(!found.is_empty());
    for request in found {
        assert!(
            request.contains("/v1/agent/events?session_id="),
            "{request}"
        );
        assert!(!request.contains("all="), "{request}");
    }
}
