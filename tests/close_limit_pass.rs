//! Issue 1372 (follow-up of Issue 951, docs/design/stop-pass.md section 6): a close with a known
//! limit the person accepted writes the stop-pass record. In the transaction that writes
//! `run_closed`, it writes `stop_passed` (actor `person`, holder `limit`; case: the task, the
//! SHA-256 of the limit, the SHA-256 of the reason, the pending id or null) before `run_closed`,
//! and `stop_pass_used` (actor `makibad`, `where` `{"run_closed": <id>}`) after it. Both entry
//! points write it: the person's own key, and a secretary close naming the person's yes. A close
//! without a limit, a refused close and a retried close write none, and a failed claim leaves
//! nothing of the close.
//!
//! The door runs in this process on a temporary `state.db` with the stand-in base, as
//! `tests/close_accepted_limit.rs` does; its fixture is copied here.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

const REPO: &str = "o/n";
const HEAD: &str = "1111111111111111111111111111111111111111";
const MERGE: &str = "2222222222222222222222222222222222222222";
const FINDING: &str = "tests/common/fixture.rs: set_var is lazy in the protected helper";
const REASON: &str = "the helper is fixed by the test commit; the person accepted it";
/// A review received long before any question: the question is asked after it.
const EARLY: &str = "2000-01-01T00:00:00.000Z";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

/// One event as read back: id, kind, actor, run's task and payload.
#[derive(Debug, Clone)]
struct Ev {
    id: i64,
    kind: String,
    actor: Option<String>,
    task: Option<String>,
    payload: Value,
}

impl Org {
    /// One `in_use` run per task, each with a worker key and a tagged terminal on the base.
    fn new(tasks: &[&str]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let base = Arc::new(Stub::new());
        for task in tasks {
            let run = w
                .upsert_run(&RunUpsert {
                    task_id: task,
                    project_slug: "p",
                    status: Some("in_use"),
                    ..Default::default()
                })
                .unwrap();
            issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
            base.launch(&LaunchSpec {
                argv: vec!["sleep".into(), "60".into()],
                cwd: "/".into(),
                name: format!("w-{task}"),
                tags: BTreeMap::from([
                    ("makiba.role".to_string(), "worker".to_string()),
                    ("makiba.task_id".to_string(), task.to_string()),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
        }
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, base, "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            person,
            secretary,
        }
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The worker's key cannot be read back from its hash, so the test issues it a second one.
    fn worker_key(&self, task: &str) -> String {
        let w = self.writer();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap()
    }

    /// The worker's last diff review, as the door records it, with one blocker.
    fn review(&self, task: &str) {
        let w = self.writer();
        let result = json!({"result": {
            "verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
            "head": HEAD, "findings": {"blocker": 1, "major": 0, "minor": 0},
        }});
        w.conn()
            .execute(
                "INSERT INTO commands (received_at, actor, verb, args_json, status, result_json,
                                       finished_at)
                 VALUES (?1, ?2, 'review', '{\"kind\":\"diff\"}', 'done', ?3, ?1)",
                params![EARLY, format!("w-{task}"), result.to_string()],
            )
            .unwrap();
    }

    fn event(&self, kind: &str, task: &str, payload: Value) {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }

    /// A run whose pull request 7 merged after a diff review that found a blocker.
    fn landed_with_blocker(&self, task: &str) {
        self.review(task);
        self.event(
            "pr_opened",
            task,
            json!({"repo": REPO, "pr": 7, "head_oid": HEAD}),
        );
        self.event(
            "pr_merged",
            task,
            json!({"repo": REPO, "pr": 7, "title": "t", "merged_at": EARLY,
                   "merge_commit": MERGE, "task_id": task, "merged_by": null,
                   "head_oid": HEAD, "merged_via": "gate"}),
        );
    }

    /// The limit's question of `task`, added by the secretary and answered yes by the person; its id.
    fn persons_yes(&self, task: &str) -> i64 {
        let v = self
            .ask(
                &self.secretary,
                "pending",
                json!({"action": "add", "task": task, "question": question(task),
                       "background": "the last diff review found a blocker",
                       "if_yes": "the run closes as completed with the limit",
                       "if_no": "the run stays open",
                       "recommend": "yes", "why": REASON}),
            )
            .unwrap();
        let id = v["id"].as_i64().unwrap();
        self.ask(&self.person, "answer", json!({"id": id, "answer": "yes"}))
            .unwrap();
        id
    }

    fn status(&self, task: &str) -> String {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Every event, in id order.
    fn events(&self) -> Vec<Ev> {
        let conn = self.conn();
        let mut q = conn
            .prepare(
                "SELECT e.id, e.kind, e.actor, r.task_id, e.payload_json FROM events e
                   LEFT JOIN runs r ON r.id = e.run_id ORDER BY e.id",
            )
            .unwrap();
        q.query_map([], |r| {
            Ok(Ev {
                id: r.get(0)?,
                kind: r.get(1)?,
                actor: r.get(2)?,
                task: r.get(3)?,
                payload: r
                    .get::<_, Option<String>>(4)?
                    .map_or(Value::Null, |p| serde_json::from_str(&p).unwrap()),
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn of_kind(&self, kind: &str) -> Vec<Ev> {
        self.events()
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect()
    }

    /// No pass record at all.
    fn no_pass(&self) {
        assert!(
            self.of_kind("stop_passed").is_empty(),
            "{:?}",
            self.events()
        );
        assert!(
            self.of_kind("stop_pass_used").is_empty(),
            "{:?}",
            self.events()
        );
    }

    /// The task's one `stop_passed`, `run_closed` and `stop_pass_used`, which are consecutive
    /// events in that order (one transaction, nothing between them), with the expected payloads
    /// for the limit closed with `pending` (or none).
    fn pass_of_the_close(&self, task: &str, pending: Option<i64>) {
        let passed = self.of_kind("stop_passed");
        let used = self.of_kind("stop_pass_used");
        let closed: Vec<Ev> = self
            .of_kind("run_closed")
            .into_iter()
            .filter(|e| e.task.as_deref() == Some(task))
            .collect();
        assert_eq!(passed.len(), 1, "{:?}", self.events());
        assert_eq!(used.len(), 1, "{:?}", self.events());
        assert_eq!(closed.len(), 1, "{:?}", self.events());
        let (p, c, u) = (&passed[0], &closed[0], &used[0]);
        assert_eq!(c.id, p.id + 1, "{:?}", self.events());
        assert_eq!(u.id, c.id + 1, "{:?}", self.events());

        let pending_value = pending.map_or(Value::Null, |n| json!(n));
        let pending_line = pending.map_or("null".to_string(), |n| n.to_string());
        let text = format!(
            "task: {task}\nlimit_sum: {}\nreason_sum: {}\npending_id: {pending_line}\nlimit:\n{FINDING}\nreason:\n{REASON}\n",
            sha(FINDING),
            sha(REASON),
        );
        let case_sum = sha(&text);

        assert_eq!(p.actor.as_deref(), Some("person"));
        assert_eq!(p.task.as_deref(), Some(task));
        assert_eq!(
            p.payload,
            json!({
                "pending_id": pending_value, "holder": "limit",
                "case": {"task": task, "limit_sum": sha(FINDING), "reason_sum": sha(REASON),
                         "pending_id": pending_value},
                "case_sum": case_sum, "note": null,
            })
        );

        assert_eq!(u.actor.as_deref(), Some("makibad"));
        assert_eq!(u.task.as_deref(), Some(task));
        assert_eq!(
            u.payload,
            json!({
                "pass_event": p.id, "holder": "limit", "case_sum": case_sum,
                "where": {"run_closed": c.id},
            })
        );

        // The close's own record stays as it was.
        assert_eq!(c.payload["status"], "completed");
        assert_eq!(c.payload["limit"]["finding"], FINDING);
        assert_eq!(c.payload["limit"]["pending_id"], pending_value);
    }
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The question the secretary asks the person for the limit, word for word.
fn question(task: &str) -> String {
    format!("Accept as a known limit of {task} and close it as completed: {FINDING}")
}

fn limit_close(task: &str, pending: Option<i64>) -> Value {
    let mut v = json!({"task_id": task, "limit": FINDING, "reason": REASON});
    if let Some(p) = pending {
        v["pending"] = json!(p);
    }
    v
}

fn refused(r: Response, kind: ErrorKind) {
    let e = r.unwrap_err();
    assert_eq!(e.kind, kind, "{e:?}");
}

#[test]
fn the_persons_own_close_with_a_limit_writes_the_pass_and_its_claim() {
    let org = Org::new(&["t"]);
    org.landed_with_blocker("t");
    org.ask(&org.person, "close", limit_close("t", None))
        .unwrap();
    assert_eq!(org.status("t"), "completed");
    org.pass_of_the_close("t", None);
}

#[test]
fn a_secretary_close_on_the_persons_yes_writes_the_pass_with_its_entry() {
    let org = Org::new(&["t"]);
    org.landed_with_blocker("t");
    let yes = org.persons_yes("t");
    org.ask(&org.secretary, "close", limit_close("t", Some(yes)))
        .unwrap();
    assert_eq!(org.status("t"), "completed");
    org.pass_of_the_close("t", Some(yes));
    // The entry stays the person's yes: the close does not answer it again.
    let (status, answer): (String, String) = org
        .conn()
        .query_row(
            "SELECT status, answer FROM pending WHERE id = ?1",
            [yes],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((status.as_str(), answer.as_str()), ("answered", "yes"));
}

#[test]
fn a_close_without_a_limit_writes_no_pass() {
    let org = Org::new(&["done", "dropped"]);
    org.ask(
        &org.worker_key("done"),
        "report",
        json!({"state": "done", "task": "done", "text": "finished"}),
    )
    .unwrap();
    org.ask(&org.secretary, "close", json!({"task_id": "done"}))
        .unwrap();
    // The person's own abandon (Issue 2045).
    org.ask(
        &org.person,
        "close",
        json!({"task_id": "dropped", "abandon": true, "reason": "superseded"}),
    )
    .unwrap();
    assert_eq!(org.status("done"), "completed");
    assert_eq!(org.status("dropped"), "abandoned");
    assert_eq!(org.of_kind("run_closed").len(), 2, "{:?}", org.events());
    org.no_pass();
}

#[test]
fn a_refused_limit_close_writes_no_pass() {
    let org = Org::new(&["t", "unmerged"]);
    org.landed_with_blocker("t");
    // The secretary's close with no word of the person.
    refused(
        org.ask(&org.secretary, "close", limit_close("t", None)),
        ErrorKind::Conflict,
    );
    // The person's own key, but no merge of the run recorded.
    org.review("unmerged");
    refused(
        org.ask(&org.person, "close", limit_close("unmerged", None)),
        ErrorKind::Conflict,
    );
    assert_eq!(org.status("t"), "in_use");
    assert_eq!(org.status("unmerged"), "in_use");
    assert!(org.of_kind("run_closed").is_empty(), "{:?}", org.events());
    org.no_pass();
}

#[test]
fn a_retried_limit_close_writes_no_second_pass() {
    let org = Org::new(&["t"]);
    org.landed_with_blocker("t");
    org.ask(&org.person, "close", limit_close("t", None))
        .unwrap();
    // The close's teardown failed, as `makibad`'s close step records it.
    org.writer()
        .conn()
        .execute(
            "UPDATE commands SET status = 'failed', error_kind = 'conflict'
             WHERE verb = 'close' AND status = 'accepted'
               AND json_extract(args_json, '$.task_id') = 't'",
            [],
        )
        .unwrap();
    org.ask(&org.person, "close", limit_close("t", None))
        .unwrap();
    org.pass_of_the_close("t", None);
}

#[test]
fn a_failed_claim_rolls_the_whole_close_back() {
    let org = Org::new(&["t"]);
    org.landed_with_blocker("t");
    // The claim cannot be written: this test's own database refuses it.
    org.writer()
        .conn()
        .execute_batch(
            "CREATE TRIGGER refuse_the_claim BEFORE INSERT ON events
               WHEN NEW.kind = 'stop_pass_used'
             BEGIN SELECT RAISE(ABORT, 'the claim is refused by the test'); END;",
        )
        .unwrap();
    refused(
        org.ask(&org.person, "close", limit_close("t", None)),
        ErrorKind::Internal,
    );
    assert_eq!(org.status("t"), "in_use");
    assert!(org.of_kind("run_closed").is_empty(), "{:?}", org.events());
    org.no_pass();
}
