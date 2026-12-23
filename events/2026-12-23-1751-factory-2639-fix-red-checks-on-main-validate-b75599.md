# Release license policy accepts the jpeg-encoder exception

- Date/time: 2026-12-23 17:51 EST
- Agent: claude (claude-haiku-5-5)
- Branch/ref (worktree): factory/2639-fix-red-checks-on-main-validate-b75599
- Type: fix
- Area: platform/ocean-os packaging (release license inventory)
- Commit e0e1c7d8 added `jpeg-encoder` to ocean-runtime with an IJG exception in `deny.toml`, but `packaging/about.toml` (the cargo-about policy that `--fail`s the release inventory) did not accept IJG. The `validate package` legs then fail closed. Added `IJG` to the accepted list and a test that every license `deny.toml` allows is also accepted by `about.toml`.
- Validation: `python3 -I platform/ocean-os/packaging/test_license_inventory.py -v` (5 tests, OK). The cargo-about run itself was not reproduced here: no cargo or cargo-about on this host.
