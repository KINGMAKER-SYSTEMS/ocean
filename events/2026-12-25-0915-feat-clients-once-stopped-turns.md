# Say truthfully whether a turn was stopped, and keep its mesh seat

- worktree: feat/clients-once
- date: 2026-12-25
- time: 09:15 UTC
- agent: Claude Opus 5.6
- type: review
- area: tools/oceanmesh; courier hub; test fixtures of ocean-daemon
- validation: the Python tests of `oceanmesh` and the courier hub; on Linux Clippy and `cargo test --locked` for ocean-daemon. The new cases were seen to fail without their corrections.

When the time was up, the courier hub and the mesh agent sent one cancel, did not look at its answer and always said that the turn was stopped. A daemon that was away then resumed the turn later. Both now send the cancel again after the usual pauses. If the daemon still does not answer, the hub says that the turn may still run and names its session. The mesh agent leaves the claim as it is and takes the turn up again once the seat answers, so its answer still arrives.

An unfinished turn on the mesh did not keep its seat while the seat was down. The agent could claim the next message for it, and both prompts then ran side by side. Now the seat stays occupied, and the next message waits in the inbox.

A test of the debug routes failed once on macOS because the fake runtime found no model. It reads the model from the environment, where a test on another thread can remove it. The fixtures now write it into the config folder of the runtime as well, where the runtime looks next.
