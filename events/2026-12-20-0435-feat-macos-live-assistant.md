time:      [04:35] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [backend]

Added a select-by-text move to the desktop pilot after a live task failed on a planner trying to triple-click a title: the planner writes select "Launch notes", the helper finds that text over the field's whole value and selects it, or selects nothing when it is absent or there more than once. Checked live on a scratch note in TextEdit (17 ms). A reply that cannot run and is sent again word for word now gets a differently worded note and a reasoning call, since at temperature 0 the same prompt gives the same bad reply.
_________________________________________________________________________________
