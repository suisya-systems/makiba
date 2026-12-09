//! Declared test of Issue 1740: the person sets how many workers run at once with
//! `config set max_concurrent_workers <n>`. It holds from the next dispatch with no restart, over
//! `MAKIBA_MAX_CONCURRENT_WORKERS`, which is 1 in every test here, and every reader of the number
//! takes it: the dispatcher, the belt's fill, a range's `at_once` check, `ranges[].slots`, the
//! settings read and the screen model.
//!
//! No `makibad` runs here: the state is written with `StateWriter` and each pass is called in this
//! process.

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once};

const KEY: &str = "max_concurrent_workers";
const PERSON_KEY: &str = "person-key-1740";

static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
        }
    });
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('person', 'person', ?1)",
                [sha256_hex(PERSON_KEY)],
            )
            .unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            secretary,
        }
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, String> {
        let args = json!({"action": action, "key": KEY, "value": value, "project": project});
        self.door
            .handle(Some(key), "config", args, None, false)
            .map_err(|e| e.message)
    }

    fn set(&self, n: &str) {
        self.config(PERSON_KEY, "set", Some(n), None)
            .unwrap_or_else(|e| panic!("set {n}: {e}"));
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    fn entry(&self, lang: &str) -> Value {
        let model = screen::model(&self.status(), 0, &Words::new(lang));
        model["settings"]["groups"][0]["main"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == KEY)
            .unwrap()
            .clone()
    }

    fn propose(&self, at_once: i64) -> Result<Value, String> {
        let args = json!({"action": "propose", "project": "p", "issues": [1],
                          "at_once": at_once, "budget_tasks": 1, "brief_head": "h"});
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
            .map_err(|e| e.message)
    }
}

#[test]
fn only_the_person_sets_a_whole_number_from_1() {
    let org = Org::new();
    let get = || org.config(PERSON_KEY, "get", None, None).unwrap()["value"].clone();
    let stored = "SELECT COUNT(*) FROM events WHERE kind = 'config_set'";
    assert_eq!(get(), Value::Null);
    for bad in ["0", "-1", "+2", "x", "", " 3", "4294967296"] {
        assert_eq!(
            org.config(PERSON_KEY, "set", Some(bad), None).unwrap_err(),
            format!("{KEY} is a whole number from 1, not {bad:?}")
        );
    }
    assert_eq!(
        org.config(PERSON_KEY, "set", Some("2"), Some("p"))
            .unwrap_err(),
        format!("{KEY} is the organization's: no --project")
    );
    assert!(org.config(&org.secretary, "set", Some("2"), None).is_err());
    assert_eq!(org.count(stored), 0);
    org.set("3");
    assert_eq!(get(), json!("3"));
    assert_eq!(org.count(stored), 1);
    assert_eq!(
        org.count(
            "SELECT COUNT(*) FROM messages
             WHERE body LIKE '%The person set max_concurrent_workers to \"3\".%'"
        ),
        1
    );
}

#[test]
fn the_next_dispatch_takes_up_to_the_number_set() {
    let org = Org::new();
    for task in ["a", "b", "c", "d"] {
        let run = org
            .w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
        org.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'fake', 'b', '/w', 'planned')",
                params![run, format!("s-{task}")],
            )
            .unwrap();
    }
    // The one dispatcher of a running `makibad`, made with what its environment held.
    let dispatch = Dispatch::new(1);
    assert_eq!(dispatch.pass(&org.w).unwrap().len(), 1);
    org.set("3");
    assert_eq!(dispatch.pass(&org.w).unwrap().len(), 2);
    org.set("1");
    assert_eq!(dispatch.pass(&org.w).unwrap().len(), 0);
}

#[test]
fn the_belt_fills_up_to_the_number_set() {
    let org = Org::new();
    let w = &org.w;
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[1, 2]', 2, 2, 'Do it.',
                     'secretary', 'active', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            [],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap()
    };
    let approved = event("range_approved", json!({"range_id": range}));
    let read = event(
        "range_read",
        json!({"range_id": range, "complete": true, "activation": approved}),
    );
    for (position, issue) in [(0, 1), (1, 2)] {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                                               body, admitted)
                 VALUES (?1, ?2, ?3, ?4, 'An Issue', 'Its body.', 1)",
                params![range, read, position, issue],
            )
            .unwrap();
    }
    let pass = || w.transaction(|w| fill(w, "fake")).unwrap().len();
    assert_eq!(pass(), 1);
    org.set("2");
    assert_eq!(pass(), 1);
}

#[test]
fn a_ranges_at_once_and_the_reads_take_the_number_set() {
    let org = Org::new();
    assert_eq!(
        org.propose(2).unwrap_err(),
        format!("at_once is 1 to {KEY} (1), not 2")
    );
    org.set("3");
    assert_eq!(
        org.propose(4).unwrap_err(),
        format!("at_once is 1 to {KEY} (3), not 4")
    );
    org.propose(3).unwrap();
    // No `makibad` runs: the number is known because it is stored.
    let status = org.status();
    assert_eq!(status["ranges"][0]["slots"][KEY], 3, "{status}");
    let e = org.entry("en");
    assert_eq!((&e["value"], &e["set"]), (&json!(3), &json!(true)));
    assert_eq!(e["value_words"], "3");
}

#[test]
fn the_screen_entry_gives_the_command() {
    let org = Org::new();
    let e = org.entry("en");
    assert_eq!(e["kind"], "number");
    assert_eq!(e["hint_words"], "A whole number, 1 or more.");
    assert_eq!(
        org.entry("ja")["hint_words"],
        "1 \u{4ee5}\u{4e0a}\u{306e}\u{6574}\u{6570}\u{3092}\u{5165}\u{529b}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
    );
    assert_eq!(
        screen::confirmed(&e, "12"),
        "makiba config set max_concurrent_workers '12'"
    );
    for bad in ["0", "-1", "x", "", "1; id"] {
        assert_eq!(screen::confirmed(&e, bad), Value::Null, "{bad:?}");
    }
}
