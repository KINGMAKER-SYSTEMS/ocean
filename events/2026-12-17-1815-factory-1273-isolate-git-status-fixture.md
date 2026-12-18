# Isolate the non-repo git-status fixture from its enclosing worktree (#1273)

- worktree: factory/1273-follow-up-for-pr-1266-isolate-th-3d204c
- date: 2026-12-17
- time: 18:15 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent
- validation: `cargo test -p ocean-agent --lib system_prompt::tests::environment_block`
  (4 passed, including `environment_block_omits_git_lines_outside_repo`, which
  failed before the change when TMPDIR sat inside the checkout); `rustfmt
  --edition 2021 --check` clean on system_prompt.rs.

`environment_block_omits_git_lines_outside_repo` now sets
`GIT_CEILING_DIRECTORIES` to the fixture's parent while building the prompt, so
git cannot discover the enclosing worktree when TMPDIR points inside a checkout.
The previous value is restored afterwards. No production lines changed.
