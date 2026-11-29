//! Issue 584: one watch row per head regardless of the case of the repository, and one head
//! fallback for every reader of a shared pull request.
//!
//! - `makiba pr` registering `o/p` and then `O/P` at one head keeps one watch row of that head
//!   (the same watch), and a new head registered in another case supersedes the older row.
//! - `pr rerun` asked in the other case takes up that one row.
//! - For watch rows written before every `makiba pr` recorded `pr_opened` or `fix_pushed`, the
//!   one `pull_requests[]` row of a pull request two runs watched has the newest watch's head of
//!   any run, as an item's stage reads it, not the listed run's own older one.
//!
//! No daemon: registrations go through `prwatch::register` as `makiba pr` writes them, a rerun
//! through `prwatch::rerun`, and the status is `status_local::read` of the same state.

use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
}

impl Org {
    /// Project `p` and the runs `ta` and `tb` (in that order) at `review`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        for task in ["ta", "tb"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some(task),
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
        }
        Org { _tmp: tmp, db }
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    /// The watch rows of pull request `pr` (any repository), as (id, repo, head, status), oldest
    /// first.
    fn watches(&self, pr: i64) -> Vec<(i64, String, String, String)> {
        let w = self.writer();
        let mut q = w
            .conn()
            .prepare("SELECT id, repo, head_oid, status FROM pr_watches WHERE pr = ?1 ORDER BY id")
            .unwrap();
        q.query_map([pr], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

fn head(c: char) -> String {
    c.to_string().repeat(40)
}

#[test]
fn one_head_registered_in_two_cases_has_one_watch() {
    let org = Org::new();
    let w = org.writer();
    let h = head('7');
    let first = prwatch::register(&w, "pr_opened", "ta", "o/p", 7, &h).unwrap();
    let second = prwatch::register(&w, "fix_pushed", "tb", "O/P", 7, &h).unwrap();
    assert_eq!(first.watch_id, second.watch_id, "one watch of the head");
    assert_eq!(second.status, "watching");
    let rows = org.watches(7);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].3, "watching", "{rows:?}");

    // The watch concludes failed; a rerun asked in the case recorded last takes up that row.
    w.conn()
        .execute(
            "UPDATE pr_watches SET status = 'completed', conclusion = 'failed',
               finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE pr = 7",
            [],
        )
        .unwrap();
    w.append_event(&NewEvent {
        kind: "ci_completed",
        actor: Some("makibad"),
        payload: Some(
            &json!({"repo": "O/P", "pr": 7, "head_oid": h, "status": "failed",
                              "fail_count": 1, "pending_count": 0, "total_checks": 1,
                              "probe_attempts": 1}),
        ),
        run_task_id: Some("tb"),
        ..Default::default()
    })
    .unwrap();
    let rerun = prwatch::rerun(&w, "tb", "O/P", 7, &h)
        .unwrap()
        .unwrap_or_else(|refused| panic!("rerun refused: {refused:?}"));
    assert_eq!(rerun.watch_id, first.watch_id);
    assert_eq!(rerun.status, "watching");
    let rows = org.watches(7);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].3, "watching", "{rows:?}");
}

#[test]
fn a_new_head_in_another_case_supersedes_the_older_watch() {
    let org = Org::new();
    let w = org.writer();
    let (h1, h2) = (head('1'), head('2'));
    prwatch::register(&w, "pr_opened", "ta", "O/P", 8, &h1).unwrap();
    prwatch::register(&w, "fix_pushed", "ta", "o/p", 8, &h2).unwrap();
    let rows = org.watches(8);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].2.as_str(), rows[0].3.as_str()),
        (h1.as_str(), "superseded")
    );
    assert_eq!(
        (rows[1].2.as_str(), rows[1].3.as_str()),
        (h2.as_str(), "watching")
    );
}

#[test]
fn the_head_of_a_shared_pull_request_is_the_newest_watch_of_any_run() {
    let org = Org::new();
    let w = org.writer();
    let (h1, h2) = (head('a'), head('b'));
    // Watch rows written before every `makiba pr` recorded `pr_opened` or `fix_pushed`: `ta`
    // watched o/p#9 at h1, then `tb` at h2.
    for (task, repo, h) in [("ta", "o/p", &h1), ("tb", "O/P", &h2)] {
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
                 VALUES (?1, 9, ?2, (SELECT id FROM runs WHERE task_id = ?3), 'completed',
                         'passed', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                rusqlite::params![repo, h, task],
            )
            .unwrap();
    }
    let s = makiba::status_local::read(&org.db).unwrap();
    let rows: Vec<&Value> = s["pull_requests"]
        .as_array()
        .expect("pull_requests")
        .iter()
        .filter(|p| p["pr"] == json!(9))
        .collect();
    assert_eq!(rows.len(), 1, "{}", s["pull_requests"]);
    assert_eq!(rows[0]["head_oid"], json!(h2), "{}", rows[0]);
}
