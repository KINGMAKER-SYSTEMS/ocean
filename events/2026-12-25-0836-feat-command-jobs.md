time:      [08:36] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/command-jobs
type:      [review]
area:      [backend]

Corrected the exit code of a command that runs as a job on macOS. The runner asks the system how the shell ended without reaping it, and macOS answers with the whole number that a program gave, while every shell keeps only its low 8 bits. So a program that ended with -1 was shown as exit 16777215 instead of 255, and one that ended with 256 as failed instead of 0. The code is now cut to 8 bits where it is read, and the test that compares a command with and without a job has a program that ends with -1. It failed on macOS before the correction; Linux always gave 255.
_________________________________________________________________________________
