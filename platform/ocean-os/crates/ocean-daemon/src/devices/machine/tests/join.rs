//! From the code to the goodbye.

use super::*;

const NO: &str = "Nothing was changed.";
const REMOVED: &str = "What was added is removed again.";

#[tokio::test]
async fn a_machine_is_connected_step_by_step_and_goes_without_a_trace() {
    for shell in shells() {
        let place = Place::with_keys().await;
        let before = tree(&place.home());
        let code = place.code().await;
        let mut script = place.paste(shell, &[&code]).await;
        let number = script.value("Number: ").await;
        let now = place.overview().await;
        let waiting = json!({
            "id": now["waiting"]["id"],
            "label": "box.example.ts.net",
            "sign_in": "tag:server",
            "machine": { "name": "box", "user": "gardener", "port": 22 },
        });
        assert_eq!(now["waiting"], waiting);
        assert!(!now.to_string().contains(&format!("\"{number}\"")));
        place.says_yes(&script, "box").await;
        script.until("Add this? [y/n]").await;

        // The person sees the exact line, and nothing has changed yet.
        let machine = place.overview().await["joining"].clone();
        let id = machine["id"].as_str().unwrap();
        let state = json!({ "id": id, "name": "box", "state": "adding", "message": null });
        assert_eq!(machine, state);
        let said = script.said();
        let line = said.lines().find(|line| line.starts_with("  restrict,"));
        let line = line.unwrap().trim_start().to_string();
        let home = place.home().display().to_string();
        let start = format!(
            "restrict,from=\"192.0.2.10,2001:db8::10\",command=\"{home}/.ocean-gate/gate {id}\" \
             ssh-ed25519 AAAA"
        );
        assert!(line.starts_with(&start), "{line}");
        assert!(line.ends_with(&format!(" ocean-{id}")), "{line}");
        assert!(
            said.contains(&format!("{home}/.ssh/authorized_keys")),
            "{said}"
        );
        assert_eq!(tree(&place.home()), before);
        assert!(place.asked().is_empty());

        script.types("y\n");
        assert!(script.ends().await.success(), "{}", script.said());
        assert!(script
            .said()
            .contains("Connected. Ocean may ask for: status."));
        let keys = std::fs::read(place.keys()).unwrap();
        assert_eq!(keys, [line.as_bytes(), b"\n", KEYS].concat());
        let after = tree(&place.home());
        assert_eq!(after[&place.keys()].0, 0o640, "its mode stays");
        assert_eq!(after[&place.home().join(".ocean-gate/gate")].0, 0o700);
        let asked = place.asked();
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(asked[0].starts_with("echo "));
        assert_eq!(asked[1], "'ocean-gate' 'status' '--requester' 'owner'");
        assert!(asked[2].starts_with("'ocean-gate' 'no-"));

        // It can be asked for its status at once, and not for anything else.
        let now = place.overview().await;
        assert_eq!(now["joining"]["state"], "connected");
        assert_eq!(now["code_ends_at"], Value::Null);
        assert_eq!(now["devices"], json!([]), "it is no phone");
        let shown = &now["machines"][0];
        assert_eq!(
            (
                &shown["name"],
                &shown["user"],
                &shown["host"],
                &shown["port"]
            ),
            (&json!("box"), &json!("gardener"), &json!(HERE), &json!(22))
        );
        let shown = now.to_string();
        let machine = place.devices().machine(id).unwrap();
        assert!(!shown.contains(&machine.secret_sha256) && !shown.contains("ssh-ed25519"));
        let registry = DeviceRegistry::of(&place.ocean.state).unwrap();
        assert!(registry.action_for_grant("device:box:status").is_some());
        assert_eq!(place.devices().joined().unwrap()[0].host_key, TEST_HOST_KEY);

        let known_hosts = place.devices().list.folder().join("known_hosts/box");
        assert!(known_hosts.exists());
        let route = format!("DELETE /v1/devices/{id}");
        let (status, answer) = place.ocean.owner(&route, json!({})).await;
        assert_eq!(
            (status, answer),
            (StatusCode::OK, json!({ "ok": true, "message": null }))
        );
        assert_eq!(tree(&place.home()), before);
        assert!(!known_hosts.exists());
        place.nothing_is_connected().await;
    }
}

#[tokio::test]
async fn without_a_y_nothing_is_written() {
    for answer in ["n\n", "\n", "yy\n", "\x04", "\x03"] {
        let place = Place::with_keys().await;
        let before = tree(&place.home());
        let mut script = place.asks(&[]).await;
        script.types(answer);
        assert!(!script.ends().await.success());
        let said = script.said();
        assert!(answer == "\x03" || said.contains(NO), "{answer:?}: {said}");
        assert!(!said.contains(REMOVED), "{answer:?}: {said}");
        assert_eq!(tree(&place.home()), before, "{answer:?}");
        assert!(place.asked().is_empty());
        let now = place.overview().await;
        assert_eq!(now["joining"]["state"], "failed", "{answer:?}");
        assert_eq!(
            now["joining"]["message"],
            "The machine was not connected: it was refused or stopped there."
        );
        place.nothing_is_connected().await;
    }
}

#[tokio::test]
async fn a_y_from_before_the_question_is_no_answer() {
    for shell in shells() {
        let place = Place::with_keys().await;
        let before = tree(&place.home());
        let code = place.code().await;
        let mut script = place.paste(shell, &[&code]).await;
        script.until("Number: ").await;
        script.types("y\ny\n");
        place.says_yes(&script, "box").await;
        script.until("Add this? [y/n]").await;
        script.types("n\n");
        assert!(!script.ends().await.success());
        assert!(script.said().contains(NO), "{shell}: {}", script.said());
        assert_eq!(tree(&place.home()), before);
    }
}

#[tokio::test]
async fn stopping_it_after_the_y_takes_everything_back() {
    for with_keys in [true, false] {
        for shell in shells() {
            let place = if with_keys {
                Place::with_keys().await
            } else {
                Place::new().await
            };
            let before = tree(&place.home());
            place.set("slow", true);
            let code = place.code().await;
            let mut script = place.paste(shell, &[&code]).await;
            place.says_yes(&script, "box").await;
            script.until("Add this? [y/n]").await;
            script.types("y\n");
            script.until("Ocean tries it").await;
            assert_ne!(tree(&place.home()), before);
            script.types("\x03");
            assert!(!script.ends().await.success());
            let said = script.said();
            assert_eq!(said.matches(REMOVED).count(), 1, "{said}");
            assert_eq!(tree(&place.home()), before, "{shell}");
            place.set("slow", false);
            // What Ocean finds out now is too late.
            let now = place.overview().await;
            assert_eq!(now["joining"]["state"], "failed");
            place.nothing_is_connected().await;
        }
    }
}

#[tokio::test]
async fn a_machine_that_fails_a_check_is_not_kept_on_either_side() {
    let gate = |text: &str| Some(format!("#!/bin/sh\n{text}"));
    let status =
        r#"case $SSH_ORIGINAL_COMMAND in *status*) echo '{"disk_free_gb":1}'; exit 0;; esac"#;
    for (switch, own_gate, code) in [
        (
            "unlimited",
            None,
            "Turn it off for this machine, or use another port.",
        ),
        (
            "off",
            None,
            "Ocean cannot reach ssh on the machine over Tailscale.",
        ),
        ("", gate("exit 1"), "the gate did not answer `status`"),
        (
            "",
            gate("case $SSH_ORIGINAL_COMMAND in echo*) exit 1;; esac; echo hello"),
            "the gate did not answer `status`",
        ),
        (
            "",
            gate(&format!(
                "{status}\ncase $SSH_ORIGINAL_COMMAND in echo*) exit 1;; esac"
            )),
            "The gate said yes to a name that it cannot know.",
        ),
        (
            "",
            gate(&format!("{status}\nexit 255")),
            "The connection to the machine broke",
        ),
    ] {
        let place = Place::with_keys().await;
        let path = place.home().join("my-gate");
        if let Some(text) = &own_gate {
            program(&path, text);
        }
        let before = tree(&place.home());
        if !switch.is_empty() {
            place.set(switch, true);
        }
        let path = path.display().to_string();
        let arguments = ["--gate", path.as_str()];
        let arguments = if own_gate.is_some() {
            &arguments[..]
        } else {
            &[]
        };
        let mut script = place.asks(arguments).await;
        script.types("y\n");
        assert!(!script.ends().await.success(), "{code}");
        let said = script.said();
        assert!(
            said.contains(code) && said.contains(REMOVED),
            "{code}: {said}"
        );
        assert_eq!(tree(&place.home()), before, "{code}");
        let now = place.overview().await;
        let message = now["joining"]["message"].as_str().unwrap();
        assert!(message.contains(code), "{message}");
        place.nothing_is_connected().await;
    }
}

#[tokio::test]
async fn the_owner_can_stop_it_until_it_is_connected() {
    let place = Place::with_keys().await;
    let before = tree(&place.home());
    place.set("slow", true);
    let mut script = place.asks(&[]).await;
    script.types("y\n");
    script.until("Ocean tries it").await;
    let ends_at = place.overview().await["code_ends_at"].clone();
    assert!(ends_at.is_string());
    let (status, _) = place
        .ocean
        .owner("DELETE /v1/devices/codes", json!({ "ends_at": ends_at }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!script.ends().await.success());
    assert!(
        script.said().contains("This code has ended."),
        "{}",
        script.said()
    );
    assert_eq!(tree(&place.home()), before);
    place.set("slow", false);
    assert_eq!(place.overview().await["joining"], Value::Null);
    place.nothing_is_connected().await;
}

#[tokio::test]
async fn a_gate_of_your_own_is_used_and_none_is_installed() {
    let place = Place::new().await;
    let path = place.home().join("my-gate");
    let text = r#"case $SSH_ORIGINAL_COMMAND in
        "'ocean-gate' 'status' '--requester' 'owner'") echo '{"disk_free_gb":1}' ;;
        *) exit 1 ;;
    esac"#;
    program(&path, &format!("#!/bin/sh\n{text}"));
    let path = path.display().to_string();
    let machine = place.connected(&["--gate", &path]).await;
    let keys = std::fs::read_to_string(place.keys()).unwrap();
    assert!(keys.contains(&format!("command=\"{path}\"")), "{keys}");
    assert!(!place.home().join(".ocean-gate").exists());

    // It knows no `leave`, so the person has to delete the line.
    let config = place.ocean.folder.path();
    let to_do = place.devices().remove_machine(&machine, config).await;
    let to_do = to_do.unwrap().unwrap();
    assert!(
        to_do.contains(&format!("ends in ocean-{}", machine.id)),
        "{to_do}"
    );
    place.nothing_is_connected().await;
}

#[tokio::test]
async fn joining_again_replaces_the_line_the_entry_and_the_key() {
    let place = Place::with_keys().await;
    let first = place.connected(&[]).await;
    // It is offered the name that it has, whatever the network calls it now.
    place.signed_in(json!({
        "Node": { "Name": "attic.example.ts.net.", "Tags": [] },
        "UserProfile": { "LoginName": ANA },
    }));
    let code = place.code().await;
    let mut script = place.paste("/bin/sh", &[&code]).await;
    script.until("Number: ").await;
    let waiting = place.overview().await["waiting"].clone();
    assert_eq!(waiting["label"], "attic.example.ts.net");
    assert_eq!(waiting["machine"]["name"], "box");
    place.says_yes(&script, "box").await;
    script.until("Add this? [y/n]").await;
    script.types("y\n");
    assert!(script.ends().await.success(), "{}", script.said());
    let machines = place.devices().list.machines().unwrap();
    assert_eq!(machines.len(), 1);
    assert_ne!(machines[0].id, first.id);
    let keys = std::fs::read(place.keys()).unwrap();
    let keys = String::from_utf8_lossy(&keys).into_owned();
    assert!(
        !keys.contains(&first.id) && keys.contains(&machines[0].id),
        "{keys}"
    );
    assert_eq!(files(&place.devices().keys()), 1);
    assert!(place
        .devices()
        .list
        .folder()
        .join("known_hosts/box")
        .exists());

    // One that comes to nothing leaves the first as it was.
    let before = tree(&place.home());
    let mut script = place.asks(&[]).await;
    place.set("slow", true);
    script.types("y\n");
    script.until("Ocean tries it").await;
    script.types("\x03");
    assert!(!script.ends().await.success());
    place.set("slow", false);
    let mut after = tree(&place.home());
    // The gate has seen Ocean's test meanwhile.
    let log = place.home().join(".ocean-gate/log");
    assert!(after.contains_key(&log));
    after.insert(log.clone(), before[&log].clone());
    assert_eq!(after, before);
    let kept = place.devices().list.machines().unwrap();
    assert_eq!((kept.len(), &kept[0].id), (1, &machines[0].id));
    assert_eq!(files(&place.devices().keys()), 1);
}

#[tokio::test]
async fn a_machine_that_is_off_is_removed_here_and_the_person_told_the_rest() {
    let place = Place::with_keys().await;
    let machine = place.connected(&[]).await;
    place.set("off", true);
    // The file still has actions for it, which nobody can reach any more.
    let config = place.ocean.folder.path();
    std::fs::write(config.join("devices.toml"), "[devices.box]\n").unwrap();
    assert!(DeviceRegistry::of(&place.ocean.state).is_ok());
    let route = format!("DELETE /v1/devices/{}", machine.id);
    let (status, answer) = place.ocean.owner(&route, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let to_do = answer["message"].as_str().unwrap();
    let clean = format!("~/.ocean-gate/gate {} leave", machine.id);
    assert!(
        to_do.contains(&format!("As gardener on that machine, run: {clean}")),
        "{to_do}"
    );
    assert!(to_do.contains("device `box`: it has no `host`"), "{to_do}");
    place.nothing_is_connected().await;
    let (status, _) = place.ocean.owner(&route, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The command does what it says.
    let clean = clean.replace("~/", &format!("{}/", place.home().display()));
    let ran = std::process::Command::new("/bin/sh")
        .args(["-c", &clean])
        .env("HOME", place.home())
        .output()
        .unwrap();
    assert!(ran.status.success());
    assert_eq!(std::fs::read(place.keys()).unwrap(), KEYS);
    assert!(!place.home().join(".ocean-gate").exists());
}

#[tokio::test]
async fn the_list_has_the_last_use_as_exactly_as_that_of_a_phone() {
    let place = Place::new().await;
    let machine = place.connected(&[]).await;
    let joined = machine.last_seen_at;
    let list = &place.devices().list;
    let last = || list.machines().unwrap()[0].last_seen_at;
    let soon = joined + chrono::TimeDelta::minutes(59);
    let later = joined + chrono::TimeDelta::minutes(61);
    list.machine_used(&machine.id, soon);
    list.machine_used("another", later);
    assert_eq!(last(), joined);
    list.machine_used(&machine.id, later);
    assert_eq!(last(), later);
}

#[tokio::test]
async fn every_call_of_a_run_comes_from_one_address_and_ipv4_is_the_first_choice() {
    for (no_ipv4, host) in [(false, HERE), (true, HERE_6)] {
        for shell in shells() {
            let place = Place::with_keys().await;
            if no_ipv4 {
                place.set("no-ipv4", true);
            }
            let code = place.code().await;
            let mut script = place.paste(shell, &[&code]).await;
            place.says_yes(&script, "box").await;
            script.until("Add this? [y/n]").await;
            script.types("y\n");
            assert!(script.ends().await.success(), "{}", script.said());
            assert_eq!(place.devices().list.machines().unwrap()[0].host, host);
        }
    }
}

/// The script was stopped before it heard that Ocean had kept the machine.
#[tokio::test]
async fn a_machine_that_is_connected_can_still_take_it_back() {
    let place = Place::with_keys().await;
    let (secret, id) = place.waits_for_the_line().await;
    let (devices, address) = (place.devices(), HERE.parse().unwrap());
    let machine = devices.live().machine.as_ref().unwrap().machine.clone();
    devices.line_added(&secret, address);
    devices.checked(&machine, Ok(()));
    assert_eq!(devices.joined().unwrap().len(), 1);
    assert!(devices.keys().join(&id).exists());

    let mine = [("x-ocean-machine", secret.as_str())];
    let leave = "DELETE /v1/devices/machine/self";
    let (status, said) = asks(&place, leave, &mine, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    place.nothing_is_connected().await;
}

#[tokio::test]
async fn a_key_that_no_machine_got_does_not_stay() {
    let place = Place::with_keys().await;
    let kept = place.connected(&[]).await;
    let keys = place.devices().keys();
    let names = || {
        let files = std::fs::read_dir(&keys).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        names.collect::<std::collections::BTreeSet<_>>()
    };
    let name = |id: &str| id.to_string();
    // Ocean stopped after the owner's yes. Another Ocean may still be at the second.
    let (left, young) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let long_ago = std::time::SystemTime::now() - LONGEST_JOINING - Duration::from_secs(60);
    let public = format!("{left}.pub");
    for (name, old) in [
        (left.to_string(), true),
        (public, true),
        (kept.id.clone(), true),
        // A person put this one there.
        (name("box"), true),
        (young.to_string(), false),
    ] {
        let path = keys.join(name);
        let mut open = std::fs::OpenOptions::new();
        let file = open.append(true).create(true).open(path).unwrap();
        if old {
            file.set_modified(long_ago).unwrap();
        }
    }
    let list = place.devices().list.folder().join("devices.json");
    let saved = std::fs::read(&list).unwrap();
    std::fs::write(&list, "{").unwrap();
    place.devices().delete_left_keys();
    assert_eq!(
        names().len(),
        5,
        "without a list nobody knows which to delete"
    );
    std::fs::write(&list, saved).unwrap();
    place.devices().delete_left_keys();
    let expected = [name("box"), kept.id.clone(), young.to_string()];
    assert_eq!(names(), expected.into());

    // Nobody asks how far a machine is whose time is over.
    let (_, id) = place.waits_for_the_line().await;
    place.devices().delete_left_keys();
    assert!(names().contains(&id));
    place.devices().live().machine.as_mut().unwrap().ends = Instant::now();
    place.devices().delete_left_keys();
    assert!(!names().contains(&id));
}

#[tokio::test]
async fn a_damaged_list_takes_only_the_joined_machines_away() {
    let place = Place::new().await;
    place.connected(&[]).await;
    let list = place.devices().list.folder().join("devices.json");
    std::fs::write(list, "{").unwrap();
    let file = place.ocean.folder.path().join("devices.toml");
    let by_hand = crate::device_actions::test_devices();
    std::fs::write(&file, &by_hand).unwrap();
    let registry = DeviceRegistry::of(&place.ocean.state).unwrap();
    assert!(registry
        .action_for_grant("device:workbench:status")
        .is_some());
    assert!(registry.action_for_grant("device:box:status").is_none());
    std::fs::write(&file, by_hand + "\n[devices.box]\n").unwrap();
    let refused = DeviceRegistry::of(&place.ocean.state).unwrap_err();
    let refused = refused.to_string();
    assert!(
        refused.contains("cannot read its list of connected machines"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_machine_stays_in_the_list_until_its_key_is_deleted() {
    let place = Place::with_keys().await;
    let machine = place.connected(&[]).await;
    place.set("off", true);
    let keys = place.devices().keys();
    let route = format!("DELETE /v1/devices/{}", machine.id);
    std::fs::set_permissions(&keys, Permissions::from_mode(0o500)).unwrap();
    let (_, answer) = place.ocean.owner(&route, json!({})).await;
    std::fs::set_permissions(&keys, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(answer["error"], "key_not_deleted");
    assert_eq!(place.devices().joined().unwrap().len(), 1);
    let (status, _) = place.ocean.owner(&route, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    place.nothing_is_connected().await;
}

// ── Before anything happens ──────────────────────────────────────────────

/// A download can break anywhere. Whatever has arrived must not start anything.
#[tokio::test]
async fn a_script_that_is_cut_does_nothing() {
    let place = Place::with_keys().await;
    let whole = super::super::routes::script_for(ADDRESS);
    let last = whole.trim_end().rfind('\n').unwrap() + 1;
    let ends = whole.match_indices('\n').map(|(at, _)| at + 1);
    // After every line, and inside the last one.
    let ends = ends.filter(|end| *end <= last);
    let inside = (1..whole.trim_end().len() - last).map(|n| last + n);
    let ends: Vec<_> = ends.chain(inside).collect();
    let before = tree(&place.home());
    let path = format!("{}/bin:/usr/bin:/bin", place.machine.path().display());
    let called = place.machine.path().join("called");
    let run = |shell: &str, text: &str| {
        let mut child = std::process::Command::new(shell)
            .args(["-s", "K7QF-2MXD"])
            .env_clear()
            .env("HOME", place.home())
            .env("PATH", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The shell may stop reading at a mistake.
        let _ = child.stdin.take().unwrap().write_all(text.as_bytes());
        child.wait().unwrap();
    };
    for shell in shells() {
        for end in &ends {
            let part = &whole[..*end];
            // Without its arguments the last line would only say what is missing.
            if part.ends_with("\nmain") || part.ends_with("\nmain ") {
                continue;
            }
            run(shell, part);
            assert!(
                !called.exists(),
                "{shell} up to {end}: {}",
                &part[last.min(*end)..]
            );
        }
        run(shell, &whole);
        assert!(called.exists(), "the whole script does start");
        std::fs::remove_file(&called).unwrap();
    }
    assert_eq!(tree(&place.home()), before);
}

#[tokio::test]
async fn what_is_in_the_way_is_said_before_ocean_hears_of_it() {
    let link = |place: &Place| {
        std::fs::rename(place.keys(), place.home().join("keys")).unwrap();
        std::os::unix::fs::symlink(place.home().join("keys"), place.keys()).unwrap();
    };
    type Change<'a> = &'a dyn Fn(&Place);
    let cases: [(&[&str], Change, &str); 10] = [
        (&[], &|_| {}, "It ends in the code."),
        (&["K7QF;id"], &|_| {}, "It ends in the code."),
        (&["CODE", "--port", "x"], &|_| {}, "as a number"),
        (&["CODE", "--port"], &|_| {}, "as a number"),
        (&["CODE", "--gate", "gate"], &|_| {}, "the whole path"),
        (
            &["CODE", "--gate", "/no/gate"],
            &|_| {},
            "There is no program /no/gate.",
        ),
        (&["CODE", "--gate", "/a b"], &|_| {}, "such as a space"),
        (
            &["CODE"],
            &|place| std::fs::write(place.machine.path().join("uid"), "0").unwrap(),
            "not as root",
        ),
        (&["CODE"], &link, "is a link"),
        (
            &["CODE"],
            &|place| place.set("no-sshd", true),
            "ssh does not answer on port 22",
        ),
    ];
    for (arguments, change, message) in cases {
        let place = Place::with_keys().await;
        change(&place);
        let before = tree(&place.home());
        let code = place.code().await;
        let arguments = arguments
            .iter()
            .map(|word| if *word == "CODE" { &code } else { *word });
        let arguments: Vec<_> = arguments.collect();
        let mut script = place.paste("/bin/sh", &arguments).await;
        assert!(!script.ends().await.success());
        let said = script.said();
        assert!(said.contains(message), "{message}: {said}");
        assert_eq!(tree(&place.home()), before);
        let called = std::fs::read_to_string(place.machine.path().join("called")).unwrap();
        assert!(!called.contains("curl"), "{message}: {called}");
    }

    // Nobody can answer without a terminal.
    let place = Place::new().await;
    let code = place.code().await;
    let text = super::super::routes::script_for(ADDRESS);
    let mut script = std::process::Command::new("/bin/sh");
    // SAFETY: setsid may be called between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut script, || {
            libc::setsid();
            Ok(())
        });
    }
    let ran = script
        .args(["-c", &text, "sh", &code])
        .env("HOME", place.home())
        .env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin", place.machine.path().display()),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert!(
        !ran.status.success() && said.contains("Run this in a terminal."),
        "{said}"
    );
}

// ── The door ─────────────────────────────────────────────────────────────

/// A machine that asks the door by itself.
async fn asks(
    place: &Place,
    route: &str,
    more: &[(&'static str, &str)],
    body: Value,
) -> (StatusCode, String) {
    let mut headers = axum::http::HeaderMap::new();
    let host = format!("{ADDRESS}:{}", place.ocean.port);
    for (name, value) in [("host", host.as_str()), ("x-forwarded-for", HERE)]
        .iter()
        .chain(more)
    {
        headers.insert(*name, value.parse().unwrap());
    }
    let answer = place.ocean.send(route, headers, body).await;
    (answer.status(), answer.text().await.unwrap())
}

const KNOCK: &str = "POST /v1/devices/machine/knock";
const SELF: &str = "GET /v1/devices/machine/self";

fn knock_with(code: &str) -> Value {
    json!({
        "code": code, "user": "gardener", "port": 22, "host_key": TEST_HOST_KEY,
        "own_gate": false,
    })
}

impl Place {
    /// A machine that got the owner's yes as `box`, without a script. Returns its
    /// secret and its id.
    async fn waits_for_the_line(&self) -> (String, String) {
        let code = self.code().await;
        let (status, said) = asks(self, KNOCK, &[], knock_with(&code)).await;
        assert_eq!(status, StatusCode::OK, "{said}");
        let number: u8 = said.split(['\n', ' ']).nth(1).unwrap().parse().unwrap();
        let secret = said.split("secret ").nth(1).unwrap().trim().to_string();
        let id = self.devices().overview().unwrap().waiting.unwrap().id;
        let route = format!("POST /v1/devices/{id}/decision");
        let yes = json!({ "number": number, "name": "box" });
        let (status, answer) = self.ocean.owner(&route, yes).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        (secret, id)
    }
}

#[tokio::test]
async fn each_kind_of_code_is_good_for_its_own_kind_alone() {
    let place = Place::new().await;
    let (phone, _) = place.devices().make_code(None).unwrap();
    let (status, said) = asks(&place, KNOCK, &[], knock_with(&phone)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(said.contains("A machine needs a code of its own"), "{said}");
    let address = HERE.parse().unwrap();
    assert!(place
        .devices()
        .knock(&phone, ANA, address, "iPhone")
        .is_ok());

    let machine = place.code().await;
    let refused = place.devices().knock(&machine, ANA, address, "iPhone");
    assert_eq!(refused.err().unwrap().code(), "wrong_code");
    let (status, said) = asks(&place, KNOCK, &[], knock_with(&machine)).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    // The secret of a machine is that of no phone, nor is its yes.
    let secret = said.split("secret ").nth(1).unwrap().trim();
    assert_eq!(
        place.devices().standing(secret, "tag:server"),
        crate::devices::Standing::Unknown
    );
    let id = place.devices().overview().unwrap().waiting.unwrap().id;
    let number = said.split(['\n', ' ']).nth(1).unwrap().parse().unwrap();
    let phone = place.devices().connect(&id, number, "box", true);
    assert_eq!(phone.err().unwrap().code(), "invalid_request");
    let both = json!({ "machine": true, "open": id });
    let (status, _) = place.ocean.owner("POST /v1/devices/codes", both).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_address_is_the_one_that_tailscale_names() {
    let place = Place::new().await;
    let code = place.code().await;
    let mut lie = knock_with(&code);
    lie["host"] = json!("198.51.100.1");
    let (status, _) = asks(&place, KNOCK, &[], lie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, said) = asks(&place, KNOCK, &[], knock_with(&code)).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let request = place.devices().overview().unwrap().waiting.unwrap();
    assert_eq!(request.machine.unwrap().address.to_string(), HERE);
    // The secret counts only from there.
    let secret = said.split("secret ").nth(1).unwrap().trim().to_string();
    let mine = [("x-ocean-machine", secret.as_str())];
    assert_eq!(
        asks(&place, SELF, &mine, json!({})).await.1,
        "state waiting\n"
    );
    for more in [
        vec![],
        vec![("x-ocean-machine", "guess")],
        vec![mine[0], ("x-forwarded-for", "198.51.100.1")],
    ] {
        let (status, said) = asks(&place, SELF, &more, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{said}");
        let leave = asks(&place, "DELETE /v1/devices/machine/self", &more, json!({})).await;
        assert_eq!(leave.0, StatusCode::OK);
    }
    assert!(place.devices().overview().unwrap().waiting.is_some());

    // The owner's no, and a wrong number.
    let id = &request.id;
    let route = format!("POST /v1/devices/{id}/decision");
    let (status, _) = place.ocean.owner(&route, json!({ "refuse": true })).await;
    assert_eq!(status, StatusCode::OK);
    let (status, said) = asks(&place, SELF, &mine, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(said.contains("did not let this machine in"), "{said}");
}

#[tokio::test]
async fn only_the_owners_machines_and_tagged_ones_may_ask() {
    let place = Place::new().await;
    let code = place.code().await;
    let person = |name: &str| {
        json!({
            "Node": { "Name": "box.example.ts.net." },
            "UserProfile": { "LoginName": name },
        })
    };
    let body = || knock_with(&code);
    let own = ("x-forwarded-for", "192.0.2.10");
    let page = ("origin", "https://elsewhere.example");
    let wrong_host = ("host", "elsewhere.example");
    let funnel = ("tailscale-funnel-request", "?1");
    for (as_whom, more, message) in [
        (
            person("bob@example.com"),
            None,
            "signed in to Tailscale as someone else",
        ),
        (person(""), None, "signed in to Tailscale as someone else"),
        (json!({}), None, "Tailscale did not do what Ocean asked."),
        (
            person(ANA),
            Some(own),
            "This is the computer that Ocean runs on.",
        ),
        (person(ANA), Some(page), "Only the script asks here."),
        (
            person(ANA),
            Some(wrong_host),
            "Use the address that Ocean shows",
        ),
        (
            person(ANA),
            Some(funnel),
            "only on your private Tailscale network",
        ),
    ] {
        place.signed_in(as_whom);
        let more: Vec<_> = more.into_iter().collect();
        let (status, said) = asks(&place, KNOCK, &more, body()).await;
        assert!(
            !status.is_success() && said.contains(message),
            "{message}: {said}"
        );
    }
    place.signed_in(person(ANA));
    for (field, value) in [
        ("user", "root"),
        ("user", "-l"),
        ("user", "a b"),
        ("host_key", "ssh-ed25519"),
        ("host_key", "ssh-ed25519 AAAA\nHost *"),
    ] {
        let mut wrong = body();
        wrong[field] = json!(value);
        let (status, said) = asks(&place, KNOCK, &[], wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {said}");
    }
    let (status, said) = asks(&place, KNOCK, &[], body()).await;
    assert_eq!(status, StatusCode::OK, "{said}");

    // Without a code to try, Tailscale is not even asked.
    place.signed_in(json!({}));
    let (status, said) = asks(&place, KNOCK, &[], body()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(said.contains("This code has ended."), "{said}");
}

#[tokio::test]
async fn a_stranger_cannot_try_for_ever_nor_close_it_for_others() {
    let place = Place::new().await;
    let code = place.code().await;
    place.signed_in(json!({
        "Node": { "Name": "box.example.ts.net." },
        "UserProfile": { "LoginName": "bob@example.com" },
    }));
    let there = [("x-forwarded-for", "198.51.100.1")];
    for _ in 0..5 {
        let (_, said) = asks(&place, KNOCK, &there, knock_with(&code)).await;
        assert!(said.contains("someone else"), "{said}");
    }
    let (_, said) = asks(&place, KNOCK, &there, knock_with(&code)).await;
    assert!(said.contains("Too many wrong codes."), "{said}");
    place.signed_in(json!({ "Node": { "Name": "box.", "Tags": ["tag:server"] } }));
    let (status, _) = asks(&place, KNOCK, &[], knock_with(&code)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_name_has_to_fit_and_a_wrong_number_leaves_no_key() {
    let place = Place::new().await;
    let config = place.ocean.folder.path().join("devices.toml");
    std::fs::write(&config, crate::device_actions::test_devices()).unwrap();
    let code = place.code().await;
    let (_, said) = asks(&place, KNOCK, &[], knock_with(&code)).await;
    let number: u8 = said.split(['\n', ' ']).nth(1).unwrap().parse().unwrap();
    let id = place.devices().overview().unwrap().waiting.unwrap().id;
    let route = format!("POST /v1/devices/{id}/decision");
    for (name, code) in [
        ("", "invalid_name"),
        ("Box", "invalid_name"),
        ("a box", "invalid_name"),
        // A machine of the file has it.
        ("workbench", "name_not_usable"),
    ] {
        let yes = json!({ "number": number, "name": name });
        let (_, answer) = place.ocean.owner(&route, yes).await;
        assert_eq!(answer["error"], code, "{name}");
    }
    let wrong = if number == 99 { 98 } else { 99 };
    let (_, answer) = place
        .ocean
        .owner(&route, json!({ "number": wrong, "name": "box" }))
        .await;
    assert_eq!(answer["error"], "wrong_number");
    place.nothing_is_connected().await;
}

#[test]
fn a_name_from_the_network_fits_or_there_is_a_plain_one() {
    for (label, name) in [
        ("box.example.ts.net", "box"),
        ("Render-Box_2.example.ts.net", "render-box-2"),
        ("-.example.ts.net", "machine"),
        ("", "machine"),
    ] {
        assert_eq!(plain_name(label), name);
        assert!(valid_name(name).is_some());
    }
}
