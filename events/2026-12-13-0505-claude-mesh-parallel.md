# A batching mesh peer can take several requests per model

- date: 2026-12-13
- time: 05:05 UTC
- worktree: claude/project-thread-26by9q
- agent: Claude (claude-opus-5-5)
- type: feature
- area: platform/ocean-os (ocean-protocol openai provider, mesh gate)

The mesh gate admitted one request per model per peer. The Studio's fast engine
(oMLX) runs eight at once, but on the mini a console chat to
`mesh/qwen4-uncensored:35b-a3b-q4km@studio-fast` waited 155 s on the daemon
behind two factory agent turns, then answered in 8 s once it reached the Studio.
`OCEAN_MESH_PARALLEL` (`peer=n`, by peer name, base URL or `*`) sets the gate's
size per peer. Unset keeps one at a time, so Ollama peers are unchanged.
