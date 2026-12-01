//! Issue 1188: the `pr` verb refuses a task whose branch is not the one makibad pushed the head
//! on. On 2026-12-01 a pull request of task r77-1177 (its head pushed by makibad on
//! makiba/r77-1177) was recorded with `pr opened` naming r77-1181, and makibad accepted it; the CI
//! notice went to the wrong worker and the right task's push was refused (L-K9).
//!
//! - `pr opened`, `pr pushed` and `pr rerun` with a task whose run's branch is not the branch of
//!   makibad's push records of that head (`branch_pushed`, `branch_updated`) in that repository are
//!   refused, naming the task the branch belongs to, and nothing is recorded; the right task is
//!   accepted.
//! - A run with no branch of its own is on `makiba/<task>`, as makibad pushes it.
//! - A push record of the head in another repository, and a head with no push record, refuse
//!   nothing.
//!
//! The door is called through `Door::handle` with the secretary's key; no makibad thread, no
//! socket, no git. The project has an origin URL but no clone in the repositories folder, so the
//! check before CI (Issue 307) lets the record through as it does for such a project.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const H: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";
const H3: &str = "3333333333333333333333333333333333333333";
const H4: &str = "4444444444444444444444444444444444444444";
const LOOSE: &str = "5555555555555555555555555555555555555555";

/// An empty repositories folder and a `gh` that does not exist, set once before any door.
fn env() {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = tempfile::tempdir().unwrap().keep();
        std::fs::create_dir_all(root.join("repos")).unwrap();
        // SAFETY: every test calls this first, before it starts a thread; the first sets them.
        unsafe {
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_GH", root.join("no-gh"));
        }
        root
    });
}

/// A state.db with runs r1-1, r1-2 (branches of their own) and r1-3 (no branch) of project p
/// (origin o/x), and r2-1 of project q (origin o/y), and the push records `pushes` as
/// (kind, task, payload).
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    key: String,
}

impl Org {
    fn new(pushes: &[(&str, &str, Value)]) -> Org {
        env();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for (task, project, branch) in [
            ("r1-1", "p", Some("makiba/r1-1")),
            ("r1-2", "p", Some("makiba/r1-2")),
            ("r1-3", "p", None),
            ("r2-1", "q", Some("makiba/r2-1")),
        ] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: project,
                title: Some("T"),
                status: Some("in_use"),
                branch,
                ..Default::default()
            })
            .unwrap();
        }
        for (slug, url) in [
            ("p", "https://github.com/o/x"),
            ("q", "https://github.com/o/y"),
        ] {
            w.conn()
                .execute(
                    "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                    [slug, url],
                )
                .unwrap();
        }
        for (kind, task, payload) in pushes {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
        }
        let key = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Org {
            _tmp: tmp,
            db,
            door,
            key,
        }
    }

    fn pr(&self, state: &str, repo: &str, number: i64, head: &str, task: &str) -> Response {
        self.door.handle(
            Some(&self.key),
            "pr",
            json!({"state": state, "repo": repo, "pr": number, "head": head, "task": task}),
            None,
            false,
        )
    }

    /// The task of each watch of `head`.
    fn watches(&self, head: &str) -> Vec<String> {
        let c = Connection::open(&self.db).unwrap();
        let mut st = c
            .prepare(
                "SELECT r.task_id FROM pr_watches w JOIN runs r ON r.id = w.run_id
                  WHERE w.head_oid = ?1 ORDER BY w.id",
            )
            .unwrap();
        st.query_map([head], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn events(&self, kind: &str, head: &str) -> i64 {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = ?1
                   AND json_extract(payload_json, '$.head_oid') = ?2",
                [kind, head],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn pushed(task: &str, branch: &str, head: &str) -> (&'static str, String, Value) {
    (
        "branch_pushed",
        task.to_string(),
        json!({"task_id": task, "branch": branch, "head": head, "test_commit": null}),
    )
}

fn org(pushes: Vec<(&'static str, String, Value)>) -> Org {
    let p: Vec<(&str, &str, Value)> = pushes
        .iter()
        .map(|(k, t, v)| (*k, t.as_str(), v.clone()))
        .collect();
    Org::new(&p)
}

/// A refusal of `conflict` that names `owner` and its branch.
fn refused_for(r: &Response, owner: &str, branch: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
            let all = format!("{} {}", e.message, e.hint);
            assert!(all.contains(owner), "the refusal names {owner}: {all}");
            assert!(all.contains(branch), "the refusal names {branch}: {all}");
        }
        Ok(v) => panic!("accepted, but the head is on {branch} of {owner}: {v}"),
    }
}

#[test]
fn opened_with_another_tasks_id_is_refused_and_the_right_task_accepted() {
    let o = org(vec![pushed("r1-1", "makiba/r1-1", H)]);
    let r = o.pr("opened", "o/x", 5, H, "r1-2");
    refused_for(&r, "r1-1", "makiba/r1-1");
    assert!(o.watches(H).is_empty(), "no watch is written");
    assert_eq!(o.events("pr_opened", H), 0, "no pr_opened is written");

    let r = o.pr("opened", "o/x", 5, H, "r1-1");
    assert!(r.is_ok(), "the right task is accepted: {r:?}");
    assert_eq!(o.watches(H), ["r1-1"]);
}

#[test]
fn rerun_with_another_tasks_id_is_refused() {
    let o = org(vec![pushed("r1-1", "makiba/r1-1", H)]);
    let r = o.pr("opened", "o/x", 5, H, "r1-1");
    assert!(r.is_ok(), "{r:?}");
    let r = o.pr("rerun", "o/x", 5, H, "r1-2");
    refused_for(&r, "r1-1", "makiba/r1-1");
    assert_eq!(o.watches(H), ["r1-1"], "the watch stays the right task's");
}

#[test]
fn pushed_after_an_update_with_another_tasks_id_is_refused() {
    let o = org(vec![
        pushed("r1-1", "makiba/r1-1", H),
        (
            "branch_updated",
            "r1-1".to_string(),
            json!({"task_id": "r1-1", "branch": "makiba/r1-1", "base": "main", "old": H, "new": H2}),
        ),
    ]);
    let r = o.pr("opened", "o/x", 5, H, "r1-1");
    assert!(r.is_ok(), "{r:?}");
    let r = o.pr("pushed", "o/x", 5, H2, "r1-2");
    refused_for(&r, "r1-1", "makiba/r1-1");
    assert!(o.watches(H2).is_empty(), "no watch is written");
    let r = o.pr("pushed", "o/x", 5, H2, "r1-1");
    assert!(r.is_ok(), "the right task is accepted: {r:?}");
    assert_eq!(o.watches(H2), ["r1-1"]);
}

#[test]
fn a_run_with_no_branch_is_on_makiba_task() {
    let o = org(vec![pushed("r1-3", "makiba/r1-3", H3)]);
    let r = o.pr("opened", "o/x", 7, H3, "r1-3");
    assert!(r.is_ok(), "the run's own push is accepted: {r:?}");
    assert_eq!(o.watches(H3), ["r1-3"]);
}

#[test]
fn a_push_in_another_repository_or_none_refuses_nothing() {
    let o = org(vec![pushed("r2-1", "makiba/r2-1", H4)]);
    let r = o.pr("opened", "o/x", 8, H4, "r1-2");
    assert!(r.is_ok(), "a push in o/y says nothing of o/x: {r:?}");
    let r = o.pr("opened", "o/x", 9, LOOSE, "r1-2");
    assert!(r.is_ok(), "a head with no push record: {r:?}");
}
