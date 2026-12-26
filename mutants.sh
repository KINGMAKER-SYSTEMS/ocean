# Takes back one repair after the other and says which tests notice.
(sudo apt-get update -q; sudo apt-get install -y -q bindfs) >/dev/null 2>&1
try() {
  name=$1 file=crates/$2 change=$3; shift 3
  perl -0pi -e "$change" "$file"
  if git diff --quiet -- "$file"; then echo "MUTANT $name: NOT CHANGED"; return; fi
  "$@" > out.txt 2>&1; code=$?
  echo "MUTANT $name: exit $code"
  grep -E '^error|FAILED|panicked at|NOT TESTED' out.txt | sort | uniq | head -8
  git checkout -q -- "$file"
}
agent() { cargo test --locked -p ocean-agent --lib -- "$@"; }
daemon() { cargo test --locked -p ocean-daemon --bin ocean-daemon -- "$@"; }
dead() { cargo test --locked -p ocean-daemon --test dead_disk; }
try reading ocean-spawn/src/folder.rs 's/\(!hangs\)\.then/true.then/' cargo test --locked -p ocean-spawn folder
try rules ocean-agent/src/folder_rules.rs 's/        seen\.forget_silent_disks\(&self\.cwd\)\.await;\n//' agent folder_rules
try lock ocean-agent/src/turn_hooks.rs 's/(        let now = Settings::load_and_keep[^\n]*\n)(        let mut in_effect = lock\(&self\.in_effect\);\n)/$2$1/' agent nobody_waits_behind
try parent ocean-runtime/src/agent_loop.rs 's/reach\(&place\)/reach(place.parent().unwrap())/' cargo test --locked -p ocean-runtime --lib a_call_does_not_begin
try patience ocean-spawn/src/folder.rs 's/PATIENCE: Duration = Duration::from_secs\(10\)/PATIENCE: Duration = Duration::from_secs(3)/' daemon a_disk_that_wakes_up a_helper_gets_a_folder
try scope ocean-daemon/src/main.rs 's/    let _ = look_in_time\(std::path::Path::new\(&cwd\)\)\.await;\n//g' daemon a_disk_that_wakes_up
try mention ocean-daemon/src/persistent_rooms.rs 's/tokio::spawn\(fired\)\.await\.unwrap_or_default\(\)/fired.await/' daemon a_mention_wakes_its_agent
try rules-real ocean-agent/src/folder_rules.rs 's/        seen\.forget_silent_disks\(&self\.cwd\)\.await;\n//' dead
try parent-real ocean-runtime/src/agent_loop.rs 's/reach\(&place\)/reach(place.parent().unwrap())/' dead
try glob-real ocean-runtime/src/tools/glob_tool.rs 's/places\(self\.cwd\.as_deref\(\), prefix\)/places(self.cwd.as_deref(), prefix.filter(|_| false))/' dead
try detect-real ocean-lsp/src/tool.rs 's/ask_one\(&self\.cwd, move \|cwd\| servers\.detect\(cwd\)\)\.unwrap_or_default\(\)/servers.detect(&self.cwd)/' dead
