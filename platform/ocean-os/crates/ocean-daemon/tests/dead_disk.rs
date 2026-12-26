//! The real daemon beside a disk that does not answer: a mount whose program is stopped.
//! Whoever asks about a folder there hears so in time, everybody else goes on, and the
//! daemon loses no thread. GitHub's machine has `bindfs` for it; see [`Disk::mount`].
#![cfg(target_os = "linux")]

mod fixture_daemon;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::State, http::header::CONTENT_TYPE, response::IntoResponse, routing::post, Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use futures::future::join_all;
use serde_json::{json, Value};
use tokio::{
    net::TcpListener,
    sync::watch,
    time::{sleep, timeout},
};

const SILENT: &str = "the disk with this folder does not answer";
const LEFT_OUT: &str = "1 edited file on a disk that does not answer";
const SILENT_CODE: &str = "folder_does_not_answer";
/// The first question about a folder waits for ten seconds, and a list of folders for
/// three.
const IN_TIME: Duration = Duration::from_secs(20);
const AT_ONCE: Duration = Duration::from_secs(5);
/// How each turn ends. In one folder a link leads there, to the other disk.
const CLAIM: &str = "The first rule is in data/AGENTS.md:1.";
/// A saved note that names the same file.
const NOTE: &str = "The parser rules are in data/AGENTS.md";

/// A folder that shows another one through a program, which is stopped to make the disk
/// silent.
struct Disk {
    program: Child,
    at: PathBuf,
}

impl Disk {
    /// `None`, and a loud word, where nobody can mount one. GitHub's machine can, or this
    /// test would prove nothing.
    async fn mount(folder: &Path, at: &Path) -> Option<Self> {
        let mounted = Self::try_mount(folder, at).await;
        let on_github = std::env::var_os("GITHUB_ACTIONS").is_some();
        match mounted {
            Ok(disk) => return Some(disk),
            Err(why) if on_github => panic!("GitHub's machine has no bindfs: {why}"),
            Err(why) => eprintln!("NOT TESTED: no disk that can be stopped, {why}"),
        }
        None
    }

    async fn try_mount(folder: &Path, at: &Path) -> Result<Self, String> {
        // Without the kernel's memory of what was there a second ago.
        let options = "attr_timeout=0,entry_timeout=0";
        let mut bindfs = Command::new("bindfs");
        bindfs.args(["-f", "--no-allow-other", "-o", options]);
        let bindfs = bindfs.args([folder, at]);
        let program = bindfs.spawn().map_err(|error| error.to_string())?;
        let mut disk = Self {
            program,
            at: at.to_owned(),
        };
        let begun = Instant::now();
        while fs::read_dir(at).unwrap().next().is_none() {
            if let Some(ended) = disk.program.try_wait().unwrap() {
                return Err(format!("bindfs ended with {ended}"));
            }
            assert!(begun.elapsed() < IN_TIME, "bindfs shows nothing");
            sleep(Duration::from_millis(20)).await;
        }
        Ok(disk)
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: the program is a child that nobody waited for yet.
        unsafe { libc::kill(self.program.id() as libc::pid_t, signal) };
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        self.signal(libc::SIGCONT);
        let unmount = ["fusermount3", "fusermount"].map(|program| {
            let mut unmount = Command::new(program);
            unmount.args(["-u", "-z"]).arg(&self.at).output()
        });
        drop(unmount);
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// Asks for the tool that the message names, once the disk is silent, and keeps what the
/// tool said.
struct Model {
    may_answer: watch::Receiver<bool>,
    asked: Mutex<usize>,
    /// By the call.
    heard: Mutex<BTreeMap<String, String>>,
    /// So many requests had the note.
    noted: Mutex<usize>,
}

fn text(message: &Value) -> String {
    match &message["content"] {
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        content => content.as_str().unwrap_or_default().to_owned(),
    }
}

async fn answer(State(model): State<Arc<Model>>, Json(request): Json<Value>) -> impl IntoResponse {
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let has_note = messages.iter().any(|message| text(message).contains(NOTE));
    *model.noted.lock().unwrap() += usize::from(has_note);
    let asks = messages.iter().filter(|message| message["role"] == "user");
    let task = asks.map(text).find_map(|text| {
        let (_, task) = text.split_once("CALL ")?;
        Some(task.trim().to_owned())
    });
    // Ocean asks for a title too, without tools.
    let is_turn = request["tools"].is_array();
    let says = if is_turn { CLAIM } else { "A title" };
    let mut choice = json!({"delta": {"content": says}, "finish_reason": "stop"});
    if let (Some(task), true) = (task, is_turn) {
        let (name, arguments) = task.split_once(' ').unwrap();
        let offered = request["tools"].as_array().unwrap();
        let is_offered = offered.iter().any(|tool| tool["function"]["name"] == name);
        let has_searched = last["tool_call_id"] == "search";
        if last["role"] == "tool" && !has_searched {
            model.heard.lock().unwrap().insert(task, text(last));
        } else {
            // Not every tool is offered at once.
            let search = json!({ "query": name }).to_string();
            let search = json!({"name": "search_tools", "arguments": search});
            let (id, function) = if is_offered || has_searched {
                *model.asked.lock().unwrap() += 1;
                let mut may_answer = model.may_answer.clone();
                may_answer.wait_for(|may| *may).await.unwrap();
                ("call", json!({"name": name, "arguments": arguments}))
            } else {
                ("search", search)
            };
            let call = json!({"index": 0, "id": id, "type": "function", "function": function});
            choice = json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"});
        }
    }
    let body = json!({ "choices": [choice] });
    let body = format!("data: {body}\n\ndata: [DONE]\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

struct Lab {
    root: PathBuf,
    daemon: Daemon,
    model_url: String,
    key: String,
}

type Reply = (u16, Value);

impl Lab {
    async fn start(root: &Path, model_url: &str) -> Daemon {
        let profile = json!([{
            "name": "work", "adapter_id": "adapter", "executable": "/bin/cat",
            "cwd": root.join("dead/work"), "operation": "launch", "target": {"program": "x"},
        }]);
        // The language server that the project has.
        let path = std::env::var("PATH").unwrap();
        let path = format!("{}:{path}", root.join("bin").display());
        start(root, |command| {
            command
                .env("PATH", path)
                .env("OCEAN_MODEL", "glm/glm-5.4")
                .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", model_url)
                .env("OCEAN_AGENTS_DIR", root.join("agents"))
                .env("OCEAN_DAP_PROFILES", profile.to_string())
                .env("OCEAN_YOLO", "1")
                .env("OCEAN_SHUTDOWN_GRACE_SECS", "1")
                .env_remove("OCEAN_LONGHOUSE_MODE");
        })
        .await
    }

    async fn ask(&self, method: &str, path: &str, body: Value) -> Reply {
        let url = format!("{}{path}", self.daemon.base);
        let request = self.daemon.client.request(method.parse().unwrap(), url);
        let request = request.header("x-ocean-operator", &self.key);
        let request = match body {
            Value::Null => request,
            body => request.json(&body),
        };
        let reply = request.timeout(IN_TIME).send().await;
        let reply = reply.unwrap_or_else(|error| panic!("{method} {path}: {error}"));
        let (status, body) = (reply.status().as_u16(), reply.text().await.unwrap());
        let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
        (status, body)
    }

    async fn made(&self, path: &str, body: Value) -> Value {
        let (status, made) = self.ask("POST", path, body).await;
        assert!((200..300).contains(&status), "{path}: {status} {made}");
        made
    }

    fn at(&self, folder: &str) -> String {
        self.root.join(folder).display().to_string()
    }

    /// Begin a turn that calls a tool, and return its chat.
    async fn turn(&self, folder: &str, prompt: &str) -> String {
        let turn = json!({"prompt": prompt, "cwd": self.at(folder), "client_type": "test"});
        let turn = self.made("/v1/agent/turns", turn).await;
        turn["session_id"].as_str().unwrap().to_owned()
    }

    /// One more turn of a chat, which does what the first did.
    async fn again(&self, folder: &str, chat: &str) {
        let turn = json!({
            "prompt": "Again.", "cwd": self.at(folder), "session_id": chat, "client_type": "test",
        });
        let turn = self.made("/v1/agent/turns", turn).await;
        let path = format!("/v1/sessions/{chat}");
        let is_done = async || {
            let (_, detail) = self.ask("GET", &path, Value::Null).await;
            let finished = detail["session"]["finished_requests"].as_array().unwrap();
            finished.contains(&turn["turn_id"])
        };
        self.wait_for("the next turn is done", IN_TIME, is_done)
            .await;
    }

    async fn wait_for(&self, what: &str, limit: Duration, is_so: impl AsyncFn() -> bool) {
        let wait = async {
            while !is_so().await {
                sleep(Duration::from_millis(50)).await;
            }
        };
        let waited = timeout(limit, wait).await;
        waited.unwrap_or_else(|_| panic!("timed out waiting until {what}"));
    }

    async fn completes(&self, chat: &str, limit: Duration) {
        let path = format!("/v1/sessions/{chat}");
        let is_done = async || {
            let (_, detail) = self.ask("GET", &path, Value::Null).await;
            detail["session"]["last_turn_status"] == "completed"
        };
        self.wait_for("a turn is done", limit, is_done).await;
    }

    /// Whoever only asks how the daemon is waits for nobody.
    async fn is_well(&self) {
        let begun = Instant::now();
        assert_eq!(self.ask("GET", "/health", Value::Null).await.0, 200);
        assert!(begun.elapsed() < AT_ONCE, "{:?}", begun.elapsed());
    }

    /// The threads of the daemon that wait for the disk, by what they are called.
    fn lost_threads(&self) -> Vec<String> {
        let tasks = fs::read_dir(format!("/proc/{}/task", self.daemon.id())).unwrap();
        let tasks = tasks.map(|task| task.unwrap().path());
        let read = |task: &Path, file: &str| fs::read_to_string(task.join(file));
        let waiting = tasks.filter(|task| {
            let place = read(task, "wchan").unwrap_or_default();
            place.contains("request_wait_answer")
        });
        let names = waiting.filter_map(|task| read(&task, "comm").ok());
        names.map(|name| name.trim().to_owned()).collect()
    }
}

/// A repository with what Ocean looks for in a project.
fn project(folder: &Path) {
    let script = "mkdir -p src .claude/commands && echo 'fn main() {}' > src/lib.rs && \
                  echo '[package]' > Cargo.toml && echo 'Be good.' > AGENTS.md && \
                  echo 'Say hello.' > .claude/commands/hello.md && git init -q -b main && \
                  git remote add origin https://github.com/example/example && git add . && \
                  git -c user.name=a -c user.email=a@b.invalid commit -qm x";
    fs::create_dir(folder).unwrap();
    let mut make = Command::new("sh");
    let made = make.args(["-c", script]).current_dir(folder).status();
    assert!(made.unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_waits_for_ever_for_a_disk_that_does_not_answer() {
    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    for folder in ["real", "dead", "agents/helper", "bin"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::os::unix::fs::symlink("/bin/false", root.join("bin/rust-analyzer")).unwrap();
    for folder in ["real/work", "real/other", "healthy", "linked"] {
        project(&root.join(folder));
    }
    // A folder on a healthy disk that leads to the other one.
    let link = |to: &str, name: &str| {
        std::os::unix::fs::symlink(root.join(to), root.join("linked").join(name)).unwrap();
    };
    link("dead/work/src/lib.rs", "link.rs");
    link("dead/work", "data");
    fs::write(root.join("agents/helper/agent.toml"), "").unwrap();
    let work = root.join("dead/work");
    // The settings of every turn name it, also those of a turn that works elsewhere.
    let trust = [work, root.join("linked")].map(|root| {
        format!("[[project_compatibility]]\nroot = {root:?}\nsources = [\"claude\"]\n")
    });
    let trust = trust.concat();
    fs::write(root.join("config/ocean.toml"), trust).unwrap();
    let Some(disk) = Disk::mount(&root.join("real"), &root.join("dead")).await else {
        return;
    };

    let (tell, may_answer) = watch::channel(false);
    let model = Arc::new(Model {
        may_answer,
        asked: Mutex::default(),
        heard: Mutex::default(),
        noted: Mutex::default(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(answer));
    let app = app.with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let daemon = Lab::start(&root, &model_url).await;
    let key = fs::read_to_string(root.join("config/operator.key")).unwrap();
    let mut lab = Lab {
        root,
        daemon,
        model_url,
        key: key.trim().to_owned(),
    };

    let chat = lab.turn("dead/work", "Hello.").await;
    lab.completes(&chat, IN_TIME).await;
    let made = json!({"name": "work", "workspace_root": lab.at("dead/work")});
    let made = lab.made("/v1/projects", made).await;
    let project = made["project"]["id"].as_str().unwrap().to_owned();
    let rooms = "/v1/rooms/persistent";
    lab.made(rooms, json!({"key": "den", "name": "Den"})).await;
    let resources = format!("{rooms}/den/resources");
    let joined = format!("{rooms}/den/participants");
    let joined = lab.made(&joined, json!({"kind": "human"})).await;
    let me = &joined["room"]["participants"][0]["id"];
    let agents = format!("{rooms}/den/agents");
    let helper = json!({"owner_member_id": me, "agent_package_id": "helper"});
    lab.made(&format!("{agents}/bootstrap"), helper).await;
    let decision = || uuid::Uuid::new_v4().to_string();
    let helper = json!({
        "agent_member_id": "helper", "agent_package_id": "helper", "owner_member_id": me,
        "decision_id": decision(), "activation_policy": "mention",
        "context_policy": "invocation_only", "memory_scope": "none",
        "room_capability_grants": [],
    });
    lab.made(&agents, helper).await;
    let share = async |folder: &str| {
        let shared = json!({
            "decision_id": decision(), "display_name": "Work", "local_root": lab.at(folder),
            "access_mode": "read", "authorized_agent_member_ids": ["helper"],
        });
        let shared = lab.made(&resources, shared).await;
        let id = shared["resource"]["resource_id"].as_str().unwrap();
        format!("{resources}/{id}")
    };
    let shared = share("dead/work").await;
    let shared_link = share("linked").await;

    tell.send_replace(true);
    let used = async |folder: &str, tool: &str, arguments: Value| {
        let chat = lab.turn(folder, &format!("CALL {tool} {arguments}")).await;
        lab.completes(&chat, IN_TIME).await;
        chat
    };
    let file = lab.at("dead/work/src/lib.rs");
    let write = |path: String| json!({"path": path, "content": "x"});
    // A chat there that can be taken back.
    let wrote = used("dead/work", "write", write("wrote".into())).await;
    // Two that work beside each other, and only one has written there.
    let wrote_there = used("linked", "write", write(lab.at("dead/work/from-afar"))).await;
    let wrote_here = used("linked", "write", write("here".into())).await;
    // The history of a chat elsewhere that has used a file there names that for good.
    let used = used("healthy", "read", json!({ "path": file })).await;
    let said = std::mem::take(&mut *model.heard.lock().unwrap());
    assert_eq!(said.len(), 4);
    let is_done = |said: &String| said.contains("main") || said.contains("wrote");
    assert!(said.values().all(is_done), "{said:?}");
    let changes = format!("/v1/sessions/{wrote}/changes");
    let recorded = async || {
        let (_, changes) = lab.ask("GET", &changes, Value::Null).await;
        let turn = &changes["turns"][0];
        let is_there = turn["files"][0]["path"] == "wrote";
        is_there.then(|| json!({ "turns": [turn["turn_id"]] }))
    };
    let is_recorded = async || recorded().await.is_some();
    lab.wait_for("the change is recorded", IN_TIME, is_recorded)
        .await;
    let undo = format!("/v1/sessions/{wrote}/undo");
    let turns_back = recorded().await.unwrap();
    lab.made(&undo, turns_back.clone()).await;
    // The handover of a chat whose last answer names a file there.
    let hand_over = |chat: &str| format!("/v1/sessions/{chat}/handoff");
    let handover = lab.made(&hand_over(&wrote_there), json!({})).await;
    let handover = handover["handoff"]["path"].as_str().unwrap();
    let claims = |path: &str| fs::read_to_string(path).unwrap().matches(CLAIM).count();
    assert_eq!(claims(handover), 2, "the answer, and what is checked");
    let note = json!({"text": NOTE, "cwd": lab.at("linked")});
    lab.made("/v1/memory", note).await;
    tell.send_replace(false);
    *model.asked.lock().unwrap() = 0;

    // Each of these is at the model when the disk goes silent.
    let tools = [
        ("dead/work", "read", json!({"path": "src/lib.rs"})),
        ("dead/work", "grep", json!({"pattern": "main"})),
        ("dead/work", "bash", json!({"command": "echo hello"})),
        ("dead/work", "write", json!({"path": "new", "content": "x"})),
        (
            "dead/work",
            "lsp",
            json!({"action": "diagnostics", "file": "src/lib.rs"}),
        ),
        ("healthy", "ls", json!({ "path": lab.at("dead") })),
        (
            "healthy",
            "glob",
            json!({ "pattern": lab.at("dead/work/**/*.rs") }),
        ),
        (
            "healthy",
            "lsp",
            json!({"action": "diagnostics", "file": file}),
        ),
    ];
    let turns = tools.each_ref().map(|(folder, name, arguments)| {
        let call = format!("CALL {name} {arguments}");
        let lab = &lab;
        async move { lab.turn(folder, &call).await }
    });
    let turns = join_all(turns).await;
    // A thread that nobody gets back: the pipe has no other end.
    let pipe = lab.root.join("healthy/pipe");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let all_ask = async || *model.asked.lock().unwrap() == tools.len();
    lab.wait_for("all turns ask the model", IN_TIME, all_ask)
        .await;
    disk.signal(libc::SIGSTOP);
    tell.send_replace(true);

    let dead = lab.at("dead/work");
    let new = lab.at("dead/new");
    let cwd = |path: &str| format!("{path}?cwd={dead}");
    let of_chat = |path: &str| format!("/v1/sessions/{chat}/{path}");
    let of_shared = |path: &str| format!("{shared}/{path}");
    let brief = json!({"prompt": "hello", "query": "hello", "role": "reader", "cwd": dead});
    let look = json!({"agent_member_id": "helper", "path": "."});
    let look_there = json!({"agent_member_id": "helper", "path": "data/AGENTS.md"});
    let command = json!({"root": dead, "name": "hello", "arguments": ""});
    let command = json!({"prompt": "", "cwd": dead, "project_command": command});
    let below = format!("{dead}/src");
    let below = json!({"prompt": "Hello.", "cwd": below, "project_id": project});
    let debug = json!({"profile": "work"});
    let trust = json!({"root": dead, "sources": ["codex"]});
    let made = json!({"name": "new", "workspace_root": new});
    let source = json!({"kind": "local-path", "path": dead});
    let install = json!({"expected_state_revision": 0, "source": source});
    let github = format!("/v1/repo/github/{project}/commits");
    let none = Value::Null;
    // Who asks, and the status and the word of the answer.
    let questions = [
        ("GET", cwd("/v1/agent/project-commands"), &none, 503, SILENT),
        ("GET", cwd("/v1/agent/rules"), &none, 503, SILENT),
        ("GET", cwd("/v1/agent/handoff"), &none, 503, SILENT),
        (
            "GET",
            format!("/v1/agent/handoff?cwd={}", lab.at("linked")),
            &none,
            200,
            handover,
        ),
        ("GET", cwd("/v1/lsp"), &none, 503, SILENT),
        ("GET", of_chat("diff"), &none, 503, SILENT),
        ("GET", of_chat("changes"), &none, 200, SILENT),
        ("POST", of_chat("handoff"), &json!({}), 503, SILENT),
        (
            "GET",
            format!("/v1/fs/dirs?path={dead}"),
            &none,
            503,
            SILENT,
        ),
        (
            "GET",
            format!("/v1/fs/file?path={dead}/AGENTS.md"),
            &none,
            503,
            SILENT,
        ),
        ("POST", undo, &turns_back, 503, SILENT),
        // Another disk can begin below a folder that answers.
        (
            "GET",
            format!("/v1/fs/file?path={}/link.rs", lab.at("linked")),
            &none,
            503,
            SILENT,
        ),
        (
            "GET",
            format!("/v1/sessions/{wrote_there}/diff"),
            &none,
            200,
            LEFT_OUT,
        ),
        (
            "POST",
            format!("{shared_link}/read"),
            &look_there,
            200,
            SILENT_CODE,
        ),
        (
            "GET",
            format!("/v1/fs/dirs?path={}", lab.at("")),
            &none,
            200,
            "dead",
        ),
        ("GET", github, &none, 503, SILENT_CODE),
        ("GET", "/v1/projects".into(), &none, 200, "work"),
        ("GET", cwd("/v1/agent/sessions"), &none, 200, &chat),
        ("POST", "/v1/projects".into(), &made, 503, SILENT),
        (
            "POST",
            "/v1/agent/rules/trust".into(),
            &trust,
            503,
            SILENT_CODE,
        ),
        (
            "POST",
            "/v1/extensions/install".into(),
            &install,
            503,
            SILENT_CODE,
        ),
        ("POST", "/v1/agent/turns".into(), &command, 400, SILENT),
        // It begins, and waits.
        ("POST", "/v1/agent/turns".into(), &below, 202, "running"),
        ("POST", "/v1/debug/launch".into(), &debug, 503, SILENT_CODE),
        ("POST", "/v1/skills/query".into(), &brief, 200, SILENT),
        ("POST", "/v1/longhouse/prepare".into(), &brief, 200, SILENT),
        ("POST", "/v1/longhouse/inspect".into(), &brief, 200, SILENT),
        ("POST", "/v1/workflows/prepare".into(), &brief, 200, SILENT),
        ("POST", of_shared("list"), &look, 200, SILENT_CODE),
        ("POST", of_shared("read"), &look, 200, SILENT_CODE),
    ];
    let own = &lab;
    let asked = questions
        .iter()
        .map(|(method, path, body, status, word)| async move {
            let (said, answer) = own.ask(method, path, (*body).clone()).await;
            let has_word = answer.to_string().contains(word);
            let is_right = said == *status && has_word;
            (!is_right).then(|| format!("{method} {path}: {said} {answer}"))
        });
    let beside = async {
        for _ in 0..8 {
            lab.is_well().await;
            sleep(Duration::from_millis(500)).await;
        }
        let begun = Instant::now();
        let healthy = lab.turn("healthy", "Hello.").await;
        lab.completes(&healthy, AT_ONCE).await;
        assert!(begun.elapsed() < AT_ONCE, "{:?}", begun.elapsed());
    };
    let (wrong, ()) = tokio::join!(join_all(asked), beside);
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{wrong:#?}");

    // A new chat there gets the note that names the link.
    let asks = lab.turn("linked", "Where are the parser rules?").await;
    lab.completes(&asks, IN_TIME).await;
    assert!(*model.noted.lock().unwrap() > 0);

    // What hung on a link takes nothing away from the folder that it is in.
    let more = json!({"text": "Deploys take an hour.", "cwd": lab.at("linked")});
    let commands = format!("/v1/agent/project-commands?cwd={}", lab.at("linked"));
    // They also say that the other trusted project is on the silent disk.
    let (_, commands) = lab.ask("GET", &commands, none.clone()).await;
    assert_eq!(commands["commands"][0]["name"], "/hello", "{commands}");
    let look_here = json!({"agent_member_id": "helper", "path": "AGENTS.md"});
    let beside_the_link = [
        ("POST", "/v1/memory".into(), &more, "saved"),
        (
            "GET",
            format!("/v1/fs/file?path={}/AGENTS.md", lab.at("linked")),
            &none,
            "Be good.",
        ),
        (
            "GET",
            format!("/v1/sessions/{wrote_here}/diff"),
            &none,
            "here",
        ),
        (
            "POST",
            format!("{shared_link}/read"),
            &look_here,
            "Be good.",
        ),
    ];
    for (method, path, body, word) in beside_the_link {
        let (status, answer) = lab.ask(method, &path, body.clone()).await;
        let answer = answer.to_string();
        let is_right = status == 200 && answer.contains(word) && !answer.contains("not answer");
        assert!(is_right, "{method} {path}: {status} {answer}");
    }

    // Nor does a chat that names the link in its last answer. Its handover claims nothing
    // of the file, and what the chat wrote on the other disk is only counted.
    for (chat, is_left_out) in [(&wrote_there, true), (&wrote_here, false)] {
        let written = lab.made(&hand_over(chat), json!({})).await;
        let path = written["handoff"]["path"].as_str().unwrap();
        assert_eq!(claims(path), 1);
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.contains(LEFT_OUT), is_left_out, "{text}");
    }

    for turn in &turns {
        lab.completes(turn, IN_TIME).await;
    }
    let heard = model.heard.lock().unwrap().clone();
    assert_eq!(heard.len(), tools.len());
    for (tool, said) in &heard {
        assert!(said.contains(SILENT), "{tool}: {said}");
    }

    // Rounds that name a file there cost no more threads, however many there are.
    lab.again("healthy", &used).await;
    let lost = lab.lost_threads().len();
    for _ in 0..2 {
        lab.again("healthy", &used).await;
    }
    assert_eq!(lab.lost_threads().len(), lost);

    // A turn that begins now waits for the disk and holds up nobody.
    let begun = Instant::now();
    let waiting = lab.turn("dead/work", "Hello.").await;
    assert!(begun.elapsed() < AT_ONCE, "{:?}", begun.elapsed());
    let lost = lab.lost_threads();
    let is_asking = |name: &String| name.starts_with("ocean-folder");
    assert!(!lost.is_empty() && lost.iter().all(is_asking), "{lost:?}");
    println!("{} threads wait for the disk", lost.len());

    // Threads that nobody gets back do not hold up the end, nor the disk the next start.
    *model.asked.lock().unwrap() = 0;
    lab.turn("healthy", "CALL read {\"path\": \"pipe\"}").await;
    let is_asked = async || *model.asked.lock().unwrap() > 0;
    lab.wait_for("the last turn asks the model", IN_TIME, is_asked)
        .await;
    let begun = Instant::now();
    lab.daemon.stop().await;
    assert!(begun.elapsed() < IN_TIME, "{:?}", begun.elapsed());
    let begun = Instant::now();
    lab.daemon = Lab::start(&lab.root, &lab.model_url).await;
    assert!(begun.elapsed() < IN_TIME, "{:?}", begun.elapsed());
    lab.is_well().await;

    disk.signal(libc::SIGCONT);
    let detail = format!("/v1/sessions/{waiting}");
    let is_there = async || lab.ask("GET", &detail, Value::Null).await.0 == 200;
    lab.wait_for("the chat is there", IN_TIME, is_there).await;
    let (status, _) = lab.ask("GET", &cwd("/v1/agent/rules"), Value::Null).await;
    assert_eq!(status, 200, "the disk answers again");
}
