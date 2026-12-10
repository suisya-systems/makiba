//! Issue 1858, the successor draft beyond its first cases.
//!
//! - A triage scan recorded before this makibad started may not say which Issues are backlog: no
//!   draft takes from it, and the next scan is used.
//! - An earlier makibad drafted a range with a condition and no Issues. Once such a draft's read
//!   is complete and holds nothing the range does not, it is ended; before that read it stays.
//! - An Issue that runs in another project of the same repository is not taken.
//! - A draft read after its range ended is still ended when it repeats it.
//!
//! The belt cases run `belt::fill` in this process on rows written as `makibad` writes them. The
//! scan case runs `makibad` in this process on the stand-in base.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folders the tests share and a `gh` that refuses every call.
fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        // Every list is empty; any other call fails.
        common::exe::write(
            &script,
            "#!/bin/sh\ncase \"$1 $2\" in \"issue list\"|\"pr list\") echo '[]' ;; *) exit 2 ;; esac\n",
        );
        for d in ["repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", home.path().join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", home.path().join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", home.path().join("knowledge"));
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_DOOR", "none");
        }
    });
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    project: i64,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        Org {
            _tmp: tmp,
            w,
            project,
        }
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
    }

    /// A range of `issues` in `status`, with its `range_proposed`.
    fn range(&self, issues: &[i64], status: &str, by: &str, replaces: Option<i64>) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, takes, at_once, budget_tasks,
                                     brief_head, proposed_by, status, replaces, follow_ups,
                                     approval_mode, approved_by, approved_at)
                 VALUES (?1, ?2, 'label:belt', 1, 20, 'Head.', ?3, ?4, ?5, 'inside',
                         CASE WHEN ?4 = 'active' THEN 'human' END,
                         CASE WHEN ?4 = 'active' THEN 'person' END,
                         CASE WHEN ?4 = 'active' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![
                    self.project,
                    json!(issues).to_string(),
                    by,
                    status,
                    replaces
                ],
            )
            .unwrap();
        let id = self.w.conn().last_insert_rowid();
        let mut proposed = json!({"range_id": id, "project": "p"});
        if let Some(old) = replaces {
            proposed["successor_of"] = json!(old);
        }
        self.event("range_proposed", proposed);
        id
    }

    fn read(&self, id: i64, admitted: &[i64]) {
        let approved = self.event("range_approved", json!({"range_id": id}));
        let read = self.event(
            "range_read",
            json!({"range_id": id, "complete": true, "activation": approved, "repo": "o/p"}),
        );
        for (pos, issue) in admitted.iter().enumerate() {
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                                                   body, admitted)
                     VALUES (?1, ?2, ?3, ?4, 'T', 'B', 1)",
                    params![id, read, pos as i64, issue],
                )
                .unwrap();
        }
    }

    /// An active range of `issues`, read, whose one slot is taken.
    fn active(&self, issues: &[i64]) -> i64 {
        let id = self.range(issues, "active", "secretary", None);
        self.read(id, issues);
        self.w
            .upsert_run(&RunUpsert {
                task_id: "other-1",
                project_slug: "p",
                title: Some("other work"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = 'other-1'",
                [id],
            )
            .unwrap();
        id
    }

    fn fill(&self) {
        self.w
            .transaction(|w| fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn status(&self, id: i64) -> String {
        self.w
            .conn()
            .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The listed Issues of every proposed range.
    fn proposed(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT issues_json FROM ranges WHERE status = 'proposed' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

#[test]
fn a_scan_from_before_the_start_gives_no_draft() {
    let org = Org::new();
    org.active(&[1, 2]);
    // #9 is backlog, which a scan of an earlier makibad does not say.
    org.event(
        "work_discovery_scanned",
        json!({"status": "ok", "repos": ["o/p"], "candidates": [{"repo": null, "issue": 9}]}),
    );
    org.event("dispatcher_started", json!("version"));
    org.fill();
    assert_eq!(org.proposed(), Vec::<String>::new());

    org.event(
        "work_discovery_scanned",
        json!({"status": "ok", "repos": ["o/p"], "backlog_refs": ["o/p#9"],
               "candidates": [{"repo": null, "issue": 9}, {"repo": null, "issue": 10}]}),
    );
    org.fill();
    assert_eq!(org.proposed(), vec!["[1,2,10]".to_string()]);
}

#[test]
fn an_empty_condition_draft_that_adds_nothing_is_ended_once_read() {
    let org = Org::new();
    let src = org.active(&[1, 2]);
    let draft = org.range(&[], "proposed", "makibad", Some(src));
    org.fill();
    assert_eq!(org.status(draft), "proposed", "not read yet");
    org.read(draft, &[]);
    org.fill();
    assert_eq!(org.status(draft), "ended");
}

#[test]
fn a_condition_draft_with_listed_issues_is_judged_only_once_read() {
    let org = Org::new();
    let src = org.active(&[1, 2]);
    let draft = org.range(&[1, 2], "proposed", "makibad", Some(src));
    org.fill();
    assert_eq!(
        org.status(draft),
        "proposed",
        "its condition may take more than it lists"
    );
    org.read(draft, &[1, 2, 7]);
    org.fill();
    assert_eq!(org.status(draft), "proposed", "#7 is not in the range");
}

#[test]
fn an_issue_running_in_another_project_of_the_repository_is_not_taken() {
    let org = Org::new();
    org.active(&[1, 2]);
    org.w.ensure_project("q", None, None).unwrap();
    org.w
        .upsert_run(&RunUpsert {
            task_id: "other-2",
            project_slug: "q",
            title: Some("other work"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    org.w
        .conn()
        .execute(
            r#"UPDATE runs SET issue_refs = '["q#9"]' WHERE task_id = 'other-2'"#,
            [],
        )
        .unwrap();
    org.event(
        "work_discovery_scanned",
        json!({"status": "ok", "repos": ["o/p"], "project_repos": [["p", "o/p"], ["q", "o/p"]],
               "candidates": [{"repo": null, "issue": 9}]}),
    );
    org.fill();
    assert_eq!(org.proposed(), Vec::<String>::new());
}

#[test]
fn the_triage_scan_records_each_projects_repository() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.ensure_project("scan", None, Some("https://github.com/o/scan"))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "scan",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let (dir, stop) = (dir.path().to_path_buf(), Arc::clone(&stop));
        std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
        })
    };
    w.append_event(&NewEvent {
        kind: "run_closed",
        actor: Some("makibad"),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();
    // The cap is only a hang watchdog.
    let until = Instant::now() + Duration::from_secs(60);
    let scan: Value = loop {
        let found: Option<String> = w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        if let Some(p) = found {
            break serde_json::from_str(&p).unwrap();
        }
        assert!(Instant::now() < until, "timed out waiting for a scan");
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = thread.join();
    assert_eq!(scan["project_repos"], json!([["scan", "o/scan"]]), "{scan}");
}

#[test]
fn a_draft_read_after_its_range_ended_is_ended_when_it_repeats_it() {
    let org = Org::new();
    let src = org.active(&[1, 2]);
    let draft = org.range(&[1, 2], "proposed", "makibad", Some(src));
    org.w
        .conn()
        .execute("UPDATE ranges SET status = 'ended' WHERE id = ?1", [src])
        .unwrap();
    org.read(draft, &[1, 2]);
    org.fill();
    assert_eq!(org.status(draft), "ended");
}
