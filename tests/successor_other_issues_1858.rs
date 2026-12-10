//! Issue 1858: makibad drafts a successor range only when there is an Issue for it that the
//! active range does not hold.
//!
//! - "Other" Issues are the candidates of the newest triage scan for the project's repository that
//!   the range does not hold (listed, admitted, left out only for now, dispatched or skipped),
//!   that no open run names and that are not backlog. With none, no draft is made, also while the
//!   range's candidates wait for a slot. With some, the draft takes the range's waiting Issues and
//!   then the others, in the scan's order.
//! - makibad ends its own successor draft that came to hold only the range's Issues, tells the
//!   secretary, and drafts again once there is another Issue. A proposal of the secretary's stays.
//! - The triage scan records which open Issues are backlog (`backlog_refs`).
//!
//! The belt cases run `belt::fill` in this process on rows written as `makibad` writes them. The
//! scan case runs `makibad` in this process on the stand-in base. `gh` is a stand-in script, so no
//! test reaches the network.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// `issue list` of `o/scan` gives three Issues; every other list is empty; any other call fails.
const STAND_IN: &str = r#"#!/bin/sh
case "$1 $2" in "issue list"|"pr list") ;; *) echo "unexpected call: $1 $2" >&2; exit 2 ;; esac
if [ "$1 $4" = "issue github.com/o/scan" ]; then
  cat <<'EOF'
[{"number":1,"title":"One","body":"Triage: now","labels":[],"updatedAt":"2026-12-01T00:00:00Z","createdAt":"2026-12-01T00:00:00Z","milestone":null,"comments":[]},
 {"number":2,"title":"Two","body":"Triage: backlog","labels":[],"updatedAt":"2026-12-01T00:00:00Z","createdAt":"2026-12-01T00:00:00Z","milestone":null,"comments":[]},
 {"number":3,"title":"Three","body":"Text.","labels":[{"name":"backlog"}],"updatedAt":"2026-12-01T00:00:00Z","createdAt":"2026-12-01T00:00:00Z","milestone":null,"comments":[]}]
EOF
  exit 0
fi
echo '[]'
"#;

const LEDGER: &str =
    "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The shared folders: the `gh` stand-in, the goal ledger of `o/scan`, the repositories.
fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "docs", "knowledge", "goals/o"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("goals/o/scan.md"), LEDGER).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_DOOR", "none");
        }
    });
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
    project: i64,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            secretary,
            project,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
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

    /// An active range listing `issues`, one at a time, with a complete read holding `admitted`.
    fn active(&self, issues: &[i64], admitted: &[i64]) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, takes, at_once, budget_tasks,
                                     brief_head, proposed_by, status, follow_ups, approval_mode,
                                     approved_by, approved_at)
                 VALUES (?1, ?2, '', 1, 20, 'Head.', 'secretary', 'active', 'inside', 'human',
                         'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![self.project, json!(issues).to_string()],
            )
            .unwrap();
        let id = self.w.conn().last_insert_rowid();
        self.event("range_proposed", json!({"range_id": id, "project": "p"}));
        self.read(id, admitted);
        id
    }

    /// A complete read of range `id` since its approval, admitting `admitted`.
    fn read(&self, id: i64, admitted: &[i64]) {
        let approved = self.event("range_approved", json!({"range_id": id}));
        let read = self.event(
            "range_read",
            json!({"range_id": id, "complete": true, "activation": approved, "repo": "o/p"}),
        );
        self.w
            .conn()
            .execute("DELETE FROM range_candidates WHERE range_id = ?1", [id])
            .unwrap();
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

    /// A triage scan whose candidates are `refs` (`repo`, Issue), of which `backlog` are backlog.
    fn scan(&self, refs: &[(&str, i64)], backlog: &[i64]) {
        let candidates: Vec<Value> = refs
            .iter()
            .map(|(r, n)| json!({"repo": r, "issue": n}))
            .collect();
        let backlog: Vec<String> = backlog.iter().map(|n| format!("o/p#{n}")).collect();
        self.event(
            "work_discovery_scanned",
            json!({"status": "ok", "repos": ["o/p", "o/q"], "candidates": candidates,
                   "backlog_refs": backlog}),
        );
    }

    fn run(&self, task: &str, range: Option<i64>, refs: &str) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("other work"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?2, issue_refs = ?3 WHERE task_id = ?1",
                params![task, range, refs],
            )
            .unwrap();
    }

    fn fill(&self) {
        self.w
            .transaction(|w| fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn drafts_of(&self, source: i64) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.range_id') FROM events
                 WHERE kind = 'range_proposed'
                   AND json_extract(payload_json, '$.successor_of') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([source], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The listed Issues, the status and the end reason of range `id`.
    fn row(&self, id: i64) -> (Value, String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT issues_json, status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| {
                    let issues: String = r.get(0)?;
                    Ok((serde_json::from_str(&issues).unwrap(), r.get(1)?, r.get(2)?))
                },
            )
            .unwrap()
    }

    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

#[test]
fn candidates_that_wait_for_a_slot_make_no_draft() {
    let org = Org::new();
    let src = org.active(&[1856, 1857], &[1856, 1857]);
    org.run("other-1", Some(src), "[]");
    org.fill();
    assert!(org.drafts_of(src).is_empty(), "no triage scan");
    org.scan(&[("o/p", 1856), ("o/p", 1857)], &[]);
    org.fill();
    assert!(
        org.drafts_of(src).is_empty(),
        "the scan holds nothing the range does not"
    );
    assert!(org.notices().is_empty(), "{:?}", org.notices());
}

#[test]
fn the_draft_takes_the_waiting_issues_and_only_the_others_the_range_does_not_hold() {
    let org = Org::new();
    // #4 is listed and no candidate; #5 an open run of no range names; #6 is backlog.
    let src = org.active(&[1, 2, 3, 4], &[1, 2, 3]);
    org.run("other-1", Some(src), "[]");
    org.run("other-2", None, r#"["p#5"]"#);
    org.event("belt_skipped", json!({"range_id": src, "issue": 7}));
    org.event("belt_dispatched", json!({"range_id": src, "issue": 8}));
    let held = [1, 4, 5, 6, 7, 8].map(|n| ("o/p", n));
    org.scan(&held, &[6]);
    org.fill();
    assert!(org.drafts_of(src).is_empty(), "none of these is another");

    let mut refs = held.to_vec();
    refs.extend([("o/q", 20), ("o/p", 11), ("o/p", 10)]);
    org.scan(&refs, &[6]);
    org.fill();
    let drafts = org.drafts_of(src);
    assert_eq!(drafts.len(), 1, "{drafts:?}");
    assert_eq!(org.row(drafts[0]).0, json!([1, 2, 3, 11, 10]));
    let told = org.notices();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("#11, #10 from the triage"), "{}", told[0]);
}

#[test]
fn a_draft_that_came_to_hold_only_the_ranges_issues_is_ended_and_a_later_one_follows() {
    let org = Org::new();
    let src = org.active(&[1, 2], &[1, 2]);
    org.run("other-1", Some(src), "[]");
    // A proposal of the secretary's that only repeats the range, made after the draft.
    org.scan(&[("o/p", 9)], &[]);
    org.fill();
    let draft = org.drafts_of(src)[0];
    assert_eq!(org.row(draft).0, json!([1, 2, 9]));
    let own = org
        .door
        .handle(
            Some(&org.secretary),
            "range",
            json!({"action": "propose", "project": "p", "issues": [1], "at_once": 1,
                   "budget_tasks": 1, "brief_head": "Another head."}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    org.fill();
    assert_eq!(org.row(draft).1, "proposed", "#9 is not in the range");

    // The range's next read takes #9 in.
    org.read(src, &[1, 2, 9]);
    org.fill();
    assert_eq!(
        org.row(draft),
        (json!([1, 2, 9]), "ended".into(), Some("replaced".into()))
    );
    assert_eq!(org.row(own).1, "proposed", "the secretary's proposal stays");
    let told = org.notices();
    let last = told.last().unwrap();
    assert!(
        last.contains(&format!("ended draft {draft}")),
        "the secretary is told: {last}"
    );

    org.door
        .handle(
            Some(&org.secretary),
            "range",
            json!({"action": "end", "id": own}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("end: {e:?}"));
    org.scan(&[("o/p", 9), ("o/p", 10)], &[]);
    org.fill();
    let drafts = org.drafts_of(src);
    assert_eq!(drafts.len(), 2, "a successor still follows: {drafts:?}");
    assert_eq!(org.row(drafts[1]).0, json!([1, 2, 9, 10]));
}

#[test]
fn the_triage_scan_records_the_backlog_issues() {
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
    assert_eq!(
        scan["backlog_refs"],
        json!(["o/scan#2", "o/scan#3"]),
        "{scan}"
    );
}
