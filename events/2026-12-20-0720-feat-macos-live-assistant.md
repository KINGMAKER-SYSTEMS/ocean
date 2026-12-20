time:      [07:20] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [testing]

Third live batch of the hard tier for the desktop assistant plugin (memos and downloads, 06:50) scored 0 of 2 and did harm outside the scratch folder: the planner selected everything and double-clicked one selected row, so Finder opened every test file in its default app, which attached a fake disk image, left alerts and windows open, and put a 2 KB test mp3 into the person's Music library. Cleaned by hand except the library copy, which is the owner's to remove. Fixed in general: a double click on one of several selected rows now opens only that row; the planner's own risk mark no longer raises cards on steps that change nothing; select can name the second place a phrase is; a risky step held back mid-reply reaches its card when sent again; drag and drop holds and dwells and the next look says whether the rows moved. The bench cleanup (written by an Opus worker, reviewed here) now closes scratch documents in every app, closes new Finder windows before the folder goes, quits and force-quits only what the task opened and only when nobody touched the Mac, detaches scratch disk images, records anything created outside the scratch folder, and ends a run when a question goes unanswered. Unit tests only; not yet re-run on the real apps.
_________________________________________________________________________________
