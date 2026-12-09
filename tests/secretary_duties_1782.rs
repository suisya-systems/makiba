//! Issue 1782: `makibad` derives the secretary's open duties from `state.db` on every read and
//! hands them over in `status`, in the secretary's launch task and in every push to the
//! secretary, so a fresh secretary starts from that list, not from the handover alone.
//!
//! No daemon and no socket: the workers' and the person's requests go through the door
//! (`Door::handle`), `status --json` is the person's command with no door, the launch is
//! `makibad`'s secretary pass on the stand-in base, and the push is the delivery pass on a channel
//! that keeps what it is given.

use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::secretary::Secretary;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
}

impl Org {
    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    /// Run `task` of project `p`, `in_use`, and its worker's key.
    fn run(&self, task: &str) -> String {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("A task"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let run = self.run_id(task);
        issue_key(
            &self.w,
            Role::Worker,
            &format!("w-{task}"),
            Some(run),
            Some(&format!("spawn-{task}")),
        )
        .unwrap()
    }

    fn run_id(&self, task: &str) -> i64 {
        self.w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    fn report(&self, key: &str, task: &str, state: &str) {
        self.call(
            key,
            "report",
            json!({"state": state, "task": task, "text": "A report."}),
        );
    }

    /// A question of `task`, open.
    fn question(&self, task: &str, question: &str) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question) VALUES (?1, 'question', ?2)",
                rusqlite::params![self.run_id(task), question],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// `makiba status --json`, the person's command with no door.
    fn status(&self) -> Value {
        let out = Command::new(MAKIBA)
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", self.state())
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "status printed no JSON ({e}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// The duties `status` prints, `[]` when the field is absent.
    fn duties(&self) -> Vec<Value> {
        self.status()["duties"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn event(&self, kind: &str, task: &str, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }
}

fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "config"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let db = root.join("state/state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    std::fs::write(root.join("config/person.key"), format!("{person}\n")).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        _tmp: tmp,
        root,
        w,
        door,
        person,
    }
}

/// The duties of `task` of kind `kind`.
fn of<'a>(duties: &'a [Value], task: &str, kind: &str) -> Vec<&'a Value> {
    duties
        .iter()
        .filter(|d| d["task"] == task && d["kind"] == kind)
        .collect()
}

/// A duty's line, as the launch task and a push carry it.
fn line(d: &Value) -> String {
    format!(
        "- {}: {}. Ends when you {}.",
        d["task"].as_str().unwrap(),
        d["record"].as_str().unwrap(),
        d["ends"].as_str().unwrap()
    )
}

#[test]
fn a_done_report_with_an_unpushed_head_is_a_duty_until_the_head_is_recorded_pushed() {
    let o = org();
    let key = o.run("t1");
    o.report(&key, "t1", "done");
    let duties = o.duties();
    let done = of(&duties, "t1", "done_not_pushed");
    assert_eq!(done.len(), 1, "{duties:?}");
    assert_eq!(done[0]["judgment"], true, "{duties:?}");
    assert!(
        done[0]["record"].as_str().unwrap().contains("done report"),
        "{duties:?}"
    );
    assert!(
        done[0]["ends"].as_str().unwrap().contains("push"),
        "{duties:?}"
    );

    o.event(
        "branch_pushed",
        "t1",
        json!({"task_id": "t1", "branch": "b", "head": "a".repeat(40), "test_commit": null}),
    );
    assert!(o.duties().is_empty(), "{:?}", o.duties());
}

#[test]
fn an_answered_entry_not_passed_on_is_a_duty_and_the_doors_answer_to_the_worker_is_none() {
    let o = org();
    let _key = o.run("t1");
    // The person's answer through the door goes to the worker: nothing is owed.
    let asked = o.question("t1", "Go on?");
    o.call(&o.person, "answer", json!({"id": asked, "answer": "yes"}));
    assert!(o.duties().is_empty(), "{:?}", o.duties());

    // makibad's own approval of a design reaches no worker: owed, and needs no judgment.
    let approved = o.question("t1", "Approve the design?");
    o.w.conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes', answered_by = 'makibad',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 second')
             WHERE id = ?1",
            [approved],
        )
        .unwrap();
    let duties = o.duties();
    let owed = of(&duties, "t1", "answer_not_passed");
    assert_eq!(owed.len(), 1, "{duties:?}");
    assert!(
        owed[0]["record"]
            .as_str()
            .unwrap()
            .contains(&format!("pending entry {approved} answered yes by makibad")),
        "{duties:?}"
    );
    assert_eq!(owed[0]["judgment"], false, "{duties:?}");
}

#[test]
fn a_stop_with_no_entry_is_a_duty_until_an_entry_is_added() {
    let o = org();
    let key = o.run("t1");
    o.report(&key, "t1", "blocked");
    let duties = o.duties();
    let stop = of(&duties, "t1", "stop_unanswered");
    assert_eq!(stop.len(), 1, "{duties:?}");
    assert_eq!(stop[0]["judgment"], true, "{duties:?}");

    o.question("t1", "May the worker go on?");
    assert!(
        of(&o.duties(), "t1", "stop_unanswered").is_empty(),
        "{:?}",
        o.duties()
    );
}

#[test]
fn a_closed_task_owes_nothing() {
    let o = org();
    let key = o.run("t1");
    o.report(&key, "t1", "done");
    assert!(!o.duties().is_empty());
    o.w.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 't1'",
            [],
        )
        .unwrap();
    o.event("run_closed", "t1", json!({"status": "completed"}));
    assert!(o.duties().is_empty(), "{:?}", o.duties());
}

#[test]
fn the_list_reads_the_same_after_makibad_restarts() {
    let o = org();
    let k1 = o.run("t1");
    let k2 = o.run("t2");
    o.report(&k1, "t1", "done");
    o.report(&k2, "t2", "blocked");
    let before = o.duties();
    assert_eq!(before.len(), 2, "{before:?}");
    // makibad's start opens state.db again (migrations and all).
    drop(StateWriter::open(&o.state().join("state.db")).unwrap());
    assert_eq!(o.duties(), before);
}

/// What the channel was given, by recipient.
#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<(String, String)>>>);

impl Channel for Kept {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }
    fn push(&self, recipient: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((recipient.to_string(), text.to_string()));
        Ok(())
    }
}

/// The newest secretary launch's brief after the secretary passes, on a base that lists none.
fn launched_brief(w: &StateWriter, dir: &Path) -> String {
    let mut s = Secretary::from_env(dir);
    let base = Stub::new();
    for _ in 0..3 {
        s.pass(w, &base).unwrap();
    }
    w.conn()
        .query_row(
            "SELECT brief FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("no secretary launch was added")
}

#[test]
fn status_the_launch_task_and_a_push_to_the_secretary_carry_the_same_list() {
    let o = org();
    let k1 = o.run("t1");
    let k2 = o.run("t2");
    o.report(&k1, "t1", "done");
    o.report(&k2, "t2", "blocked");
    let duties = o.duties();
    assert_eq!(duties.len(), 2, "{duties:?}");

    // The turn: the pending reports pushed to the secretary.
    let kept = Kept::default();
    let mut delivery = Delivery::new(Box::new(kept.clone()));
    delivery.pass(&o.w).unwrap();
    let pushed: Vec<String> = kept
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(r, _)| r == "secretary")
        .map(|(_, t)| t.clone())
        .collect();
    assert!(!pushed.is_empty(), "nothing was pushed to the secretary");

    // The launch: a relaunch after a failed secretary launch, with no handover.
    o.w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage, failed_reason)
             VALUES (NULL, 'secretary', 'gone', 'fake', 'b', ?1, 'failed', 'x')",
            [o.state().join("secretary").to_string_lossy()],
        )
        .unwrap();
    let brief = launched_brief(&o.w, &o.state());

    for text in pushed.iter().chain([&brief]) {
        let carried = text
            .lines()
            .filter(|l| l.starts_with("- t") && l.contains(". Ends when you "))
            .count();
        assert_eq!(carried, duties.len(), "{text}");
        for d in &duties {
            assert!(text.contains(&line(d)), "{} not in:\n{text}", line(d));
        }
    }
}
