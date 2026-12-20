time:      [02:08] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [review]
area:      [backend]

Fourth independent review of the desktop-control pilot's risk gate, and the fixes for all seven of its findings. The check for a web address nobody asked for could be passed by any subdomain that used a household name or a word printed on the page; it now compares only the site's own name (the label before the domain suffix, with hosting domains such as github.io handled) against the person's own words and a list of whole household domains, and a bare front page is left unrated because nothing can ride out in it. Five false pauses are gone: one-word Sell, Pay or Checkout links on a web page are a short notice instead of a blocking card and no longer turn Return in a form into a purchase, headlines that merely contain a rated word are content, and a shop's search box named "What are you looking for?" is a search field. Paste is now rated high in a terminal, the select-all memory is cleared when the person uses the mouse or keyboard and when a task starts, and a one-command request that the person interrupts ends instead of being retried by the planner. Checked with the pilot suite (164 tests), the plugin, bench and replay suites, the helper's 223-case self-test, 443 ordinary steps that raise no card, and every earlier review proof run against the previous commit and this one, where only the intended lines changed. Nothing here has run on a real screen.
_________________________________________________________________________________
