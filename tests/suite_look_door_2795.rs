//! Issue 2795, beside tests/suite_look_2795.rs: what the door does when the grants change during
//! every look of an ask, when the asker is handed the grant meanwhile, and that a report's
//! hand-off counts the run it sends back to work before the freed slot is filled.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::suite::{self, Ask, Folders};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// The folder of this process's organizations. One worker may be at work at a time.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
        }
        root
    })
}

/// The runs `tasks` of the project `p` with their status, a door and each worker's key.
struct Org {
    state: PathBuf,
    door: Door,
    w: StateWriter,
    secretary: String,
    keys: BTreeMap<String, String>,
}

fn org(name: &str, tasks: &[(&str, &str)]) -> Org {
    let state = root().join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let mut keys = BTreeMap::new();
    for (task, status) in tasks {
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some(status),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'document', 'fake', 'b', ?3, 'verified')",
                params![run, format!("spawn-{task}"), format!("/nonexistent/{task}")],
            )
            .unwrap();
        let key = issue_key(&w, Role::Worker, &worker_agent_id(task), Some(run), None).unwrap();
        keys.insert(task.to_string(), key);
    }
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        door,
        w,
        secretary,
        keys,
    }
}

fn event(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn grant(w: &StateWriter, task: &str) {
    event(w, "suite_granted", Some(task), json!({"task_id": task}));
}

fn release(w: &StateWriter, task: &str) {
    event(w, "suite_released", Some(task), json!({"task_id": task}));
}

fn queue(w: &StateWriter, task: &str) {
    let payload = json!({"task_id": task, "holder": "gone", "holder_event": 0, "how": "granted",
                         "place": 1});
    event(w, "suite_refused", Some(task), payload);
}

/// A grant is made and ends during each look of an ask. The door looks three times, then queues
/// the asker, with its place; the grant comes to it later with no ask of its own.
#[test]
fn an_ask_whose_looks_are_never_fresh_is_queued_and_granted_later() {
    let o = org(
        "unsettled",
        &[("a", "in_use"), ("b", "in_use"), ("c", "in_use")],
    );
    let (hold, held) = (
        o.state.join("makibad.hold-at"),
        o.state.join("makibad.held"),
    );
    std::fs::write(&hold, "suite_look").unwrap();
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    let (door, key) = (&o.door, o.keys["a"].clone());
    let (r, looks) = std::thread::scope(|s| {
        let t = s.spawn(move || {
            let args = json!({"state": "ask", "task": "a"});
            door.handle(Some(&key), "suite", args, None, true)
        });
        let until = Instant::now() + WAIT;
        let mut looks = 0;
        while !t.is_finished() {
            if held.exists() {
                looks += 1;
                grant(&w, "b");
                release(&w, "b");
                std::fs::remove_file(&held).unwrap();
            }
            if Instant::now() > until {
                // Let the call end, so that the scope does; the count below then fails.
                let _ = std::fs::remove_file(&hold);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        (t.join().unwrap().unwrap(), looks)
    });
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(looks, 3);
    assert_eq!(r["granted"], json!(false), "{r}");
    assert_eq!(r["queued"], json!(true), "{r}");
    assert_eq!(r["place"], json!(1), "{r}");
    assert_eq!(r["how"], json!("unsettled"), "{r}");
    assert_eq!(suite::queued(o.w.conn()).unwrap(), ["a"]);

    let args = json!({"state": "blocked", "task": "c", "text": "a question"});
    o.door
        .handle(Some(&o.keys["c"]), "report", args, None, true)
        .unwrap();
    let holders = suite::granted(o.w.conn()).unwrap();
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_eq!(holders[0].task, "a");
}

/// The look saw a suite of `b`; it ended and `a` was handed the grant since. An ask of `a` from
/// that look is answered from the ledger: `a` holds it and is not queued behind itself. A grant `a`
/// held at the look already does not pass over the suite seen there, also once the look is not
/// fresh.
#[test]
fn an_asker_handed_the_grant_since_the_look_holds_it() {
    let o = org("handed", &[("a", "in_use"), ("b", "in_use")]);
    let look_at_b = || {
        let look = Folders::read(o.w.conn()).unwrap().look_by(
            &[PathBuf::from("/nonexistent/b")],
            &mut |folder| Ok(folder.to_path_buf()),
            &mut |_| Ok(Vec::new()),
        );
        assert_eq!(look.running(), ["b"]);
        look
    };
    let look = look_at_b();
    let r = suite::ask(o.w.conn(), "a", &look).unwrap();
    assert!(matches!(&r, Ask::Refused(h) if h.task == "b"), "{r:?}");
    grant(&o.w, "a");
    let r = suite::ask(o.w.conn(), "a", &look).unwrap();
    assert!(matches!(&r, Ask::Held(h) if h.task == "a"), "{r:?}");

    let look = look_at_b();
    grant(&o.w, "b");
    release(&o.w, "b");
    assert!(!look.fresh(o.w.conn()).unwrap());
    let r = suite::ask(o.w.conn(), "a", &look).unwrap();
    assert!(matches!(&r, Ask::Refused(h) if h.task == "b"), "{r:?}");
}

/// One worker may be at work. The holder's done report frees the slot and hands the grant to a run
/// in review, which is at work again: the range's next task is not started beside it.
#[test]
fn a_report_counts_the_run_it_hands_the_grant_to_before_it_fills_the_slot() {
    let o = org("slot", &[("h", "in_use"), ("q", "review")]);
    grant(&o.w, "h");
    queue(&o.w, "q");
    let args = json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                      "budget_tasks": 9, "brief_head": "h"});
    let range = o
        .door
        .handle(Some(&o.secretary), "range", args, None, true)
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let c = o.w.conn();
    c.execute(
        "UPDATE ranges SET status = 'active', approved_by = 'person',
           approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
        [range],
    )
    .unwrap();
    let approved = event(&o.w, "range_approved", None, json!({"range_id": range}));
    let read = json!({"range_id": range, "complete": true, "through": approved,
                      "activation": approved, "candidate_refs": ""});
    let read = event(&o.w, "range_read", None, read);
    c.execute(
        "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (?1, ?2, 1, 1, 'T', 'b', 1)",
        params![range, read],
    )
    .unwrap();
    let done = |task: &str| {
        let args = json!({"state": "done", "task": task, "text": "done",
                          "lessons": "Lessons: none matched"});
        let r = o
            .door
            .handle(Some(&o.keys[task]), "report", args, None, true);
        assert!(r.is_ok(), "the report of {task}: {r:?}");
    };
    let runs = || -> Vec<(String, String)> {
        c.prepare("SELECT task_id, status FROM runs ORDER BY id")
            .unwrap()
            .query_map([], |r| r.try_into())
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    done("h");
    let pair = |t: &str, s: &str| (t.to_string(), s.to_string());
    assert_eq!(runs(), [pair("h", "review"), pair("q", "in_use")]);
    // The control: once `q` is done too, the slot is free and the range's task is started.
    done("q");
    assert_eq!(runs().len(), 3, "{:?}", runs());
}
