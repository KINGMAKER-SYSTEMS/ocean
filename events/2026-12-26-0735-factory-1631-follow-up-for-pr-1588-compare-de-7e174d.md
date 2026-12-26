time:      [07:35] [12-26-26]
agent:     [claude] [haiku 5.5]
worktree:  factory/1631-follow-up-for-pr-1588-compare-de-7e174d
type:      [bug-report]
area:      [backend]

The depth-first order of collected walk entries was not a total order. Whole-string comparison put `/` after `-` and `.`, so `a/x`, `a`, `a-b` made a cycle and the sorted order of siblings like `a-b` and `a.b` depended on the input order. The comparison now goes segment by segment: the first differing segment decides, and a path that runs out of segments first is the ancestor and sorts after its descendants. Existing order is kept for every case the old comparison got right.
_________________________________________________________________________________
