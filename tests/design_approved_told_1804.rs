//! Issue 1804: a design entry makibad approves itself (Issue 1422) is told to the worker as an
//! answer is: one message to the worker, a parked run woken, and nothing for an entry that goes to
//! the person.
//!
//! The door runs in this process on a `state.db` of each test; a design round is the `commands`
//! row the review verb writes for it, written by SQL. Project `p` is a git repository under
//! `repos/p` whose base holds `.github/trust-paths` naming `src/guard.rs`.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos").join("p");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("src/plain.rs"), "// plain\n").unwrap();
        std::fs::write(repo.join("src/guard.rs"), "// guard\n").unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin-p.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

struct Org {
    state: PathBuf,
    door: Door,
    secretary: String,
}

fn org(name: &str) -> Org {
    let state = root().join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        door,
        secretary,
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    fn dispatch(&self) {
        let r = self.secretary(
            "dispatch",
            json!({"kind": "code", "task_id": "t", "title": "the task", "brief": "design first",
                   "project": "p", "branch": "makiba/t"}),
        );
        assert!(r.is_ok(), "dispatch: {r:?}");
    }

    /// A passed design round of `t` whose note lists `file`; its design entry escalated: the id
    /// and the answer of `escalate`.
    fn design(&self, file: &str) -> (i64, Value) {
        let base = git(&root().join("repos").join("p"), &["rev-parse", "main"]);
        let note = format!(
            "The design of the task, at enough length to be one.\n\nFiles:\n- {file}\n\nEnd.\n"
        );
        let result = json!({"ok": true, "result": {
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 1,
            "base": base, "head": base, "text": "ok",
            "findings": {"blocker": 0, "major": 0, "minor": 0}}});
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES ('w-t', 'review', ?1, 'done', ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    json!({"kind": "design", "note": note}).to_string(),
                    result.to_string()
                ],
            )
            .unwrap();
        let added = self
            .secretary(
                "pending",
                json!({"action": "add", "task": "t", "question": "Approve the design of t?",
                       "background": "b", "if_yes": "y", "if_no": "n", "recommend": "yes",
                       "why": "w", "stop_kind": "design", "recommend_answer": "yes"}),
            )
            .unwrap();
        let id = added["id"].as_i64().unwrap();
        let r = self
            .secretary("pending", json!({"action": "escalate", "id": id}))
            .unwrap();
        (id, r)
    }

    /// The bodies of the messages to the worker of `t`.
    fn told(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT body FROM messages WHERE recipient = 'w-t' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn run_status(&self) -> String {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = 't'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn park(&self) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "UPDATE runs SET status = 'parked' WHERE task_id = 't';
                 INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 's1', 'fake', 'b', '/w',
                         'verified', 'c1');",
            )
            .unwrap();
    }
}

#[test]
fn an_approved_design_is_told_to_the_worker_once() {
    let o = org("told");
    o.dispatch();
    let (id, answer) = o.design("src/plain.rs");
    assert_eq!(answer["answered_by"], json!("makibad"), "{answer}");
    let told = o.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with(&format!(
            "Answer to pending entry {id} (Approve the design of t?): yes"
        )),
        "{told:?}"
    );
}

#[test]
fn a_parked_run_still_wakes_and_hears_it() {
    let o = org("parked");
    o.dispatch();
    o.park();
    let (_, answer) = o.design("src/plain.rs");
    assert_eq!(answer["answered_by"], json!("makibad"), "{answer}");
    assert_eq!(o.run_status(), "suspended");
    let unparked: i64 = o
        .conn()
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'run_unparked'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unparked, 1);
    assert_eq!(o.told().len(), 1, "{:?}", o.told());
}

#[test]
fn an_entry_that_goes_to_the_person_tells_the_worker_nothing() {
    let o = org("person");
    o.dispatch();
    let (_, answer) = o.design("src/guard.rs");
    assert_eq!(answer["status"], json!("escalated"), "{answer}");
    assert!(o.told().is_empty(), "{:?}", o.told());
}

/// The step moved into makibad leaves the secretary's skill: it does not say makibad tells the worker (Issue 1838).
#[test]
fn the_escalation_skill_no_longer_tells_the_secretary_to_tell_the_worker() {
    let skill = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/escalation/SKILL.md"),
    )
    .unwrap();
    assert!(
        !skill.contains("tell the worker it is approved"),
        "the escalation skill still tells the secretary to tell the worker"
    );
    assert!(
        !skill.contains("`makibad` tells the worker"),
        "the escalation skill still says that makibad tells the worker"
    );
}
