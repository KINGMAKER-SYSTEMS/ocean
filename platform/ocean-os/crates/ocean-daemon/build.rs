//! Embed build provenance without requiring network access, and the web app.

use std::{env, fs, path::Path, process::Command};

#[path = "src/devices/web/bundle.rs"]
mod bundle;

fn main() {
    embed_web_app();
    println!("cargo::rerun-if-env-changed=OCEAN_BUILD_REVISION");
    println!("cargo::rerun-if-env-changed=OCEAN_RELEASE_VERSION");
    for path in git_rerun_paths() {
        println!("cargo::rerun-if-changed={path}");
    }
    println!("cargo::rustc-env=OCEAN_BUILD_REVISION={}", build_revision());
    println!(
        "cargo::rustc-env=OCEAN_RELEASE_VERSION={}",
        env::var("OCEAN_RELEASE_VERSION").unwrap_or_default()
    );
}

/// Write `web_app.rs`, the list that `devices/web.rs` includes: the files of the
/// app in the folder `OCEAN_WEB_BUNDLE`, or none without it.
fn embed_web_app() {
    println!("cargo::rerun-if-env-changed=OCEAN_WEB_BUNDLE");
    let folder = env::var_os("OCEAN_WEB_BUNDLE").filter(|folder| !folder.is_empty());
    let files = folder.map_or_else(Vec::new, |folder| {
        let folder = Path::new(&folder);
        // Cargo looks at every file in it.
        println!("cargo::rerun-if-changed={}", folder.display());
        bundle::pack(folder).unwrap_or_else(|error| {
            panic!(
                "no web app in OCEAN_WEB_BUNDLE={}: {error}",
                folder.display()
            )
        })
    });
    let out = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    let mut list = String::from("&[\n");
    for (number, (path, gzip)) in files.iter().enumerate() {
        let name = format!("web-app-{number}.gz");
        fs::write(Path::new(&out).join(&name), gzip).expect("OUT_DIR can be written");
        list += &format!("({path:?}, include_bytes!({name:?})),\n");
    }
    list += "]";
    fs::write(Path::new(&out).join("web_app.rs"), list).expect("OUT_DIR can be written");
}

fn build_revision() -> String {
    env::var("OCEAN_BUILD_REVISION")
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
