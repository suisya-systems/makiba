//! Issue 2398, diff review round 2: the answer of a permission prompt keeps on its entry the path
//! and the control it came by, as a question's answer does; an answer whose key the base refused
//! pressed nothing and keeps nothing. An explain with a path out of form is refused.
//!
//! The base is written in this file, as in tests/prompt_reopen_pass.rs: one worker terminal of
//! task `t` (spawn `s1`) blocked on a permission prompt, which presses or refuses every key.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, Detail, EventStream, LaunchSpec, State,
    Status, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ORG: &str = "/org";
const SCREEN: [&str; 5] = [
    "Bash command",
    "  rm build.log",
    "Do you want to proceed?",
    "> 1. Yes",
    "  2. No",
];

/// A base whose one terminal is blocked on the prompt; `refuses` refuses every key.
struct Prompting {
    stub: Stub,
    refuses: bool,
}

fn terminal() -> Terminal {
    Terminal {
        id: TerminalRef("term-1".into()),
        name: "w-t".into(),
        tags: BTreeMap::from([
            ("makiba.spawn".to_string(), "s1".to_string()),
            ("makiba.org".to_string(), ORG.to_string()),
            ("makiba.task_id".to_string(), "t".to_string()),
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
        if self.refuses {
            return Err(BaseError::Finished(Detail {
                kind: "finished".into(),
                message: "the base says finished".into(),
                hint: None,
            }));
        }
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

/// Task `t` at work, its verified launch `s1` blocked on the prompt since 5 seconds ago, an open
/// entry of that prompt, and the door over `base`. Returns the folder, the database, the entry,
/// the person's key and the door.
fn org(refuses: bool) -> (tempfile::TempDir, PathBuf, i64, String, Door) {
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
    let text = SCREEN[2..].join("\n");
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
             INSERT INTO events (kind, run_id, occurred_at, payload_json)
             VALUES ('terminal_status', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 seconds'),
                     json_object('spawn_id', 's1', 'state', 'blocked', 'kind', 'permission'));",
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum)
             VALUES (1, 'prompt', 'w-t asks for permission', ?1, ?2)",
            rusqlite::params![text, sha256_hex(&text)],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    issue_key(&w, Role::Worker, "w-t", Some(1), Some("s1")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let base: Arc<dyn Base> = Arc::new(Prompting {
        stub: Stub::new(),
        refuses,
    });
    let door = Door::new(w, base, "claude_code".into());
    (dir, db, id, person, door)
}

/// The entry's status and its kept answers.
fn entry(db: &Path, id: i64) -> (String, Value) {
    let (status, context): (String, String) = Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT status, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&context).unwrap();
    (status, context["answers"].clone())
}

#[test]
fn a_prompts_answer_keeps_its_path_and_control_on_the_entry() {
    let (_dir, db, id, person, door) = org(false);
    door.handle(
        Some(&person),
        "answer",
        json!({"id": id, "answer": "yes", "via": "screen", "control": "button:yes"}),
        None,
        true,
    )
    .unwrap();
    let (status, answers) = entry(&db, id);
    assert_eq!(status, "answered");
    let answers = answers.as_array().expect("the answer is kept");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["answer"], "yes");
    assert_eq!(answers[0]["by"], "person");
    assert_eq!(answers[0]["via"], "screen");
    assert_eq!(answers[0]["control"], "button:yes");
}

#[test]
fn an_answer_whose_key_the_base_refused_keeps_nothing() {
    let (_dir, db, id, person, door) = org(true);
    let e = door
        .handle(
            Some(&person),
            "answer",
            json!({"id": id, "answer": "yes", "via": "shell"}),
            None,
            true,
        )
        .expect_err("no key was pressed");
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    let (status, answers) = entry(&db, id);
    assert_eq!(status, "open");
    assert!(
        answers.is_null() || answers.as_array().is_some_and(Vec::is_empty),
        "{answers:?}"
    );
}

#[test]
fn an_explain_with_a_path_out_of_form_is_refused() {
    let (_dir, db, _prompt, person, door) = org(false);
    // An explain is taken by a question put to the person, not by a prompt.
    let c = Connection::open(&db).unwrap();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, status)
         VALUES (1, 'question', 'Go on now?', 'escalated')",
        [],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let e = door
        .handle(
            Some(&person),
            "answer",
            json!({"id": id, "answer": "explain", "via": "pigeon"}),
            None,
            true,
        )
        .expect_err("a path makiba does not know");
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
}
