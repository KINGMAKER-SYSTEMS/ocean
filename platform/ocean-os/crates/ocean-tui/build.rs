//! Embed build provenance without requiring network access.

use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=OCEAN_BUILD_REVISION");
    println!("cargo::rerun-if-env-changed=OCEAN_RELEASE_VERSION");
    println!("cargo::rerun-if-env-changed=GITHUB_REF_TYPE");
    println!("cargo::rerun-if-env-changed=GITHUB_REF_NAME");
    for path in git_rerun_paths() {
        println!("cargo::rerun-if-changed={path}");
    }
    println!("cargo::rustc-env=OCEAN_BUILD_REVISION={}", build_revision());
    println!(
        "cargo::rustc-env=OCEAN_RELEASE_VERSION={}",
        std::env::var("OCEAN_RELEASE_VERSION")
            .ok()
            .or_else(tagged_release)
            .unwrap_or_default()
    );
}

// The npm release job builds before staging the tagged package version.
fn tagged_release() -> Option<String> {
    if std::env::var("GITHUB_REF_TYPE").ok()?.as_str() != "tag" {
        return None;
    }
    Some(
        std::env::var("GITHUB_REF_NAME")
            .ok()?
            .strip_prefix('v')?
            .to_owned(),
    )
}

fn build_revision() -> String {
    std::env::var("OCEAN_BUILD_REVISION")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git_stdout(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn git_rerun_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(path) = git_path("HEAD") {
        paths.push(path);
    }
    if let Some(reference) = git_stdout(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(path) = git_path(&reference) {
            paths.push(path);
        }
    }
    if let Some(path) = git_path("packed-refs") {
        paths.push(path);
    }
    paths.sort();
    paths.dedup();
    paths
}

fn git_path(logical: &str) -> Option<String> {
    git_stdout(&["rev-parse", "--path-format=absolute", "--git-path", logical])
        .or_else(|| git_stdout(&["rev-parse", "--git-path", logical]))
}

fn git_stdout(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!value.is_empty()).then_some(value)
}
