time:      [11:18] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [feature-request]
area:      [backend]

The login hub looks the provider and the model of a request up in its own table, and it alone decides the address, the protocol and the login. It uses all its logins for a provider, so a spent one hands over to the next, and tells the other machine why a request was refused and when the limit ends. `ocean hub key new <name>` makes a key that opens the hub's one route and nothing else; `list` and `remove` go with it. The operator key counts there only for a request made on the hub itself, and a machine without a hub key is told how to get one. `OCEAN_BIND` takes several addresses, so a supervised daemon can keep its loopback address and be a hub; one that is not there yet, as of a VPN that is still off, is served when it comes up. Clients of model providers follow no redirects. Validation is in the pull request.
_________________________________________________________________________________
