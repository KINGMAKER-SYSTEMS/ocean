time:      [16:38] [12-25-26]
agent:     [glm-rt] [claude sonnet]
worktree:  factory/2746-fix-red-checks-on-main-build-bui-a5e8f2
type:      [fix]
area:      [backend]

What turned the checks on main red. The test that hears how three waited chats ended fires all three TurnEnd hooks at once, and each hook used to append its record in two writes — `cat`, then `echo` — so one hook's record could land between another's `cat` and its `echo`. The file then held two JSON objects on one line, and the test's reader gave up on the whole line (`Error "trailing characters"`, `queue.rs:912`). Each hook now writes its whole record in one append, `printf "%s\n" "$(cat)"`, and a line that does not parse yet is left for the next poll instead of failing the test. The append was measured under fire: five rounds of forty concurrent appends of the new kind left exactly forty whole lines every time, where the old pair joined eleven lines in one round. The `on purpose` panics from `watchdog.rs` in the same log are expected test noise and were not touched. Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon the_hooks_hear_once_how_a_chat_ended_that_waited` passes; `cargo fmt -p ocean-daemon -- --check` is clean.
_________________________________________________________________________________
