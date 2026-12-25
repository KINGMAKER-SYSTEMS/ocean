time:      [13:45] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [review]
area:      [backend]

A chat that has waited no longer fails because its route is not ready at that very moment. When the login hub does not answer, or when the login ended during the wait and its issuer cannot be reached, no request is sent and the chat waits again, for a minute at first and longer each time, as it already did for an outage that a request met. It keeps its place: the next turn asks the unanswered round and adds no message. A login that is missing or that its issuer refused still ends the chat with that reason. Three things around it: a login that ends while its limit still holds no longer cuts the wait short, a chat whose own model is only out of reach does not wait hours for the limit of a stand-in, and it also waits when a stand-in took over and failed. Validation is in the pull request.
_________________________________________________________________________________
