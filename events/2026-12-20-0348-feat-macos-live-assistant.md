time:      [03:48] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [backend]

A live batch of seven easy real-app tasks scored 0 of 7 and most of that was the benchmark, not the assistant: the first task ended on an unanswered question, the pilot took each following instruction as that task's answer, and the adapter counted the replaced task's end as the new task's. `say {fresh: true}` now ends an open task, the adapter counts only its own task and cancels one left open. The one clean signal, the planner writing `key cmd+click 30` and losing the whole line, led to held-key clicks, keys by name, part-valid lines keeping their good start, and a `menu "File > Compress"` command: the helper lists and presses closed menu items (`menus`, `menu_press` with `exact`), the pilot resolves the name to the real title, the gate rates that title, and the helper presses exactly it. Pressed live once (File > New in TextEdit). The seven tasks have not been re-run yet.
_________________________________________________________________________________
