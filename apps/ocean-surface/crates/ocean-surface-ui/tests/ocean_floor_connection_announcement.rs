//! Contract §9.2 header wiring: the polite region hears only `connection`.
//! The crate is a binary with no DOM test runner, so pin the view wiring.
const FLOOR: &str = include_str!("../src/observatory/mod.rs");
const REGION: &str = include_str!("../src/observatory/connection_announcement.rs");

#[test]
fn telemetry_is_not_live_and_the_region_is_a_separate_component() {
    let telemetry = FLOOR
        .split("<div class=\"ocean-floor__telemetry\"")
        .nth(1)
        .unwrap()
        .split("<div class=\"ocean-floor__header-actions\"")
        .next()
        .unwrap();
    assert!(
        telemetry.starts_with(">"),
        "telemetry must carry no aria-live"
    );
    assert!(telemetry.contains("<ConnectionAnnouncement connection=client.connection />"));
    assert_eq!(FLOOR.matches("aria-live").count(), 0);
}

#[test]
fn the_region_reads_only_the_connection_signal() {
    let code = REGION.split("\n#[cfg(test)]").next().unwrap();
    assert!(code.contains("aria-live=\"polite\""));
    assert!(code.contains("connection.get()"));
    assert!(!code.contains("ObservatoryState") && !code.contains("client.state"));
    assert!(code.contains("on_cleanup"));
}
