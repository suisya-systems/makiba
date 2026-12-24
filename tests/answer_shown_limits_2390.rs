//! Issue 2390, beside tests/answer_shown_version_2390.rs: the edges of `makiba answer --shown` that
//! docs/screen-model-fields.md states. An answered entry that takes a further answer compares the
//! version too, and a refusal leaves the earlier answer and its message as they were; a merge
//! refuses a yes as denied whatever version is named, and an open entry that takes no explain
//! refuses one as a conflict; a prompt's version is compared after its screen was read; and the
//! head of a language check question's pull request is read from makibad's record when the answer
//! comes, not a part of the version.
//!
//! The door runs in process on a fresh state.db.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, EventStream, LaunchSpec, State, Status,
    Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ANSWER_VERSION_NOT_OPEN, DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const OTHER: &str = "0000000000000000";

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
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
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
        }
    }

    fn secretary(&self, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
    }

    /// `question` of the task, put to the person; its id.
    fn asked(&self, question: &str) -> i64 {
        let id = self.secretary(json!({"action": "add", "task": "t9", "question": question,
            "background": "B.", "if_yes": "It is done.", "if_no": "It is left.",
            "recommend": "yes", "why": "W."}))["id"]
            .as_i64()
            .unwrap();
        self.secretary(json!({"action": "escalate", "id": id}));
        id
    }

    fn answer(&self, id: i64, answer: &str, shown: &str) -> Result<Value, DoorError> {
        let args = json!({"id": id, "answer": answer, "shown": shown});
        self.door
            .handle(Some(&self.person), "answer", args, None, false)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// The version the status read gives the entry, which is open or escalated.
    fn version(&self, id: i64) -> String {
        let status = makiba::status_local::read(&self.db).unwrap();
        let entries = status["pending"].as_array().unwrap();
        let entry = entries.iter().find(|p| p["id"] == id);
        let entry = entry.unwrap_or_else(|| panic!("no entry {id} in {status}"));
        entry["version"].as_str().unwrap().to_string()
    }

    /// The entry's row and every message with the state of its delivery.
    fn kept(&self, id: i64) -> Vec<String> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT status || '|' || coalesce(answer, '') || '|' || context_json
                 FROM pending WHERE id = ?1
                 UNION ALL
                 SELECT m.id || '|' || m.recipient || '|' || m.body || '|' ||
                        coalesce(d.status, '') || '|' || coalesce(d.attempt, '')
                 FROM messages m LEFT JOIN event_deliveries d
                   ON d.source_event_id = m.event_id AND d.recipient = m.recipient",
            )
            .unwrap();
        st.query_map([id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn answered(&self, id: i64) -> (String, String) {
        self.conn()
            .query_row(
                "SELECT status, answer FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// `first` is given at the open version; `then` at another version changes nothing, and at the
    /// open one it is taken.
    fn answered_twice(&self, id: i64, first: &str, then: &str) {
        let v = self.version(id);
        self.answer(id, first, &v).unwrap();
        let before = self.kept(id);
        assert!(before.len() > 1, "the first answer has its message");
        let e = self
            .answer(id, then, OTHER)
            .expect_err("another version than the entry's");
        assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
        assert!(e.message.starts_with(ANSWER_VERSION_NOT_OPEN), "{e:?}");
        assert_eq!(self.kept(id), before);
        self.answer(id, then, &v).unwrap();
        assert_eq!(self.answered(id), ("answered".into(), then.into()));
    }
}

#[test]
fn a_change_of_the_persons_own_answer_compares_the_version() {
    let org = Org::new();
    let id = org.asked("Rename the setting?");
    org.answered_twice(id, "yes", "no");
}

#[test]
fn a_yes_after_a_no_to_a_step_auto_mode_refused_compares_the_version() {
    let org = Org::new();
    let id = org.asked("Let the worker run the step?");
    org.conn()
        .execute(
            "UPDATE pending SET context_json = json_set(context_json, '$.stop_line', 'auto_mode')
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    org.answered_twice(id, "no", "yes");
}

#[test]
fn a_merge_refuses_a_yes_as_denied_whatever_version_is_named_open_or_closed() {
    let org = Org::new();
    let c = org.conn();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (1, 'merge', 'Merge o/p#7?', '{\"repo\": \"o/p\", \"pr\": 7}', 'escalated')",
        [],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    for status in ["escalated", "withdrawn"] {
        c.execute(
            "UPDATE pending SET status = ?2 WHERE id = ?1",
            rusqlite::params![id, status],
        )
        .unwrap();
        let e = org.answer(id, "yes", OTHER).expect_err("a merge");
        assert_eq!(e.kind, ErrorKind::Denied, "{status}: {e:?}");
    }
}

#[test]
fn an_entry_that_takes_no_explain_refuses_it_as_a_conflict_though_it_is_open() {
    let org = Org::new();
    // Added, not yet put to the person.
    let with_secretary = org.secretary(json!({"action": "add", "task": "t9",
        "question": "Rename the setting?", "background": "B.", "if_yes": "It is done.",
        "if_no": "It is left.", "recommend": "yes", "why": "W."}))["id"]
        .as_i64()
        .unwrap();
    let c = org.conn();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum, status)
         VALUES (1, 'prompt', 'w-t9 asks for permission', 'x', 'y', 'escalated')",
        [],
    )
    .unwrap();
    for id in [with_secretary, c.last_insert_rowid()] {
        let e = org
            .answer(id, "explain", &org.version(id))
            .expect_err("takes no explain");
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains("takes no explain"), "{e:?}");
    }
}

/// A merge entry shows the reading of the gate event it names, so another event is another version;
/// what a hand merge waited for is shown as it stands now, so it is not a part of it.
#[test]
fn a_new_gate_reading_changes_a_merges_version_and_a_stored_landing_order_does_not() {
    let org = Org::new();
    let c = org.conn();
    let gate = |verdict: &str| {
        c.execute(
            "INSERT INTO events (kind, payload_json)
             VALUES ('acceptance_gate', json_object('verdict', ?1))",
            [verdict],
        )
        .unwrap();
        c.last_insert_rowid()
    };
    let (first, second) = (gate("ask"), gate("pass"));
    c.execute(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES (1, 'merge', 'Merge o/p#7?', ?1, 'escalated')",
        [json!({"repo": "o/p", "pr": 7, "reason": "R.", "gate_event": first}).to_string()],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let set = |path: &str, value: Value| {
        c.execute(
            "UPDATE pending SET context_json = json_set(context_json, ?2, json(?3)) WHERE id = ?1",
            rusqlite::params![id, path, value.to_string()],
        )
        .unwrap();
    };
    let old = org.version(id);
    set("$.after_prs", json!([8]));
    assert_eq!(org.version(id), old);
    set("$.gate_event", json!(second));
    let now = org.version(id);
    assert_ne!(now, old);
    let e = org
        .answer(id, "explain", &old)
        .expect_err("another reading of the gate");
    assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
    assert!(e.message.starts_with(ANSWER_VERSION_NOT_OPEN), "{e:?}");
    org.answer(id, "explain", &now).unwrap();
}

#[test]
fn a_shown_with_no_value_is_refused_by_the_command_line_itself() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["answer", "7", "yes", "--shown"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.starts_with("error: "), "{said}");
}

/// A base whose one terminal is `t9`'s worker, blocked on the prompt of `SCREEN`. While its screen
/// is read, the entry gets another background; it counts the keys pressed.
struct ChangedInTheRead {
    stub: Stub,
    db: PathBuf,
    pressed: Arc<AtomicUsize>,
}

const SCREEN: [&str; 5] = [
    "Bash command",
    "  rm build.log",
    "Do you want to proceed?",
    "> 1. Yes",
    "  2. No",
];

fn terminal() -> Terminal {
    Terminal {
        id: TerminalRef("term-1".into()),
        name: "w-t9".into(),
        tags: BTreeMap::from([
            ("makiba.spawn".to_string(), "s1".to_string()),
            ("makiba.org".to_string(), "/org".to_string()),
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

impl Base for ChangedInTheRead {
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
        let changed = Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE pending SET context_json = json_set(context_json, '$.background', 'New.')
                 WHERE kind = 'prompt'",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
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

/// The version is compared after the terminal was read, in the transaction that reserves the key.
#[test]
fn a_prompt_entry_that_changes_while_the_screen_is_read_gets_no_key() {
    let mut org = Org::new();
    let pressed = Arc::new(AtomicUsize::new(0));
    let base = ChangedInTheRead {
        stub: Stub::new(),
        db: org.db.clone(),
        pressed: pressed.clone(),
    };
    org.door = Door::new(
        StateWriter::open(&org.db).unwrap(),
        Arc::new(base),
        "claude_code".into(),
    );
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
    let v = org.version(id);
    let e = org.answer(id, "yes", &v).expect_err("changed in the read");
    assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
    assert!(e.message.starts_with(ANSWER_VERSION_NOT_OPEN), "{e:?}");
    assert_eq!(pressed.load(Ordering::SeqCst), 0);
    // The version it has now is taken: the same change in the read again changes nothing.
    org.answer(id, "yes", &org.version(id)).unwrap();
    assert_eq!(pressed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_language_check_yes_with_no_head_on_record_is_taken_and_writes_no_pass() {
    let org = Org::new();
    let id = org
        .asked("Approve the change to the language check of o/p#7: tools/language-allowlist.txt");
    org.answer(id, "yes", &org.version(id)).unwrap();
    assert_eq!(org.answered(id), ("answered".into(), "yes".into()));
    let passes: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'stop_passed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(passes, 0);
}

/// The pass names the newest head on record, so a push makibad has not recorded is not in it.
#[test]
fn a_push_keeps_the_version_of_a_language_check_question_and_its_yes_is_for_the_recorded_head() {
    let org = Org::new();
    let head = |kind: &str, oid: &str| {
        StateWriter::open(&org.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&json!({"repo": "o/p", "pr": 7, "head_oid": oid})),
                run_task_id: Some("t9"),
                ..Default::default()
            })
            .unwrap();
    };
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    head("pr_opened", &old);
    let id = org
        .asked("Approve the change to the language check of o/p#7: tools/language-allowlist.txt");
    let v = org.version(id);
    head("fix_pushed", &new);
    assert_eq!(org.version(id), v);
    org.answer(id, "yes", &v).unwrap();
    let passed: String = org
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.case.head') FROM events
             WHERE kind = 'stop_passed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(passed, new);
}
