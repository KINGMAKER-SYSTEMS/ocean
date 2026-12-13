# Project command catalog completeness review

- worktree: `factory/747-refuse-project-command-invocatio-e8a437` (`3bd050d8`)
- date: 2026-12-12
- time: 23:55
- agent: ocean-luna
- type: fix
- area: ocean-agent project command catalog and daemon admission
- validation: pending targeted project-command and daemon admission tests

Limit optional-directory `NotFound` handling to the initial absence check; later enumeration failures fail closed. Check stale workspace identity before catalog diagnostics, exercise unchanged session state on overflow and read-failure admission refusal, and restore the distinct `run_prompt` model-identity contract.
