//! Issue 1244: the door's full-suite grant markers (`<state>/git-hooks/suite-grant/<task>`,
//! Issue 667) change only once the verb that changed a grant is committed, as Issue 1104 made the
//! close do.
//!
//! - A grant or a hand-off rolled back leaves no marker: the hook would otherwise allow a full
//!   suite the ledger never granted.
//! - A release or a worker's report rolled back keeps the holder's marker: the hook would
//!   otherwise refuse the suite of a grant that still stands.
//!
//! Each case refuses the verb's `commands` row with a trigger on its own state.db, so the door
//! rolls the whole verb back; then it drops the trigger, makes the same request and sees the
//! committed verb change the markers at once.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::suite;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A state folder of its own with the runs `tasks`, `in_use`, each with a verified launch whose
/// worktree does not exist (so no suite runs there), its door, a second connection to read the
/// ledger, the secretary's key and each worker's key.
struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    w: StateWriter,
    secretary: String,
    keys: BTreeMap<String, String>,
}

fn org(tasks: &[&str]) -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    let mut keys = BTreeMap::new();
    for task in tasks {
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let spawn = format!("spawn-{task}");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, created_at)
                 VALUES (?1, ?2, 'fake', 'b', ?3, 'verified', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![run, spawn, format!("/nonexistent/{task}")],
            )
            .unwrap();
        let key = issue_key(&w, Role::Worker, &worker_agent_id(task), Some(run), None).unwrap();
        keys.insert(task.to_string(), key);
    }
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&dir.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "claude_code".into(),
    );
    Org {
        _tmp: tmp,
        dir,
        door,
        w,
        secretary,
        keys,
    }
}

impl Org {
    /// A `suite_granted` of `task` in the ledger, and its marker as a committed grant writes it.
    fn grant(&self, task: &str) -> i64 {
        let event = self.event("suite_granted", task, json!({"task_id": task}));
        suite::write_marker(&suite::marker_dir(&self.dir), task, event).unwrap();
        event
    }

    /// `task` queued for the grant behind `holder`, as a refused ask records it.
    fn queue(&self, task: &str, holder: &str) {
        self.event(
            "suite_refused",
            task,
            json!({"task_id": task, "holder": holder, "holder_event": 0, "how": "granted",
                   "place": 1}),
        );
    }

    fn event(&self, kind: &str, task: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    /// The door refuses to record `verb`: the whole verb is rolled back.
    fn refuse(&self, verb: &str) {
        self.w
            .conn()
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_verb BEFORE INSERT ON commands
                 WHEN NEW.verb = '{verb}'
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;"
            ))
            .unwrap();
    }

    fn allow(&self) {
        self.w
            .conn()
            .execute_batch("DROP TRIGGER refuse_verb")
            .unwrap();
    }

    fn worker(&self, task: &str, verb: &str, args: Value) -> Result<Value, String> {
        self.door
            .handle(Some(&self.keys[task]), verb, args, None, true)
            .map_err(|e| format!("{e:?}"))
    }

    fn release(&self, task: &str) -> Result<Value, String> {
        self.door
            .handle(
                Some(&self.secretary),
                "suite",
                json!({"state": "release", "task": task, "reason": "not needed"}),
                None,
                true,
            )
            .map_err(|e| format!("{e:?}"))
    }

    fn marker(&self, task: &str) -> Option<String> {
        std::fs::read_to_string(suite::marker_dir(&self.dir).join(task)).ok()
    }

    /// The runs that hold the grant in the ledger, and the id of each one's grant.
    fn holders(&self) -> Vec<(String, i64)> {
        suite::granted(self.w.conn())
            .unwrap()
            .into_iter()
            .map(|h| (h.task, h.event))
            .collect()
    }
}

#[test]
fn a_rolled_back_grant_leaves_no_marker() {
    let o = org(&["a"]);
    o.refuse("suite");
    let r = o.worker("a", "suite", json!({"state": "ask", "task": "a"}));
    assert!(r.is_err(), "the ask was not rolled back: {r:?}");
    assert_eq!(o.holders(), vec![], "the rolled-back ask granted");
    assert_eq!(
        o.marker("a"),
        None,
        "a rolled-back grant left a marker the ledger never granted"
    );

    o.allow();
    let r = o
        .worker("a", "suite", json!({"state": "ask", "task": "a"}))
        .unwrap();
    assert_eq!(r["granted"], json!(true), "the ask: {r}");
    let event = r["event"].as_i64().unwrap();
    assert_eq!(o.holders(), vec![("a".to_string(), event)]);
    assert_eq!(
        o.marker("a"),
        Some(format!("{event}\n")),
        "a committed grant did not write its marker at once"
    );
}

#[test]
fn a_rolled_back_hand_off_on_ask_leaves_no_marker() {
    let o = org(&["q", "b"]);
    o.queue("q", "gone");
    o.refuse("suite");
    let r = o.worker("b", "suite", json!({"state": "ask", "task": "b"}));
    assert!(r.is_err(), "the ask was not rolled back: {r:?}");
    assert_eq!(o.holders(), vec![], "the rolled-back ask handed the grant");
    assert_eq!(
        o.marker("q"),
        None,
        "a rolled-back hand-off left a marker the ledger never granted"
    );
    assert_eq!(o.marker("b"), None);

    o.allow();
    let r = o
        .worker("b", "suite", json!({"state": "ask", "task": "b"}))
        .unwrap();
    assert_eq!(r["granted"], json!(false), "the ask: {r}");
    let holders = o.holders();
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_eq!(holders[0].0, "q", "{holders:?}");
    assert_eq!(
        o.marker("q"),
        Some(format!("{}\n", holders[0].1)),
        "a committed hand-off did not write its marker at once"
    );
    assert_eq!(o.marker("b"), None);
}

#[test]
fn a_rolled_back_release_keeps_the_holders_marker_and_hands_nothing() {
    let o = org(&["h", "q"]);
    let held = o.grant("h");
    o.queue("q", "h");
    o.refuse("suite");
    let r = o.release("h");
    assert!(r.is_err(), "the release was not rolled back: {r:?}");
    assert_eq!(o.holders(), vec![("h".to_string(), held)]);
    assert_eq!(
        o.marker("h"),
        Some(format!("{held}\n")),
        "a rolled-back release removed the marker of a grant that stands"
    );
    assert_eq!(
        o.marker("q"),
        None,
        "a rolled-back release's hand-off left a marker the ledger never granted"
    );

    o.allow();
    o.release("h").unwrap();
    let holders = o.holders();
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_eq!(holders[0].0, "q", "{holders:?}");
    assert_eq!(
        o.marker("h"),
        None,
        "a committed release did not remove its marker at once"
    );
    assert_eq!(
        o.marker("q"),
        Some(format!("{}\n", holders[0].1)),
        "a committed release's hand-off did not write its marker at once"
    );
}

#[test]
fn a_rolled_back_report_keeps_the_holders_marker_and_hands_nothing() {
    let o = org(&["h", "q"]);
    let held = o.grant("h");
    o.queue("q", "h");
    let blocked = json!({"state": "blocked", "task": "h", "text": "a question"});
    o.refuse("report");
    let r = o.worker("h", "report", blocked.clone());
    assert!(r.is_err(), "the report was not rolled back: {r:?}");
    assert_eq!(o.holders(), vec![("h".to_string(), held)]);
    assert_eq!(
        o.marker("h"),
        Some(format!("{held}\n")),
        "a rolled-back report removed the marker of a grant that stands"
    );
    assert_eq!(
        o.marker("q"),
        None,
        "a rolled-back report's hand-off left a marker the ledger never granted"
    );

    o.allow();
    o.worker("h", "report", blocked).unwrap();
    let holders = o.holders();
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_eq!(holders[0].0, "q", "{holders:?}");
    assert_eq!(
        o.marker("h"),
        None,
        "a committed report did not remove its marker at once"
    );
    assert_eq!(
        o.marker("q"),
        Some(format!("{}\n", holders[0].1)),
        "a committed report's hand-off did not write its marker at once"
    );
}
