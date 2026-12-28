//! Issue 1201: acts the operator enters on the person's behalf are recorded apart from the
//! person's own.
//!
//! The operator is an outside agent that types the person's verbs. It has a key of its own, the
//! operator key (`$MAKIBA_OPERATOR_KEY`, an `agents` row `agent_id = 'operator'`, role `person`),
//! and the person's command sends it instead of the person key when `MAKIBA_ACTOR=operator` is
//! set. The door records the operator's acts as `operator`, lets it do only the acts the owner
//! allowed (answer, range pause/end/skip/propose, merge hold/lift, the reads), and refuses the
//! rest, and its answer to an entry the secretary marked as the owner's (`pending add`, `owner`).
//!
//! The real `makiba` binary runs against a `Door` served in this process on the test transport
//! (`MAKIBA_TEST_TRANSPORT=tcp`, as tests/merge_hold_cli.rs does), with run `t1` dispatched
//! design-first.
//!
//! 1. The operator answers a question: `answered_by = 'operator'`, the command is the operator's,
//!    and the secretary's notice says the operator answered.
//! 2. The person answers another: `answered_by = 'person'`.
//! 3. The operator answers the task's design entry: recorded `operator`, and the design counts as
//!    approved (the marker the worker's commit hook reads, `Prepare::design_markers`).
//! 4. The operator resumes a paused range: refused `denied`, recorded as the operator's refused
//!    command, and the range stays paused.
//! 5. The operator answers an entry the secretary added with `owner`: refused `denied`, the entry
//!    stays open.
//! 6. `MAKIBA_ACTOR=operator` with no operator key file: refused as usage, and nothing reaches the
//!    door (never sent with the person key).
//! 7. `MAKIBA_ACTOR=operator makiba approval-key`: a local verb of the person's, refused by the
//!    command itself (not `down`, which run before the fix could stop an organization).

use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{DESIGN_WAIT, Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// One `state.db` with run `t1` (dispatched design-first), a paused range, the door served on
/// the test transport, and the secretary's, the person's and the operator's keys.
struct Case {
    door: Arc<Door>,
    tmp: tempfile::TempDir,
    db: PathBuf,
    door_path: PathBuf,
    secretary: String,
    person_key: PathBuf,
    operator_key: PathBuf,
    range: i64,
}

impl Case {
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES ('p', 'p')",
                [],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "delegate_sent",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "t1", "design_first": true})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status)
                 VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[1]', 1, 1, 'h',
                         'secretary', 'paused')",
                [],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        // The operator's row as `makiba approval-key --operator` writes it.
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let keys = tmp.path().join("config");
        std::fs::create_dir_all(&keys).unwrap();
        let person_key = keys.join("person.key");
        std::fs::write(&person_key, format!("{person}\n")).unwrap();
        let operator_key = keys.join("operator.key");
        std::fs::write(&operator_key, format!("{operator}\n")).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let door_path = serve(tmp.path(), door.clone());
        Case {
            door,
            tmp,
            db,
            door_path,
            secretary,
            person_key,
            operator_key,
            range,
        }
    }

    /// The `makiba` binary in the person's shell; `operator`: with `MAKIBA_ACTOR=operator`.
    fn makiba(&self, operator: bool, args: &[&str]) -> Output {
        let mut c = Command::new(MAKIBA);
        c.args(args)
            .env("MAKIBA_STATE_DIR", self.db.parent().unwrap())
            .env("MAKIBA_PERSON_KEY", &self.person_key)
            .env("MAKIBA_OPERATOR_KEY", &self.operator_key)
            .env(
                "MAKIBA_APPROVAL_KEY",
                self.tmp.path().join("config/approval.key"),
            )
            .env("MAKIBA_DOOR", &self.door_path)
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env("XDG_RUNTIME_DIR", self.tmp.path().join("run"))
            .env_remove("MAKIBA_ACTOR")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null());
        if operator {
            c.env("MAKIBA_ACTOR", "operator");
        }
        c.output().unwrap()
    }

    /// One request to the door as the secretary, by its tool.
    fn secretary(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// A question of task `t1` with the context `context`; its id.
    fn question(&self, question: &str, context: Value) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'question', ?1, ?2)",
            rusqlite::params![question, context.to_string()],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// Whether the design of `t1` still waits for the person's side, as the marker that makibad
    /// keeps for the worker's commit hook says (`Prepare::design_markers`, from the ledger).
    fn design_waits(&self) -> bool {
        let state = self.db.parent().unwrap();
        let places = Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: self.tmp.path().join("repos"),
            settings: state.join("settings"),
            state_db: self.db.clone(),
        };
        let w = StateWriter::open(&self.db).unwrap();
        Prepare::new(places, BaseDenies::default())
            .design_markers(&w)
            .unwrap();
        state
            .join("git-hooks")
            .join(DESIGN_WAIT)
            .join("t1")
            .exists()
    }

    /// The entry's status and who answered it.
    fn entry(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// Every command of `verb`: its actor and status, oldest first.
    fn commands(&self, verb: &str) -> Vec<(String, String)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT actor, status FROM commands WHERE verb = ?1 ORDER BY id")
            .unwrap();
        q.query_map([verb], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The bodies of makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                   AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The door served on a test endpoint at a path under `dir`: one JSON line in, one out.
fn serve(dir: &Path, door: Arc<Door>) -> PathBuf {
    let path = dir.join("door.sock");
    let listener = makiba::transport::listen(&path).unwrap();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            let answer = match door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                 "message": e.message, "hint": e.hint}}),
            };
            let mut s = s;
            let _ = writeln!(s, "{answer}");
        })
    });
    path
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Cases 1 to 3: the operator's answers are the operator's, the person's stay the person's, and
/// the operator's yes to the design entry approves the design.
#[test]
fn the_operators_answers_are_recorded_as_the_operators() {
    let c = Case::new();
    let asked = c.question("Use the stub base?", json!({}));
    let o = c.makiba(true, &["answer", &asked.to_string(), "yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        c.entry(asked),
        ("answered".to_string(), Some("operator".to_string()))
    );
    assert_eq!(
        c.commands("answer"),
        vec![("operator".to_string(), "done".to_string())]
    );
    let notices = c.notices();
    assert!(
        notices
            .iter()
            .any(|n| n.starts_with(&format!("The operator answered pending entry {asked} "))),
        "{notices:?}"
    );
    assert!(
        !notices.iter().any(|n| n.starts_with("The person")),
        "{notices:?}"
    );

    let other = c.question("Keep the old name?", json!({}));
    let o = c.makiba(false, &["answer", &other.to_string(), "no"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        c.entry(other),
        ("answered".to_string(), Some("person".to_string()))
    );

    assert!(c.design_waits(), "no design entry is answered yet");
    let design = c.question("Is this design approved?", json!({"kind": "design"}));
    c.conn()
        .execute(
            "UPDATE pending SET status = 'escalated' WHERE id = ?1",
            [design],
        )
        .unwrap();
    let o = c.makiba(true, &["answer", &design.to_string(), "yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        c.entry(design),
        ("answered".to_string(), Some("operator".to_string()))
    );
    assert!(!c.design_waits(), "the operator's yes approves the design");
}

/// Cases 4 and 5: an act the owner keeps for the person, and an answer the secretary marked as
/// the owner's, are refused when the operator enters them.
#[test]
fn the_persons_own_acts_are_refused_to_the_operator() {
    let c = Case::new();
    let denied = Some(ErrorKind::Denied.exit_code());
    let o = c.makiba(true, &["range", "resume", &c.range.to_string()]);
    assert_eq!(o.status.code(), denied, "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("the operator may not range resume"),
        "{}",
        text(&o)
    );
    let status: String = c
        .conn()
        .query_row("SELECT status FROM ranges WHERE id = ?1", [c.range], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "paused");
    assert_eq!(
        c.commands("range"),
        vec![("operator".to_string(), "rejected".to_string())]
    );

    let added = c.secretary(
        "pending",
        json!({"action": "add", "task": "t1", "question": "Change the screen words?",
               "owner": true}),
    );
    let id = added["id"].as_i64().unwrap();
    let o = c.makiba(true, &["answer", &id.to_string(), "yes"]);
    assert_eq!(o.status.code(), denied, "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("the owner's decision"),
        "{}",
        text(&o)
    );
    assert_eq!(c.entry(id), ("open".to_string(), None));
    let o = c.makiba(false, &["answer", &id.to_string(), "yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        c.entry(id),
        ("answered".to_string(), Some("person".to_string()))
    );
}

/// Cases 6 and 7: with `MAKIBA_ACTOR=operator` the command never falls back to the person key,
/// and refuses the person's local verbs itself.
#[test]
fn the_operator_never_acts_with_the_persons_key() {
    let c = Case::new();
    let asked = c.question("Use the stub base?", json!({}));
    std::fs::remove_file(&c.operator_key).unwrap();
    let o = c.makiba(true, &["answer", &asked.to_string(), "yes"]);
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Usage.exit_code()),
        "{}",
        text(&o)
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("no operator key"),
        "{}",
        text(&o)
    );
    assert_eq!(c.entry(asked), ("open".to_string(), None));
    assert!(c.commands("answer").is_empty());

    let o = c.makiba(true, &["approval-key"]);
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{}",
        text(&o)
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("the operator may not approval-key"),
        "{}",
        text(&o)
    );
}
