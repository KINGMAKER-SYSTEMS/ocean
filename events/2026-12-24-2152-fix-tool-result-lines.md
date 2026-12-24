time:      [21:52] [12-24-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/handover-privacy
type:      [bug-report]
area:      [backend]

A tool server's result can have several texts: its own words, one line for each link, embedded text, structured data and the line that names a stored file. The requests for Chat Completions, Responses and Gemini put the texts of a result together with nothing between them, so a link ran into the word after it and the model read a wrong address. The agent loop now puts each text on a line of its own where a result enters the chat, which every result of every tool passes through: also the notes about stored files, about a picture that is too large and about a tool name that does not exist. The requests stay as they are, so no stored chat changes for a provider's cache, and what people see is the result as it came. A text that shows nothing is left out, because Anthropic refuses a request with one. Also from the readers of the last groups: `ocean doctor` no longer asks for a restart to correct a tool server, because the next turn reads that part of `ocean.toml`, and it says that the reason for a failed start can be in the log which the output names; three sentences in the documents are corrected.
_________________________________________________________________________________
