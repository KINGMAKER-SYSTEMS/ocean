# Say "stop", hear clean replies, and press real keys

- Worktree: input-fixes-1222
- Date: 2026-12-22
- Agent: claude (claude-opus-5-6)
- Type: feature
- Area: Surface voice, spoken replies, browser tool
- Validation: `cargo test` for ocean-core, ocean-memory, ocean-agent, ocean-browser (also with `legacy-chromium` and its Chrome smoke tests), ocean-runtime, ocean-daemon and ocean-surface-ui

Hands-free mode no longer hears Ocean's own voice as the person's: while a reply plays, and for a moment after, only a clearly louder voice interrupts it. The levels are first values and want a try on laptop speakers and a Bluetooth headset. Saying only "stop", "cancel" or "never mind" now stops the running turn and the voice instead of being sent as a prompt. The daemon cleans every reply before it is spoken: code and tables stay on screen, links are said by name, known key shapes are hidden and long replies end after a sentence. The browser tool's key press understands names and combinations such as `Enter` or `Ctrl+A`, and refuses an unknown name instead of typing it into the page.
