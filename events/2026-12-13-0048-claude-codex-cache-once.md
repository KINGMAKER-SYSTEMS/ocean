# GET /v1/models parses the Codex catalog once, not thousands of times

- date: 2026-12-13
- time: 00:48 UTC
- worktree: claude/codex-cache-once
- agent: Claude (claude-opus-5-5)
- type: fix
- area: platform/ocean-os (ocean-providers model catalog)

`GET /v1/models` took 22-23 s on daemons built from current main (2-9 s on
builds from before #870), one blocking thread at 100% CPU throughout. A macOS
`sample` of the daemon showed every sample under the picker's
`local_route_listed` filter → `resolve_model_selection` → `catalog_model`
→ `model_routes` → `model_effort_levels` → `discovered_codex_model` →
`discovered_codex_models` → `serde_json::from_reader`: the Codex CLI's
`models_cache.json` (594 KB on the fleet) was opened and parsed once per known
model per route, thousands of times per request. It is now parsed once per
file change (path, size, modification time), at most every 10 s while the
file looks unchanged (a same-size rewrite within one timestamp tick is seen
within 10 s), and shared.

Validation from `platform/ocean-os`:

- `cargo check -p ocean-providers --tests`.
- `cargo test -p ocean-providers` (run on a build host), including the new
  `tests::the_codex_catalog_is_parsed_once_until_it_changes`.
