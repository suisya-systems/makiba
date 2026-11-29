//! Issue 665: a range that ends or pauses reaches the secretary as a notice, and the person as a
//! pending entry where only the person can act on it (goal G1: the person deals with the
//! secretary only).
//!
//! - Every end of a range (`budget_tasks`, `budget_hours`, `used_up`, the person's end,
//!   `scan_error`) is one notice from `makibad` to the secretary, naming the range, the reason and
//!   what of it is still running. The secretary's own end is not told back to it.
//! - An end that needs the person's act is that notice's stop, a pending entry of the kind
//!   `makibad` writes for a belt stop (escalated, no run, `by` `makibad`): a `scan_error` end (line
//!   `ended`) and a budget end with an Issue left inside (line `budget`).
//! - `makibad`'s pause (two failed launches, two refused pull requests) is such a stop (line
//!   `pause`) and its notice is the pause's one notice; the resume or the end withdraws it.
//! - The person's pause is one notice and no entry; the secretary's pause neither.
//!
//! No daemon runs: each test opens a state of its own with a project `p` (GitHub `o/p`), the
//! person's and the secretary's keys and a door on the stand-in base, seeds an active range
//! approved by the person, and drives the cause through the code that makes it: the belt's fill,
//! the belt's read pass, the launch verification pass, the door.

mod common;

use makiba::base::BaseDenies;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// The `gh` stand-in the gate reads a pull request with: `gh pr view <n> ...` prints the file
/// `pr-<n>.json` of `$FAKE_GH_DIR`, anything else prints `[]`.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; num="$3"
if [ "$what" = "pr view" ] && [ -e "$FAKE_GH_DIR/pr-$num.json" ]; then
  cat "$FAKE_GH_DIR/pr-$num.json"
else
  echo '[]'
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in, its answers and an empty folder of clones.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            secretary,
        }
    }

    /// An active range of project `slug` approved by the person `hours_ago` hours ago, with
    /// `budget_tasks` and `budget_hours`; with `read`, a complete read of it after the approval.
    fn range(
        &self,
        slug: &str,
        budget: i64,
        hours: Option<i64>,
        hours_ago: i64,
        read: bool,
    ) -> i64 {
        let project: i64 = self
            .w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = ?1", [slug], |r| {
                r.get(0)
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, budget_hours,
                                     brief_head, proposed_by, status, approval_mode, approved_by,
                                     approved_at)
                 VALUES (?1, '[5, 6]', 2, ?2, ?3, 'Do it.', 'secretary', 'active', 'human',
                         'person', strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?4))",
                params![project, budget, hours, format!("-{hours_ago} hours")],
            )
            .unwrap();
        let id = self.w.conn().last_insert_rowid();
        let approved = self.event("range_approved", json!({"range_id": id}));
        if read {
            self.event(
                "range_read",
                json!({"range_id": id, "complete": true, "through": approved,
                       "activation": approved, "candidate_refs": ""}),
            );
        }
        id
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

    /// A run of range `range` for Issue `issue`, task `r<range>-<issue>`, at `status`.
    fn run(&self, range: i64, issue: i64, status: &str) -> String {
        let task = format!("r{range}-{issue}");
        let r = format!("p#{issue}");
        self.w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: "p",
                title: Some("A task"),
                status: Some(status),
                issue_refs: Some(&[r.as_str()]),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, range],
            )
            .unwrap();
        task
    }

    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn person(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    fn secretary(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// Every message row, oldest first: (sender, recipient, kind, body).
    fn messages(&self) -> Vec<(String, String, String, String)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT sender, recipient, kind, body FROM messages ORDER BY id")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The bodies of `makibad`'s notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        self.messages()
            .into_iter()
            .filter(|(s, r, k, _)| s == "makibad" && r == "secretary" && k == "notice")
            .map(|(_, _, _, b)| b)
            .collect()
    }

    /// The pending entries of range `id`: (id, run id, status, context).
    fn entries(&self, id: i64) -> Vec<(i64, Option<i64>, String, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT id, run_id, status, context_json FROM pending
                 WHERE json_extract(context_json, '$.range_id') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([id], |r| {
            let context: String = r.get(3)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                serde_json::from_str(&context).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The range's `status` and `ended_reason`.
    fn state(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }
}

/// The notices written since `before` notices.
fn new_notices(org: &Org, before: usize) -> Vec<String> {
    org.notices()[before..].to_vec()
}

fn contains(body: &str, parts: &[String]) {
    for p in parts {
        assert!(body.contains(p.as_str()), "{p:?} is not in {body:?}");
    }
}

/// The one entry of range `id`, checked to be a stop `makibad` wrote for the person: escalated, of
/// no run, of line `line`, recommended answer `none`. Its id.
fn the_stop(org: &Org, id: i64, line: &str) -> i64 {
    let entries = org.entries(id);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (entry, run, status, context) = &entries[0];
    assert_eq!(status, "escalated", "{entries:?}");
    assert_eq!(*run, None, "{entries:?}");
    assert_eq!(context["stop_line"], json!(line), "{context}");
    assert_eq!(context["by"], json!("makibad"), "{context}");
    assert_eq!(context["recommend_answer"], json!("none"), "{context}");
    *entry
}

#[test]
fn an_end_by_budget_tasks_is_one_notice_and_no_entry() {
    let org = Org::new();
    let id = org.range("p", 1, None, 0, true);
    org.run(id, 5, "completed");
    let before = org.notices().len();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("budget_tasks".into())));
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[
            format!("Range {id} of project p ended (budget_tasks)"),
            "Nothing of it is still running.".into(),
        ],
    );
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
    org.fill();
    assert_eq!(org.notices().len(), before + 1, "{:?}", org.notices());
}

#[test]
fn an_end_by_budget_hours_is_one_notice_and_no_entry() {
    let org = Org::new();
    let id = org.range("p", 5, Some(1), 2, true);
    let before = org.notices().len();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("budget_hours".into())));
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[format!("Range {id} of project p ended (budget_hours)")],
    );
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn an_end_with_nothing_left_is_one_notice_and_no_entry() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let before = org.notices().len();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("used_up".into())));
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[format!("Range {id} of project p ended (used_up)")],
    );
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn the_persons_end_is_one_notice_naming_what_still_runs() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let task = org.run(id, 5, "in_use");
    let before = org.messages().len();
    org.person(
        "range",
        json!({"action": "end", "id": id, "reason": "enough"}),
    )
    .unwrap_or_else(|e| panic!("end: {e:?}"));
    assert_eq!(org.state(id), ("ended".into(), Some("person".into())));
    let all = org.messages();
    assert_eq!(all.len(), before + 1, "{all:?}");
    let (sender, recipient, kind, body) = &all[before];
    assert_eq!(
        (sender.as_str(), recipient.as_str(), kind.as_str()),
        ("makibad", "secretary", "notice")
    );
    contains(
        body,
        &[
            format!("Range {id} of project p ended (person): enough."),
            format!("Still running: {task} (in_use)."),
        ],
    );
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn the_secretarys_end_is_not_told() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let before = org.messages().len();
    org.secretary("range", json!({"action": "end", "id": id}))
        .unwrap_or_else(|e| panic!("end: {e:?}"));
    assert_eq!(org.state(id), ("ended".into(), Some("secretary".into())));
    assert_eq!(org.messages().len(), before, "{:?}", org.messages());
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn an_end_by_scan_error_is_one_notice_and_an_entry_for_the_person() {
    let org = Org::new();
    // A project with no GitHub name and no clone: its read fails for good.
    org.w.ensure_project("q", None, None).unwrap();
    let id = org.range("q", 5, None, 0, false);
    let before = org.notices().len();
    let clones = tempfile::tempdir().unwrap();
    let mut b = Belt::from_env(clones.path().to_path_buf());
    let start = Instant::now();
    while org.state(id).0 != "ended" {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the range did not end: {:?}",
            org.state(id)
        );
        org.w
            .transaction(|w| b.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(org.state(id), ("ended".into(), Some("scan_error".into())));
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    let entry = the_stop(&org, id, "ended");
    contains(
        &told[0],
        &[
            format!("pending entry {entry}"),
            format!("Range {id} of project q ended (scan_error)"),
        ],
    );
}

#[test]
fn two_failed_launches_pause_as_one_notice_and_an_entry_the_resume_withdraws() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    // Two launches taken for a project with no clone: preparing each fails.
    for (n, issue) in [5, 6].into_iter().enumerate() {
        let task = org.run(id, issue, "queued");
        let spawn = format!("s{n}");
        org.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'fake', 'b', '/w', 'planned')",
                params![task, spawn],
            )
            .unwrap();
        org.event("run_taken", json!({"spawn_id": spawn}));
    }
    let before = org.notices().len();
    let state = org.db.parent().unwrap().to_path_buf();
    org.w
        .transaction(|w| Prepare::new(Places::from_env(&state), BaseDenies::default()).pass(w))
        .unwrap_or_else(|e| panic!("prepare: {e:?}"));
    assert_eq!(org.state(id).0, "paused");
    let entry = the_stop(&org, id, "pause");
    let told: Vec<String> = new_notices(&org, before)
        .into_iter()
        .filter(|b| b.contains("paused"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[
            format!("pending entry {entry}"),
            format!("Range {id} of project p is paused by makibad"),
            format!("makiba range resume {id}"),
        ],
    );
    org.person("range", json!({"action": "resume", "id": id}))
        .unwrap_or_else(|e| panic!("resume: {e:?}"));
    assert_eq!(org.state(id).0, "active");
    let entries = org.entries(id);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].2, "withdrawn", "{entries:?}");
    assert_eq!(
        entries[0].3["withdrawn_by"],
        json!("makibad"),
        "{entries:?}"
    );
}

/// Let the stand-in show pull request `pr` open at `head`, and record it for `task`.
fn open_pr(org: &Org, task: &str, pr: i64, head: &str) {
    std::fs::write(
        init().join("answers").join(format!("pr-{pr}.json")),
        json!({"number": pr, "url": format!("https://github.com/o/p/pull/{pr}"),
               "baseRefName": "main", "headRefOid": head, "state": "OPEN",
               "mergedAt": null, "title": "A change"})
        .to_string(),
    )
    .unwrap();
    org.secretary(
        "pr",
        json!({"state": "opened", "repo": "o/p", "pr": pr, "head": head, "task": task}),
    )
    .unwrap_or_else(|e| panic!("pr: {e:?}"));
}

#[test]
fn two_refused_pull_requests_pause_as_one_notice_and_an_entry_the_end_withdraws() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let before = org.notices().len();
    for (pr, issue, c) in [(66501, 5, 'a'), (66502, 6, 'b')] {
        let task = org.run(id, issue, "in_use");
        let head = c.to_string().repeat(40);
        open_pr(&org, &task, pr, &head);
        let v = org
            .person("gate", json!({"repo": "o/p", "pr": pr, "head": head}))
            .unwrap_or_else(|e| panic!("gate: {e:?}"));
        assert_eq!(v["allow"], json!(false), "{v}");
    }
    assert_eq!(org.state(id).0, "paused");
    let pauses: Vec<_> = org
        .entries(id)
        .into_iter()
        .filter(|e| e.3["stop_line"] == json!("pause"))
        .collect();
    assert_eq!(pauses.len(), 1, "{pauses:?}");
    let entry = pauses[0].0;
    assert_eq!(pauses[0].2, "escalated", "{pauses:?}");
    assert_eq!(pauses[0].1, None, "{pauses:?}");
    let told: Vec<String> = new_notices(&org, before)
        .into_iter()
        .filter(|b| b.contains("paused"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    contains(&told[0], &[format!("pending entry {entry}")]);

    let before = org.notices().len();
    org.person("range", json!({"action": "end", "id": id}))
        .unwrap_or_else(|e| panic!("end: {e:?}"));
    let pause = org.entries(id).into_iter().find(|e| e.0 == entry).unwrap();
    assert_eq!(pause.2, "withdrawn", "{pause:?}");
    assert_eq!(pause.3["withdrawn_by"], json!("makibad"), "{pause:?}");
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[format!("Range {id} of project p ended (person)")],
    );
}

#[test]
fn the_persons_pause_is_one_notice_and_no_entry() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let before = org.notices().len();
    org.person("range", json!({"action": "pause", "id": id}))
        .unwrap_or_else(|e| panic!("pause: {e:?}"));
    assert_eq!(org.state(id).0, "paused");
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(&told[0], &["paused".into(), format!("range {id}")]);
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn the_secretarys_pause_is_neither_told_nor_an_entry() {
    let org = Org::new();
    let id = org.range("p", 5, None, 0, true);
    let before = org.messages().len();
    org.secretary(
        "range",
        json!({"action": "pause", "id": id, "reason": "hold"}),
    )
    .unwrap_or_else(|e| panic!("pause: {e:?}"));
    assert_eq!(org.state(id).0, "paused");
    assert_eq!(org.messages().len(), before, "{:?}", org.messages());
    assert!(org.entries(id).is_empty(), "{:?}", org.entries(id));
}

#[test]
fn a_budget_end_with_an_issue_waiting_inside_is_an_entry_for_the_person() {
    let org = Org::new();
    let id = org.range("p", 1, None, 0, true);
    org.run(id, 5, "completed");
    let read: i64 = org
        .conn()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'range_read'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    org.w
        .conn()
        .execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                           admitted, left_out_why)
             VALUES (?1, ?2, 1, 9, 'Nine', 'Depends on #8', 0, 'waits_for #8')",
            params![id, read],
        )
        .unwrap();
    let before = org.notices().len();
    org.fill();
    assert_eq!(org.state(id), ("ended".into(), Some("budget_tasks".into())));
    let entry = the_stop(&org, id, "budget");
    assert_eq!(
        org.entries(id)[0].3["key"],
        json!(format!("budget_tasks:{id}"))
    );
    let told = new_notices(&org, before);
    assert_eq!(told.len(), 1, "{told:?}");
    contains(
        &told[0],
        &[
            format!("pending entry {entry}"),
            format!("Range {id} of project p ended (budget_tasks)"),
        ],
    );
}
