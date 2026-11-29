//! Issue 630: a typed send whose request never reached the base is sent again, not left pending.
//!
//! The same rule as the prompt answer's key (Issue 578, `key_may_have_gone`): a `Base::send` that
//! failed before anything was written to the base (`connect`, `socket`, `organization`, or a
//! refusal the base answered) typed nothing, so nothing stays stored and the sender sends again;
//! only a request written with no reply read is "outcome unknown", stored `pending` and never
//! sent again.
//!
//! The door's lookups go to the in-process stand-in `Stub`. Its `send` goes to the real client of
//! the base (`connect_as`), so the errors are the client's own:
//! - refused: no core at the socket's path (the base is down), so `connect` fails; once the base
//!   is back, `send` goes to the stub, which types the text on its terminal;
//! - dropped: a stand-in core on a Unix socket that reads the request, keeps its text and closes
//!   with no reply, so the client reads the end of the stream (`closed`).

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, State, Terminal, TerminalRef,
    connect_as,
};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const ORG: &str = "/org";
const TEXT: &str = "typed-630: go on with the second part";
const TIMEOUT: Duration = Duration::from_secs(5);

/// The records of a run `t` at work with its verified launch `s1`; the stub holds that launch's
/// one terminal, alive and idle. Returns the folder, the database, the stub and the secretary's
/// key.
fn org() -> (tempfile::TempDir, PathBuf, Arc<Stub>, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');",
        )
        .unwrap();
    issue_key(&w, Role::Worker, "w-t", Some(1), Some("s1")).unwrap();
    let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let stub = Arc::new(Stub::new());
    let t = stub
        .launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: "w-t".into(),
            tags: BTreeMap::from([
                ("makiba.spawn".to_string(), "s1".to_string()),
                ("makiba.org".to_string(), ORG.to_string()),
                ("makiba.task_id".to_string(), "t".to_string()),
                ("makiba.role".to_string(), "worker".to_string()),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    stub.set_state(&t, State::Idle);
    (dir, db, stub, key)
}

/// The stub for every call but `send`, which goes to the base's client on a socket until `back`
/// is set, and to the stub after.
struct Split {
    stub: Arc<Stub>,
    send: Box<dyn Base>,
    back: Arc<AtomicBool>,
}

impl Base for Split {
    fn name(&self) -> &'static str {
        self.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        if self.back.load(Ordering::SeqCst) {
            return self.stub.send(t, text, only_if_idle);
        }
        self.send.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

/// A stand-in core at `socket`: it reads each request, keeps the text of each `terminal.send`
/// and closes with no reply.
fn dropping_core(socket: &Path) -> Arc<Mutex<Vec<String>>> {
    let listener = UnixListener::bind(socket).unwrap();
    let texts: Arc<Mutex<Vec<String>>> = Arc::default();
    let kept = texts.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            let r: Value = serde_json::from_str(&line).unwrap();
            if r["method"] == "terminal.send" {
                let text = r["params"]["text"].as_str().unwrap_or_default();
                kept.lock().unwrap().push(text.to_string());
            }
            // Dropped here: with no reply written, the client reads the end of the stream.
        }
    });
    texts
}

fn door(db: &Path, stub: &Arc<Stub>, socket: &Path, back: &Arc<AtomicBool>) -> Door {
    let base = Split {
        stub: stub.clone(),
        send: connect_as(socket, TIMEOUT, ORG),
        back: back.clone(),
    };
    Door::new(
        StateWriter::open(db).unwrap(),
        Arc::new(base),
        "fake".into(),
    )
}

/// The secretary's `send` of `TEXT` to `w-t`, typed.
fn send_typed(door: &Door, key: &str) -> Response {
    door.handle(
        Some(key),
        "send",
        json!({"to": "w-t", "text": TEXT, "typed": true}),
        None,
        true,
    )
}

/// Every message to `w-t`: its id and its delivery status.
fn messages(db: &Path) -> Vec<(i64, String)> {
    let w = StateWriter::open(db).unwrap();
    let mut st = w
        .conn()
        .prepare(
            "SELECT m.id, d.status FROM messages m
             JOIN event_deliveries d ON d.source_event_id = m.event_id AND d.recipient = m.recipient
             WHERE m.recipient = 'w-t' ORDER BY m.id",
        )
        .unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn a_typed_send_refused_at_connect_is_sent_once_the_base_is_back() {
    let (dir, db, stub, key) = org();
    let socket = dir.path().join("base.sock");
    let back = Arc::new(AtomicBool::new(false));
    let door = door(&db, &stub, &socket, &back);

    let first = send_typed(&door, &key);
    let e = first.expect_err("nothing listens: the send fails");
    assert!(
        !e.message.contains("not known"),
        "a request that never reached the base is not an unknown outcome: {e:?}"
    );
    assert!(
        e.message.contains("connect"),
        "the answer names the failure: {e:?}"
    );
    assert_eq!(
        messages(&db),
        Vec::<(i64, String)>::new(),
        "nothing reached the terminal, so nothing stays stored (not a pending row never sent)"
    );

    back.store(true, Ordering::SeqCst);
    let again = send_typed(&door, &key).expect("the base is back: the send goes through");
    let id = again["id"].as_i64().expect("the answer has the message id");
    assert_eq!(
        messages(&db),
        vec![(id, "delivered".to_string())],
        "one message, delivered"
    );
    let t = &stub.list().unwrap()[0].id;
    let screen = stub.read(t, 1000).unwrap();
    let typed = screen.iter().filter(|l| l.contains(TEXT)).count();
    assert_eq!(typed, 1, "typed once: {screen:?}");
}

#[test]
fn a_typed_send_whose_reply_is_dropped_stays_pending() {
    let (dir, db, stub, key) = org();
    let socket = dir.path().join("base.sock");
    let texts = dropping_core(&socket);
    let door = door(&db, &stub, &socket, &Arc::new(AtomicBool::new(false)));

    let e = send_typed(&door, &key).expect_err("no reply: the send fails");
    assert!(
        e.message.contains("not known"),
        "a request written with no reply read may have been typed: {e:?}"
    );
    let kept = messages(&db);
    assert_eq!(kept.len(), 1, "the message stays stored: {kept:?}");
    assert_eq!(kept[0].1, "pending", "never sent again: {kept:?}");
    let texts = texts.lock().unwrap();
    assert_eq!(texts.len(), 1, "the request reached the base: {texts:?}");
    assert!(texts[0].contains(TEXT), "{texts:?}");
}
