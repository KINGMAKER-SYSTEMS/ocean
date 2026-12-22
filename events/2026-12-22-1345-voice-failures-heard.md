# Say when hands-free voice fails, and reconnect a dropped voice chat once

- worktree: voice-failures-heard-1222
- date: 2026-12-22
- time: 13:45 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-surface-ui voice
- validation: `cargo test --locked -p ocean-surface-ui voice`; `cargo check --locked -p ocean-surface-ui --target wasm32-unknown-unknown`.

A hands-free utterance that gets no transcript now always puts the orb back to listening. The first failure in a row is also shown and said aloud in the device's own voice, never the cloud voice. A voice chat whose connection drops, including one lost to the network, reconnects once by itself; after that it says "Voice chat disconnected" and the menu offers a retry.
