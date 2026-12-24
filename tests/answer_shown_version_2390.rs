//! Declared test of Issue 2390: `makiba answer --shown <version>` names the version of the entry the
//! person was shown (`answers.entries[].version` of the screen model). The answer is taken while
//! that is the entry's version; once the entry changed, a yes, a no and an explain are refused
//! with a reason of their own, the entry stays open and nothing follows. The version covers all
//! the words the person decides from, not the question's text alone, and not what makiba notes
//! beside them. An answer that names no version is taken as before.
//!
//! The door runs in process on a fresh state.db; the version is read as an outside reader reads
//! it, from the screen model of the status read.

use clap::Parser;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, EventStream, LaunchSpec, State, Status,
    Terminal, TerminalRef,
};
use makiba::cli::{Makiba, request};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const Q: &str = "Rename the setting before the release?";
/// The first word of the refusal's message, which a program outside makiba reads.
const TOKEN: &str = "ANSWER_VERSION_NOT_OPEN: ";
const ORG: &str = "/org";
const SCREEN: [&str; 5] = [
    "Bash command",
    "  rm build.log",
    "Do you want to proceed?",
    "> 1. Yes",
    "  2. No",
];

/// A base whose one terminal is task `t9`'s worker, blocked on the prompt of `SCREEN`; it counts
/// the keys pressed there.
struct Prompting {
    stub: Stub,
    pressed: Arc<AtomicUsize>,
}

fn terminal() -> Terminal {
    Terminal {
        id: TerminalRef("term-1".into()),
        name: "w-t9".into(),
        tags: BTreeMap::from([
            ("makiba.spawn".to_string(), "s1".to_string()),
            ("makiba.org".to_string(), ORG.to_string()),
            ("makiba.task_id".to_string(), "t9".to_string()),
            ("makiba.role".to_string(), "worker".to_string()),
        ]),
        status: Some(Status {
            state: State::Blocked,
            kind: Some(BlockKind::Permission),
            msg: None,
        }),
        turn: Some(1),
        alive: true,
        replaced: false,
        exit_code: None,
    }
}

impl Base for Prompting {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        Ok(vec![terminal()])
    }
    fn get(&self, _t: &TerminalRef) -> Result<Terminal, BaseError> {
        Ok(terminal())
    }
    fn read(&self, _t: &TerminalRef, _lines: usize) -> Result<Vec<String>, BaseError> {
        Ok(SCREEN.iter().map(|l| l.to_string()).collect())
    }
    fn keys(&self, _t: &TerminalRef, _keys: &[&str]) -> Result<(), BaseError> {
        self.pressed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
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

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    pressed: Arc<AtomicUsize>,
}

fn plain(yes: &str) -> Value {
    json!({"question": "Give the setting its new name now?", "if_yes": yes,
           "if_no": "It keeps its name.", "recommend": "Yes.", "why": "The old name misleads."})
}

impl Org {
    /// Project `p` with the task `t9` at work.
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t9",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let pressed = Arc::new(AtomicUsize::new(0));
        let base = Prompting {
            stub: Stub::new(),
            pressed: pressed.clone(),
        };
        let door = Door::new(w, Arc::new(base), "claude_code".into());
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
            pressed,
        }
    }

    fn secretary(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
    }

    /// The question `Q`, asked with the plain words `plain(yes)`: a new entry, or the words of the
    /// one that is put to the person already.
    fn ask(&self, yes: &str) -> i64 {
        self.secretary(
            "pending",
            json!({"action": "add", "task": "t9", "question": Q,
                   "background": "Two tools read the setting.", "if_yes": "It is renamed.",
                   "if_no": "It keeps its name.", "recommend": "Yes.",
                   "why": "The name misleads.", "plain": plain(yes)}),
        )["id"]
            .as_i64()
            .unwrap()
    }

    /// `ask`, put to the person.
    fn asked(&self) -> i64 {
        let id = self.ask("It is renamed today.");
        self.secretary("pending", json!({"action": "escalate", "id": id}));
        id
    }

    /// The version the screen model gives the entry.
    fn version(&self, id: i64) -> String {
        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new("en"));
        let entry = model["answers"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("no entry {id} in {model}"))
            .clone();
        entry["version"].as_str().unwrap().to_string()
    }

    fn answer(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), "answer", args, None, false)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn status(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answer FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }
}

/// The refusal of an answer whose version is not the open one.
fn assert_not_open(r: Result<Value, DoorError>, what: &str) {
    let e = r.expect_err(what);
    assert_eq!(e.kind, ErrorKind::Stale, "{what}: {e:?}");
    assert!(e.message.starts_with(TOKEN), "{what}: {e:?}");
}

#[test]
fn an_answer_with_the_open_version_is_taken() {
    for answer in ["yes", "no"] {
        let org = Org::new();
        let id = org.asked();
        let v = org.version(id);
        let r = org.answer(json!({"id": id, "answer": answer, "shown": v}));
        assert_eq!(r.unwrap()["status"], "answered");
        assert_eq!(org.status(id), ("answered".into(), Some(answer.into())));
    }
}

#[test]
fn an_older_version_is_refused_and_the_entry_stays_open() {
    let org = Org::new();
    let id = org.asked();
    let old = org.version(id);
    // The question keeps its text; what yes leads to is said anew.
    assert_eq!(org.ask("It is renamed after the release."), id);
    let now = org.version(id);
    assert_ne!(old, now, "the words the person decides from changed");
    let messages = org.count("SELECT count(*) FROM messages");
    for answer in ["yes", "no", "explain"] {
        let r = org.answer(json!({"id": id, "answer": answer, "shown": old}));
        assert_not_open(r, answer);
    }
    assert_eq!(org.status(id), ("escalated".into(), None));
    assert_eq!(org.count("SELECT count(*) FROM messages"), messages);
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'pending_explain_asked'"),
        0
    );
    // The version it has now is taken: an explain, which changes no version, then the yes.
    let r = org.answer(json!({"id": id, "answer": "explain", "shown": now}));
    assert_eq!(r.unwrap()["status"], "explain_asked");
    assert_eq!(org.version(id), now);
    let r = org.answer(json!({"id": id, "answer": "yes", "shown": now}));
    assert_eq!(r.unwrap()["status"], "answered");
}

#[test]
fn a_closed_entry_says_so_whatever_version_is_named() {
    let org = Org::new();
    let id = org.asked();
    let v = org.version(id);
    org.secretary("pending", json!({"action": "withdraw", "id": id}));
    for shown in [v.as_str(), "0000000000000000"] {
        let e = org
            .answer(json!({"id": id, "answer": "yes", "shown": shown}))
            .expect_err("the entry is withdrawn");
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(!e.message.contains(TOKEN.trim_end()), "{e:?}");
    }
}

#[test]
fn an_answer_without_a_version_is_taken_and_one_out_of_form_is_not() {
    let org = Org::new();
    let id = org.asked();
    let v = org.version(id);
    for bad in [
        json!({"id": id, "answer": "yes", "shown": null}),
        json!({"id": id, "answer": "yes", "shown": ""}),
        json!({"id": id, "answer": "explain", "shown": 7}),
        // Typed text reaches the terminal before the answer is recorded.
        json!({"id": id, "answer": "yes", "shown": v, "typed": true}),
    ] {
        let e = org.answer(bad.clone()).expect_err("out of form");
        assert_eq!(e.kind, ErrorKind::Usage, "{bad}: {e:?}");
    }
    assert_eq!(org.status(id), ("escalated".into(), None));
    org.ask("It is renamed after the release.");
    let r = org.answer(json!({"id": id, "answer": "yes"}));
    assert_eq!(r.unwrap()["status"], "answered");
}

#[test]
fn what_makiba_notes_beside_the_question_keeps_the_version() {
    let org = Org::new();
    let id = org.asked();
    let v = org.version(id);
    org.conn()
        .execute(
            "UPDATE pending SET context_json = json_set(context_json,
               '$.owner', json('true'), '$.lines_at', '2026-12-24T00:00:00.000Z') WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(org.version(id), v);
    // What a yes grants is not such a note.
    org.conn()
        .execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.review_rounds', 5)
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_ne!(org.version(id), v);
}

/// The version is of the stored entry: what must land before a pull request the person merges by
/// hand is read live beside it, and does not change it.
#[test]
fn a_hand_merges_landing_order_keeps_the_version_and_its_reading_does_not() {
    let org = Org::new();
    let c = org.conn();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (1, 'merge', 'Merge o/p#7 by hand?', ?1, 'escalated')",
        [
            json!({"hand": true, "repo": "o/p", "pr": 7, "head": "a".repeat(40),
                   "cause": "told", "reason": "It changes the gate."})
            .to_string(),
        ],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let read = || {
        let status = makiba::status_local::read(&org.db).unwrap();
        let entry = status["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned();
        entry.unwrap_or_else(|| panic!("no entry {id} in {status}"))
    };
    let before = read();
    assert!(before["version"].is_string(), "{before}");
    assert!(before["merge"]["after"].is_null(), "{before}");
    c.execute(
        "INSERT INTO events (kind, payload_json) VALUES ('merge_order_set', ?1)",
        [
            json!({"repo": "o/p", "pr": 7, "after": "pr", "number": 50, "by": "person"})
                .to_string(),
        ],
    )
    .unwrap();
    let ordered = read();
    assert_eq!(ordered["merge"]["after"][0]["number"], 50, "{ordered}");
    assert_eq!(ordered["version"], before["version"]);
    // The entry's own reading is part of it, as an explain shows.
    c.execute(
        "UPDATE pending SET context_json = json_set(context_json, '$.reason', 'Another one.')
         WHERE id = ?1",
        [id],
    )
    .unwrap();
    let now = read()["version"].clone();
    assert_ne!(now, before["version"]);
    let explain = |v: &Value| org.answer(json!({"id": id, "answer": "explain", "shown": v}));
    assert_not_open(explain(&before["version"]), "a hand merge");
    assert_eq!(explain(&now).unwrap()["status"], "explain_asked");
}

#[test]
fn a_permission_prompt_is_answered_only_at_its_open_version() {
    let org = Org::new();
    let text = SCREEN[2..].join("\n");
    let c = org.conn();
    c.execute_batch(
        "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
         VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
         INSERT INTO events (kind, run_id, occurred_at, payload_json)
         VALUES ('terminal_status', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 seconds'),
                 json_object('spawn_id', 's1', 'state', 'blocked', 'kind', 'permission'));",
    )
    .unwrap();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum, status)
         VALUES (1, 'prompt', 'w-t9 asks for permission' || char(10) || ?1, ?1, ?2, 'escalated')",
        rusqlite::params![text, sha256_hex(&text)],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let r = org.answer(json!({"id": id, "answer": "yes", "shown": "0000000000000000"}));
    assert_not_open(r, "a prompt");
    assert_eq!(org.pressed.load(Ordering::SeqCst), 0, "no key is pressed");
    assert_eq!(org.status(id), ("escalated".into(), None));
    let r = org.answer(json!({"id": id, "answer": "yes", "shown": org.version(id)}));
    assert_eq!(r.unwrap()["status"], "answered");
    assert_eq!(org.pressed.load(Ordering::SeqCst), 1);
}

#[test]
fn the_shell_line_sends_the_version_only_when_it_names_one() {
    let sent = |args: &[&str]| {
        let line = std::iter::once("makiba").chain(args.iter().copied());
        let m = Makiba::try_parse_from(line).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        request(m.verb).unwrap()
    };
    let (verb, args) = sent(&["answer", "7", "yes"]);
    assert_eq!((verb, args.get("shown")), ("answer", None));
    let (_, args) = sent(&["answer", "7", "explain", "--shown", "0123456789abcdef"]);
    assert_eq!(args["shown"], "0123456789abcdef");
}
