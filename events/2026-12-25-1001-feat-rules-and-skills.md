time:      [10:01] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/rules-and-skills
type:      [bug-report]
area:      [backend]

Corrected what two readers found in the projects without registration and in the hints of skills. A registered folder keeps the chats of the repositories below it, as it does for memories; the list had given them to a second, implicit project. A folder that holds a bare repository owns that repository's worktrees again, wherever they are, so their chats keep their memories and their extensions. The id of an unregistered repository changes with its origin and ends when somebody registers it, while a client still sends the old one: such an id no longer refuses a message or a new chat that names its folder, and the scope comes from the folder alone. If a prompt names more than three skills, the fourth comes with the next message instead of never. The text of a skill gives an address only to a file that an address can name and says where the others are. Comments that still described the older order of a prompt are corrected.
_________________________________________________________________________________
