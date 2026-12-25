time:      [23:45] [12-24-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-2
type:      [bug-report]
area:      [backend]

Small corrections that came out of reading merged changes again. A room with a `service` member did not open in the web client, because its list of member kinds had no such kind; the kind has a name and an icon there now. The limit of eight services for one owner in a room counted the owner's agents too, so somebody with eight agents could add no service; it counts services only. In the shared browser, `browser_downloads` listed what the person had downloaded themselves without asking; it asks there now, as the network capture does. A captured request that was answered but not read to its end by the page said `try again` for ever; it now says that the text may never come, and the document names this case and the scripts of workers. The VS Code extension set `OCEAN_ACP_CLIENT_TYPE`, which nothing reads, and its guide said that this names the client; both are gone. Documents: what goes on after a forced end of the daemon, that downloads of a private browser lie in the state folder and what follows from that, what a restore does to turns that programs sent with an id, the new place of `ocean prompt`, what a turn leaves going in the browser when its device is removed, that "always allow" for a page tool covers every tab, and the ruling that connected devices may always allow.
_________________________________________________________________________________
