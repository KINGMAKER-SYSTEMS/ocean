//! A damaged message leaves a line and the room goes on. Everything else that can
//! go wrong while a message is read leaves the message where it is.

use super::*;

const SECRET: &str = "the launch is on friday";
const LOCAL_HUMAN: &str = "11111111-1111-4111-8111-111111111111";

/// Events with their numbers.
type Log = Vec<(u64, Vec<u8>)>;

/// A stand-in for the relay. It keeps a log, and sends each connection what is
/// behind the position that the connection names.
#[derive(Clone)]
struct Relay {
    log: Arc<StdMutex<Log>>,
    /// Ends each connection behind that many bytes of the log.
    cut: Arc<StdMutex<Option<usize>>>,
    /// The members as an answer: status and body.
    members: Arc<StdMutex<(StatusCode, String)>>,
    connections: Arc<AtomicUsize>,
    /// The messages that were sent here, all refused.
    posts: Arc<AtomicUsize>,
}

fn row(sequence: u64, body: &str) -> Value {
    json!({
        "id": format!("ledger-{sequence}"),
        "sequence": sequence.to_string(),
        "event_type": "message",
        "correlation_id": "studio",
        "virtual_path": "/rooms/studio",
        "actor_id": "principal",
        "actor_member_id": "ann",
        "source_id": "ann's stream",
        "source_sequence": sequence.to_string(),
        "timestamp": "2026-12-10T11:30:00.274+02:00",
        "payload": {
            "client_event_id": format!("client-{sequence}"),
            "author_member_id": "ann",
            "body": body,
        },
    })
}

fn event(sequence: u64, data: &[u8]) -> (u64, Vec<u8>) {
    let head = format!("event: room_event\nid: {sequence}\ndata: ");
    (sequence, [head.as_bytes(), data, b"\n\n"].concat())
}

fn message(sequence: u64, body: &str) -> (u64, Vec<u8>) {
    event(sequence, row(sequence, body).to_string().as_bytes())
}

/// Ann is not among the members, so each of her messages asks for them again.
fn members() -> (StatusCode, String) {
    let owner = json!({
        "member_id": LOCAL_HUMAN,
        "actor_type": "user",
        "role_in_room": "owner",
        "display_name": "Owner",
        "joined_at": "2026-07-17T00:00:00Z",
    });
    (StatusCode::OK, json!({ "members": [owner] }).to_string())
}

impl Relay {
    fn new(log: Log) -> Self {
        Self {
            log: Arc::new(StdMutex::new(log)),
            cut: Arc::default(),
            members: Arc::new(StdMutex::new(members())),
            connections: Arc::default(),
            posts: Arc::default(),
        }
    }

    async fn events(State(relay): State<Relay>, headers: HeaderMap) -> axum::response::Response {
        relay.connections.fetch_add(1, Ordering::AcqRel);
        let position: u64 = headers["last-event-id"].to_str().unwrap().parse().unwrap();
        let log = relay.log.lock().unwrap().clone();
        let newest = log.iter().map(|(sequence, _)| *sequence).max().unwrap_or(0);
        let hello = json!({"room_id": "studio", "snapshot_high_water": newest.to_string()});
        let mut bytes: Vec<u8> = log
            .into_iter()
            .filter(|(sequence, _)| *sequence > position)
            .flat_map(|(_, event)| event)
            .collect();
        let cut = *relay.cut.lock().unwrap();
        bytes.truncate(cut.unwrap_or(usize::MAX));
        let bytes = [
            format!("event: hello\ndata: {hello}\n\n").as_bytes(),
            &bytes,
        ]
        .concat();
        let sent = tokio_stream::iter([Ok::<_, Infallible>(bytes)]);
        let body = if cut.is_some() {
            axum::body::Body::from_stream(sent)
        } else {
            axum::body::Body::from_stream(sent.chain(tokio_stream::pending()))
        };
        body.into_response()
    }

    async fn members(State(relay): State<Relay>) -> (StatusCode, String) {
        relay.members.lock().unwrap().clone()
    }

    async fn refuse(State(relay): State<Relay>) -> StatusCode {
        relay.posts.fetch_add(1, Ordering::AcqRel);
        StatusCode::TOO_MANY_REQUESTS
    }

    async fn serve(&self) -> (String, JoinHandle<()>) {
        let app = Router::new()
            .route("/api/v1/rooms/{room}/events", get(Self::events))
            .route("/api/v1/rooms/{room}/members", get(Self::members))
            .route("/api/v1/ledger/events", post(Self::refuse))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }
}

/// A shared room of this Ocean, connected to a [`Relay`].
struct Studio {
    key: RoomKey,
    rooms: Rooms,
    supervisor: FederationSupervisor,
    server: JoinHandle<()>,
    folder: tempfile::TempDir,
}

impl Studio {
    async fn connect(relay: &Relay) -> Self {
        let studio = Self::offline(relay).await;
        studio.supervisor.startup().await;
        studio
    }

    /// Before the start of this Ocean.
    async fn offline(relay: &Relay) -> Self {
        let key = RoomKey::new("studio");
        let folder = tempfile::tempdir().unwrap();
        let mut store = ocean_store::SqliteRoomStore::open(folder.path().join("rooms.db")).unwrap();
        store
            .create(key.clone(), "Studio", None, chrono::Utc::now())
            .unwrap();
        store
            .install_room_credential(&key, "bearer", LOCAL_HUMAN)
            .unwrap();
        let rooms: Rooms = Rooms::new(store);
        let (base, server) = relay.serve().await;
        let supervisor = FederationSupervisor::for_test(
            &base,
            rooms.clone(),
            CancellationToken::new(),
            Duration::from_secs(60),
        );
        Self {
            key,
            rooms,
            supervisor,
            server,
            folder,
        }
    }

    fn messages(&self) -> Vec<ocean_core::RoomMessage> {
        self.rooms
            .read(|store| store.transcript(&self.key, None))
            .unwrap()
    }

    fn bodies(&self) -> Vec<String> {
        self.messages().into_iter().map(|line| line.body).collect()
    }

    fn is_live(&self) -> bool {
        durable_state(&self.rooms, &self.key) == Ok(RoomAccessState::Live)
    }

    fn position(&self) -> Option<u64> {
        durable_cursor(&self.rooms, &self.key).unwrap()
    }

    /// Changes the database behind the back of the store.
    fn sql(&self, sql: &str) {
        let database = rusqlite::Connection::open(self.folder.path().join("rooms.db")).unwrap();
        database.busy_timeout(Duration::from_secs(5)).unwrap();
        database.execute_batch(sql).unwrap();
    }

    fn reasons(&self) -> Vec<Value> {
        let behind = serde_json::to_value(self.supervisor.rooms_behind()).unwrap();
        let behind = behind.as_array().unwrap();
        behind.iter().map(|room| room["reason"].clone()).collect()
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let waiting = async {
            while !done(self) {
                sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), waiting)
            .await
            .unwrap_or_else(|_| panic!("{what}: {:?} {:?}", self.reasons(), self.bodies()));
    }

    async fn end(self) {
        self.supervisor.shutdown().await;
        self.server.abort();
    }
}

/// Everything that can be wrong with the message itself.
fn damaged() -> Vec<Vec<u8>> {
    // The message is at the end, as the relay sends it.
    let text = |row: &Value| {
        let mut head = row.clone();
        head.as_object_mut().unwrap().remove("payload");
        let head = head.to_string();
        let head = head.strip_suffix('}').unwrap();
        format!("{head},\"payload\":{}}}", row["payload"])
    };
    let whole = text(&row(0, SECRET));
    let cut = whole.find("friday").unwrap();
    let mut no_text = row(0, "");
    no_text["payload"]["body"] = json!([SECRET]);
    let mut no_author = row(0, SECRET);
    no_author["actor_member_id"] = Value::Null;
    vec![
        text(&row(0, &SECRET.repeat(70 * 1024 / SECRET.len()))).into_bytes(),
        text(&row(0, &SECRET.repeat(40_000))).into_bytes(),
        whole.as_bytes()[..cut].to_vec(),
        whole.replace("friday\"", "friday").into_bytes(),
        [&whole.as_bytes()[..cut], b"\xff", &whole.as_bytes()[cut..]].concat(),
        text(&no_text).into_bytes(),
        text(&no_author).into_bytes(),
    ]
}

/// Gives a row of `damaged` a number.
fn numbered(data: &[u8], sequence: u64) -> (u64, Vec<u8>) {
    let (from, to) = (br#""sequence":"0""#, format!("\"sequence\":\"{sequence}\""));
    let at = data
        .windows(from.len())
        .position(|part| part == from)
        .unwrap();
    let data = [&data[..at], to.as_bytes(), &data[at + from.len()..]].concat();
    event(sequence, &data)
}

#[tokio::test]
async fn damaged_messages_leave_a_line_each_and_hold_up_nothing() {
    // Each kind between two good ones, then ten in a row.
    let mut log = vec![message(1, "good 1")];
    for data in damaged() {
        let next = log.last().unwrap().0 + 1;
        log.push(numbered(&data, next));
        log.push(message(next + 1, "good"));
    }
    let first_of_ten = log.last().unwrap().0 + 1;
    let ten = first_of_ten..first_of_ten + 10;
    log.extend(
        ten.clone()
            .map(|sequence| numbered(&damaged()[2], sequence)),
    );
    log.push(message(ten.end, "the end"));
    let relay = Relay::new(log.clone());
    let studio = Studio::connect(&relay).await;

    studio
        .until("every message", |studio| studio.position() == Some(ten.end))
        .await;

    let messages = studio.messages();
    assert_eq!(messages.len(), log.len(), "one line for each message");
    let (lines, good): (Vec<_>, Vec<_>) = messages
        .iter()
        .partition(|line| line.kind == RoomMessageKind::System);
    assert_eq!(lines.len(), damaged().len() + 10);
    assert!(good.iter().all(|line| line.federated.is_some()));
    let too_large = "could not be shown: it is larger than 64 KB.";
    let unreadable = "could not be shown: it cannot be read.";
    for (nth, line) in lines.iter().enumerate() {
        let end = if nth < 2 { too_large } else { unreadable };
        let start = "A message from 2026-12-10 09:30 UTC ";
        assert_eq!(line.body, format!("{start}{end}"));
        assert_eq!(line.author_kind, RoomParticipantKind::System);
    }
    assert!(!messages.iter().any(|line| line.body.contains("launch")));
    assert_eq!(messages.last().unwrap().body, "the end");
    // No new connection means that there was no wait.
    assert_eq!(relay.connections.load(Ordering::Acquire), 1);
    assert!(studio.reasons().is_empty());
    studio.end().await;
}

/// Connects to a relay that has `log` and ends each connection behind `cut` bytes,
/// sees that the room keeps its place, puts the relay right and expects all three
/// messages.
async fn nothing_is_skipped(what: &str, reason: &str, log: Log, cut: Option<usize>) {
    let relay = Relay::new(log);
    *relay.cut.lock().unwrap() = cut;
    let studio = Studio::connect(&relay).await;
    studio
        .until(what, |studio| studio.reasons() == [reason])
        .await;
    let before = studio.bodies();
    assert!(
        before.is_empty() || before == ["good 1"],
        "{what}: {before:?}"
    );
    assert!(studio.position() <= Some(10), "{what}");

    *relay.log.lock().unwrap() = [1, 2, 3]
        .map(|n| message(n * 10, &format!("good {n}")))
        .to_vec();
    *relay.cut.lock().unwrap() = None;
    // Whoever sends something ends the wait.
    studio.supervisor.wake_sender(&studio.key).await;
    studio
        .until(what, |studio| studio.position() == Some(30))
        .await;
    assert_eq!(studio.bodies(), ["good 1", "good 2", "good 3"], "{what}");
    studio
        .until(what, |studio| studio.reasons().is_empty())
        .await;
    studio.end().await;
}

#[tokio::test]
async fn what_is_not_a_message_of_this_room_moves_nothing() {
    let mut other_room = row(500, "for another room");
    other_room["correlation_id"] = json!("other");
    let mut large_and_other = other_room.clone();
    large_and_other["payload"]["body"] = json!("x".repeat(70 * 1024));
    let two_numbers = row(20, "good 2").to_string();
    for (what, wrong) in [
        ("another room's message", other_room.to_string()),
        ("its large message", large_and_other.to_string()),
        ("two numbers", two_numbers),
        ("no row at all", "<html>502</html>".to_owned()),
    ] {
        let log = vec![message(10, "good 1"), event(500, wrong.as_bytes())];
        nothing_is_skipped(what, "unexpected_event", log, None).await;
    }
    for (what, wrong) in [
        ("an unknown event", b"event: news\ndata: {}\n\n".to_vec()),
        ("no data", b"event: room_event\nid: 500\n\n".to_vec()),
        ("a number that goes back", message(9, "from before").1),
    ] {
        let log = vec![message(10, "good 1"), (500, wrong)];
        nothing_is_skipped(what, "unexpected_event", log, None).await;
    }
}

#[tokio::test]
async fn a_connection_that_ends_inside_a_message_skips_nothing() {
    let first = message(10, "good 1");
    let start = first.1.len();
    let small = vec![first.clone(), message(20, "good 2")];
    let large = vec![first, message(20, &"x".repeat(70 * 1024))];
    for (log, cut) in [
        (small.clone(), 40),
        (small, start + 100),
        (large.clone(), start + 100),
        (large, start + 69 * 1024),
    ] {
        let what = format!("a connection that ends at {cut}");
        nothing_is_skipped(&what, "relay_unreachable", log, Some(cut)).await;
    }
}

#[tokio::test]
async fn a_failed_roster_skips_nothing() {
    let answers = [
        (StatusCode::INTERNAL_SERVER_ERROR, String::new()),
        (StatusCode::TOO_MANY_REQUESTS, String::new()),
        (StatusCode::OK, "<html>".to_owned()),
        (StatusCode::OK, json!({"members": [{}]}).to_string()),
        (StatusCode::OK, " ".repeat(BODY_LIMIT + 1)),
    ];
    for answer in answers {
        // The first roster of the connection is good. The one that the message of
        // an unknown author asks for is not.
        let relay = Relay::new(vec![]);
        let studio = Studio::connect(&relay).await;
        studio.until("live", Studio::is_live).await;
        let what = format!("{answer:?}").chars().take(60).collect::<String>();
        let credential = RoomCredential {
            room_id: studio.key.clone(),
            bearer_token: "bearer".into(),
            local_human_member_id: LOCAL_HUMAN.into(),
        };
        let data = row(10, "good 1").to_string();
        let ingest = || async {
            let mut events = Events::new(tokio_stream::iter([Ok::<_, Infallible>(
                event(10, data.as_bytes()).1,
            )]));
            let row = events.next().await.unwrap().row(&studio.key).unwrap();
            let inner = &studio.supervisor.inner;
            let client = inner.client.as_ref().unwrap();
            ingest_row(inner, client, &credential, row, &HashSet::new()).await
        };

        *relay.members.lock().unwrap() = answer;
        assert_eq!(ingest().await, Err(BridgeError::Roster), "{what}");
        assert!(studio.bodies().is_empty(), "{what}");
        assert_eq!(studio.position(), None, "{what}");

        *relay.members.lock().unwrap() = members();
        assert_eq!(ingest().await, Ok(IngestDisposition::Committed));
        assert_eq!(studio.bodies(), ["good 1"]);
        studio.end().await;
    }
}

#[tokio::test]
async fn a_database_that_fails_skips_nothing_and_does_not_end_the_room() {
    for (what, fail, heal) in [
        (
            "a message that cannot be saved",
            "CREATE TRIGGER fail BEFORE INSERT ON messages
             BEGIN SELECT RAISE(ABORT, 'locked'); END;",
            "DROP TRIGGER fail;",
        ),
        (
            "a credential that cannot be read",
            "ALTER TABLE room_federation RENAME TO gone;",
            "ALTER TABLE gone RENAME TO room_federation;",
        ),
    ] {
        let relay = Relay::new(vec![]);
        let studio = Studio::connect(&relay).await;
        studio.until("live", Studio::is_live).await;
        studio.sql(fail);
        *relay.log.lock().unwrap() = vec![
            message(10, "good 1"),
            message(20, &"x".repeat(70 * 1024)),
            message(30, "good 2"),
        ];
        studio.supervisor.stop_room(&studio.key).await;
        studio.supervisor.start_room(studio.key.clone()).await;
        studio
            .until(what, |studio| studio.reasons() == ["local_database"])
            .await;
        assert!(studio.bodies().is_empty(), "{what}");

        studio.sql(heal);
        studio.supervisor.wake_sender(&studio.key).await;
        studio
            .until(what, |studio| studio.position() == Some(30))
            .await;
        let bodies = studio.bodies();
        assert_eq!(bodies.len(), 3, "{what}");
        assert_eq!((&bodies[0][..], &bodies[2][..]), ("good 1", "good 2"));
        studio.end().await;
    }
}

/// The relay takes no message from here for now. The room still receives.
#[tokio::test]
async fn a_message_that_cannot_be_sent_does_not_end_the_connection() {
    let relay = Relay::new(vec![message(10, "good 1")]);
    let studio = Studio::connect(&relay).await;
    studio.until("live", Studio::is_live).await;
    studio
        .rooms
        .write(|store| {
            let body = json!({"body": "hello"});
            store.allocate_outbox_pending(&studio.key, LOCAL_HUMAN, "mine", "message", body, vec![])
        })
        .unwrap();

    for tries in 1..=3 {
        studio.supervisor.wake_sender(&studio.key).await;
        studio
            .until("a try", |_| relay.posts.load(Ordering::Acquire) >= tries)
            .await;
    }

    assert_eq!(relay.connections.load(Ordering::Acquire), 1);
    assert!(studio.is_live());
    assert!(studio.reasons().is_empty());
    let waiting = studio.rooms.read(|store| store.pending_outbox(&studio.key));
    assert_eq!(waiting.unwrap().len(), 1);
    studio.end().await;
}

/// Closing a room ends its connection, and the next start does not bring it back.
#[tokio::test]
async fn a_closed_room_is_left_alone() {
    let relay = Relay::new(vec![]);
    let studio = Studio::offline(&relay).await;
    studio
        .rooms
        .write(|store| store.close(&studio.key))
        .unwrap();
    let no_relay =
        FederationSupervisor::test_disabled(studio.rooms.clone(), CancellationToken::new());

    for supervisor in [&studio.supervisor, &no_relay] {
        supervisor.startup().await;
        assert!(supervisor.inner.slots.lock().await.is_empty());
        assert!(supervisor.rooms_behind().is_empty());
    }

    // Closed just before its connection starts.
    studio.supervisor.start_room(studio.key.clone()).await;
    let slot = studio.supervisor.slot_for(&studio.key).await;
    let running = slot.state.lock().await.take().unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(60), running.join).await;
    ended.expect("the task of a closed room ends").unwrap();
    assert_eq!(relay.connections.load(Ordering::Acquire), 0);
    assert!(studio.supervisor.rooms_behind().is_empty());
    studio.end().await;
}

/// The database is locked while Ocean starts. The room is behind until it answers
/// again, and not until the next start.
#[tokio::test]
async fn a_database_that_fails_at_the_start_does_not_leave_a_room_out() {
    for (what, fail, heal) in [
        (
            "a state that cannot be read",
            "ALTER TABLE room_access RENAME TO gone;",
            "ALTER TABLE gone RENAME TO room_access;",
        ),
        (
            "a state that cannot be saved",
            "CREATE TRIGGER fail BEFORE UPDATE ON room_access
             BEGIN SELECT RAISE(ABORT, 'locked'); END;",
            "DROP TRIGGER fail;",
        ),
    ] {
        let relay = Relay::new(vec![message(10, "good 1")]);
        let studio = Studio::offline(&relay).await;
        studio.sql(fail);
        studio.supervisor.startup().await;
        studio
            .until(what, |studio| studio.reasons() == ["local_database"])
            .await;

        studio.sql(heal);
        studio.supervisor.wake_sender(&studio.key).await;
        studio.until(what, Studio::is_live).await;
        assert_eq!(studio.bodies(), ["good 1"], "{what}");
        assert!(studio.reasons().is_empty(), "{what}");
        studio.end().await;
    }
}
