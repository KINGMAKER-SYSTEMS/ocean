//! Ocean OS dev-task runner — the cargo-xtask pattern.
//!
//! A plain workspace binary (no third-party deps) invoked as `cargo xtask <cmd>`
//! via the alias in `/.cargo/config.toml`, or directly with
//! `cargo run -p xtask -- <cmd>`.
//!
//! Commands:
//!   docs-check [--main COMMIT]       Validate active docs, the workspace index and file sizes.
//!   ci [LANE] [--dry-run]            Run a repository/compatibility/MSRV gate.
//!   check-webrtc-cache [--fix]       Detect a poisoned/partial libwebrtc cache.
//!   clear-webrtc-cache [--rebuild]   Remove poisoned libwebrtc build artifacts.
//!   unused [--timings FILE]          Name code that no program reaches.
//!   help                             Print usage.

use std::process::ExitCode;

mod check_webrtc_cache;
mod ci;
mod docs_check;
mod file_sizes;
mod ignored_tests;
mod paths;
mod unused;
mod webrtc_cache;

fn main() -> ExitCode {
    // args[0] is the binary path; the first real arg is the subcommand.
    let mut args = std::env::args().skip(1);
    let cmd = args.next();
    let rest: Vec<String> = args.collect();

    match cmd.as_deref() {
        Some("docs-check") => docs_check::run(&rest),
        Some("ci") => ci::run(&rest),
        Some("check-webrtc-cache") => check_webrtc_cache::run(&rest),
        Some("clear-webrtc-cache") => webrtc_cache::run(&rest),
        Some("unused") => unused::run(&rest),
        Some("help") | Some("--help") | Some("-h") | None => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("xtask: unknown command `{other}`\n");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "\
Ocean OS xtask — repo dev-task runner

USAGE:
    cargo xtask <COMMAND> [ARGS]
    cargo run -p xtask -- <COMMAND> [ARGS]

COMMANDS:
    docs-check [--main COMMIT]
        Validate active repository-local Markdown file targets (inline and
        reference-style; not heading fragments), prohibit active links into
        the opt-in docs archive, compare the canonical crates/AGENTS.md
        package index with Cargo.toml, require rationale for non-default
        workspace members, and compare docs/ignored-tests.txt with the tests
        that carry an ignore attribute. Fails when a file of
        docs/file-size-limits.txt has more lines than its number there, or
        when a number is higher than on the main branch.

        Flags:
            --main COMMIT   What to take for the main branch, and fail
                            without it. Default: origin/main, if it is here.

    ci [--compatibility | --msrv] [--dry-run]
        Run one dependency-free Rust quality-gate manifest. With no lane flag,
        run docs-check, build, test, Clippy, format, and cargo-deny. Fails fast.

        Lane flags:
            --compatibility  Check supported daemon features and release all-targets.
            --msrv           Under Rust 1.88.x, check default and supported features.

        Other flags:
            --dry-run    Print the selected manifest without running it.

    check-webrtc-cache [--fix]
        Detect a poisoned/partial libwebrtc download-cache *before* the build
        fails with the cryptic \"could not find native static library `webrtc`\".
        Validates that the cached `libwebrtc.a` actually exists and is non-
        trivially sized; a cache dir that exists but lacks a usable lib is the
        existing-but-incomplete state webrtc-sys-build's early-return can't see.

        Exits non-zero (with a clear, actionable message) when a poisoned cache
        is found, so CI / a build preflight can fail loudly instead of cryptically.

        Flags:
            --fix   Self-heal: clear the poisoned cache (and the matching
                    webrtc-sys-* build + fingerprint dirs) so the next build
                    re-downloads libwebrtc cleanly.

    clear-webrtc-cache [--rebuild]
        Remove the poisoned libwebrtc download-cache + webrtc-sys build
        artifacts (across debug and release) so the next build re-fetches
        libwebrtc cleanly. Fixes:
            \"could not find native static library `webrtc`\"
        which recurs when an interrupted download leaves webrtc-sys-build's
        scratch dir existing-but-incomplete and the build script early-returns
        a false \"success\".

        Flags:
            --rebuild   After clearing, run `cargo build -p ocean-call
                        --features livekit-tap` to re-fetch + rebuild.
            --release   With --rebuild, build the release profile too.

    unused [--timings FILE]
        Print, in Markdown, which programs each package is part of, its lines
        and last change, and the public functions that likely only tests name.
        Deletes nothing.

        Flags:
            --timings   Add the seconds each package took to build, from the
                        report that `cargo build --timings` wrote
                        (target/cargo-timings/cargo-timing.html).

    help
        Print this message.
"
    );
}
