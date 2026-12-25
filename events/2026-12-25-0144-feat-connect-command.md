time:      [01:44] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/connect-command
type:      [feature-request]
area:      [infra]

Ocean had a door for connected devices that serves the web app, but nobody who installs Ocean had the app's files. They are inside the program ocean-daemon now, so app and daemon always have the same version and one rollback brings both back. The daemon's build takes them from the folder OCEAN_WEB_BUNDLE and refuses a folder with anything wrong in it; packaging/build-web-bundle.sh makes that folder with Trunk, and takes the folders of the building computer out of the result. Both source installers try this first. Whatever is wrong with the app, they build the daemon without it, log one line and record web_app in the updater's status; /health says it for the running daemon. An updater no longer builds a version a second time when the first build waited too long, because the second could differ and would never have been installed. The release builds both packages with the app inside, fails without it, and lists the licenses of the app too. Checked with the tests of ocean-daemon and every script test, and with a real app built on Linux and macOS.
_________________________________________________________________________________
