# Let local models see pictures

- worktree: local-models-see-images-1222
- date: 2026-12-22
- time: 14:30 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-protocol, ocean-providers, ocean-agent, ocean-runtime, ocean-daemon, Surface model picker
- validation: `cargo test --locked -p ocean-protocol -p ocean-providers -p ocean-agent -p ocean-runtime -p ocean-daemon`, `cargo test --locked -p ocean-surface-ui model`

A local model now gets the actual screenshot or picture when its server says it can see. Before, every local model got a note saying the picture was left out. Ocean learns this from answers it already asks for, for Ollama, llama.cpp and models on a peer machine. `OCEAN_LOCAL_VISION` turns it on or off by hand for one exact model. The model list shows "vision" beside a local model that can see. A picture sent to such a model now counts as about 1,500 tokens when Ocean works out what fits. Turning thinking off now also reaches Ollama models, which think by default; without that choice nothing changes.

A picture now also counts at about what it costs the model (1,500 to 4,096 tokens by file size) in the history trim, so one screenshot no longer pushes the rest of a turn out of a small window. The note left in place of a dropped screenshot tells the model not to take another one and to use a text tool. Both were first built in ocean#2577.
