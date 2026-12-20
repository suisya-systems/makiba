//! Issue 2496: a range whose spent budget leaves a waiting task stuck is put to the person at once.
//!
//! - A range whose budget is spent, with an open task that waits (a standing merge hold or the
//!   person's merge order `after_issue`) for an Issue the range would take but for its budget, has
//!   one escalated stop of line `budget` for the person, keyed by range and Issue, written once.
//! - Only the person answers it. Their yes starts the Issue as a task of the range outside the
//!   budget, once a read begun after the yes still admits it, and the dispatcher launches it even
//!   when the worker count or the lane is full; their no changes nothing.
//! - A spent budget with no such waiting task asks nothing; a design-only candidate that waits for
//!   the waiting task itself is not asked about nor started; an ended range's question is
//!   withdrawn.
//!
//! No daemon: the range's rows are written as `makibad` writes them, `belt::fill` and
//! `Dispatch::pass` run in this process, and the door is called in this process on the stand-in
//! base. No `gh` call is made.

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folders the tests share: repositories, workplaces, documents and an empty knowledge folder.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", root.join("no-gh"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// A candidate row of a read: the Issue, whether it is admitted, why it is left out, and what it
/// waits for (a design-only candidate).
type Row = (i64, bool, Option<&'static str>, Option<&'static str>);

/// One project `slug` (GitHub `o/<slug>`) with an active range of `budget_tasks` 1 and `at_once`
/// 1 that read #1 and #2, whose task of #1 is dispatched and at work; its door.
struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    range: i64,
    activation: i64,
    task: String,
}

impl Org {
    fn new(slug: &str, lane: bool, two: Row) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at)
                 VALUES (?1, '[1, 2]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![project],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let mut org = Org {
            _tmp: tmp,
            w,
            door,
            person,
            secretary,
            slug: slug.into(),
            range,
            activation: 0,
            task: format!("r{range}-1"),
        };
        if lane {
            org.event(
                "range_proposed",
                None,
                json!({"range_id": range, "lane": "triage"}),
            );
        }
        org.activation = org.event("range_approved", None, json!({"range_id": range}));
        org.read(&[(1, true, None, None), two]);
        assert_eq!(org.fill(), vec![org.task.clone()]);
        org.w
            .conn()
            .execute(
                "UPDATE runs SET status = 'in_use' WHERE task_id = ?1",
                [&org.task],
            )
            .unwrap();
        org
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: task,
                ..Default::default()
            })
            .unwrap()
    }

    /// A complete read of the range begun now, with these candidate rows, as `record` writes it.
    fn read(&self, rows: &[Row]) {
        let through: i64 = self
            .w
            .conn()
            .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
            .unwrap();
        let read = self.event(
            "range_read",
            None,
            json!({"range_id": self.range, "complete": true, "through": through,
                   "activation": self.activation, "repo": format!("o/{}", self.slug)}),
        );
        self.w
            .conn()
            .execute(
                "DELETE FROM range_candidates WHERE range_id = ?1",
                [self.range],
            )
            .unwrap();
        for (pos, (issue, admitted, why, waits)) in rows.iter().enumerate() {
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                                   admitted, left_out_why, waits_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'Body.', ?6, ?7, ?8)",
                    params![
                        self.range,
                        read,
                        pos as i64,
                        issue,
                        format!("Issue {issue}"),
                        admitted,
                        why,
                        waits
                    ],
                )
                .unwrap();
        }
    }

    fn fill(&self) -> Vec<String> {
        self.w
            .transaction(|w| fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"))
    }

    /// The pull request #41 of the task of #1.
    fn pull_request(&self) {
        self.event(
            "pr_opened",
            Some(&self.task),
            json!({"repo": format!("o/{}", self.slug), "pr": 41, "head_oid": "a".repeat(40)}),
        );
    }

    /// The secretary's hold of the task of #1 until Issue `issue` lands.
    fn hold(&self, issue: i64) {
        self.door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "hold", "task": self.task, "after_issue": issue,
                       "reason": "it lands after the other"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("hold: {e:?}"));
    }

    fn answer(&self, key: &str, id: i64, answer: &str) -> bool {
        self.door
            .handle(
                Some(key),
                "answer",
                json!({"id": id, "answer": answer}),
                None,
                true,
            )
            .is_ok()
    }

    /// The entries of the range whose key is `budget_waits:<range>:<issue>`: id, status, context.
    fn asked(&self, issue: i64) -> Vec<(i64, String, Value)> {
        let key = format!("budget_waits:{}:{issue}", self.range);
        self.w
            .conn()
            .prepare(
                "SELECT id, status, context_json FROM pending
                 WHERE json_extract(context_json, '$.key') = ?1 ORDER BY id",
            )
            .unwrap()
            .query_map([key], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Every entry whose key starts `budget_waits:`.
    fn any_asked(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM pending
                 WHERE json_extract(context_json, '$.key') LIKE 'budget_waits:%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The one escalated entry about #2, checked.
    fn the_question(&self) -> i64 {
        let asked = self.asked(2);
        assert_eq!(asked.len(), 1, "{asked:?}");
        let (id, status, c) = &asked[0];
        assert_eq!(status, "escalated", "{c}");
        assert_eq!(c["stop_line"], "budget", "{c}");
        assert_eq!(c["by"], "makibad", "{c}");
        assert_eq!(c["to"], "person", "{c}");
        assert_eq!(c["waits_task"], json!(self.task), "{c}");
        assert_eq!(c["waits_issue"], 2, "{c}");
        *id
    }

    fn extended(&self) -> Vec<Value> {
        self.w
            .conn()
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'belt_budget_extended' ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| {
                Ok(serde_json::from_str(&r.get::<_, String>(0)?).unwrap())
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn dispatched(&self, task: &str) -> Option<Value> {
        self.w
            .conn()
            .query_row(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'belt_dispatched' AND r.task_id = ?1",
                [task],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .map(|p| serde_json::from_str(&p).unwrap())
    }

    fn taken(&self, task: &str) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                                WHERE e.kind = 'run_taken' AND r.task_id = ?1)",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }
}

const READY: Row = (2, true, None, None);

#[test]
fn a_hold_after_an_issue_left_out_for_the_budget_is_asked_once() {
    let org = Org::new("p2496a", false, READY);
    org.hold(2);
    assert_eq!(org.fill(), Vec::<String>::new());
    org.the_question();
    org.fill();
    org.fill();
    org.the_question();
}

#[test]
fn a_merge_order_after_an_issue_is_a_wait_too() {
    let org = Org::new("p2496b", false, READY);
    org.pull_request();
    org.door
        .handle(
            Some(&org.person),
            "merge",
            json!({"action": "order", "repo": "o/p2496b", "pr": 41, "after_issue": 2,
                   "reason": "#2 lands first"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("order: {e:?}"));
    org.fill();
    org.the_question();
    org.fill();
    org.the_question();
}

#[test]
fn the_persons_yes_starts_the_issue_outside_the_budget() {
    for (slug, lane) in [("p2496c", false), ("p2496d", true)] {
        let org = Org::new(slug, lane, READY);
        org.hold(2);
        org.fill();
        let id = org.the_question();
        assert!(!org.answer(&org.secretary, id, "yes"), "{slug}");
        assert_eq!(org.asked(2)[0].1, "escalated", "{slug}");
        assert!(org.extended().is_empty(), "{slug}");

        assert!(org.answer(&org.person, id, "yes"), "{slug}");
        let extended = org.extended();
        assert_eq!(extended.len(), 1, "{slug}: {extended:?}");
        assert_eq!(extended[0]["range_id"], org.range, "{slug}");
        assert_eq!(extended[0]["issue"], 2, "{slug}");
        assert_eq!(extended[0]["pending_id"], id, "{slug}");
        // Nothing starts before a read begun after the yes.
        assert_eq!(org.fill(), Vec::<String>::new(), "{slug}");
        org.read(&[(1, false, Some("dispatched"), None), READY]);
        let two = format!("r{}-2", org.range);
        assert_eq!(org.fill(), vec![two.clone()], "{slug}");
        let d = org.dispatched(&two).unwrap();
        assert_eq!(d["outside_budget"], id, "{slug}: {d}");
        assert_eq!(org.fill(), Vec::<String>::new(), "{slug}");
        // The task of #1 holds the one slot (and the lane's one): the yes starts #2 all the same.
        let taken = org
            .w
            .transaction(|w| Dispatch::new(1).pass(w))
            .unwrap_or_else(|e| panic!("dispatch: {e:?}"));
        assert_eq!(taken, vec![two.clone()], "{slug}");
        assert!(org.taken(&two), "{slug}");
    }
}

#[test]
fn a_no_leaves_the_state_as_it_is() {
    let org = Org::new("p2496e", false, READY);
    org.hold(2);
    org.fill();
    let id = org.the_question();
    let c = &org.asked(2)[0].2;
    assert!(
        c["if_no"]
            .as_str()
            .is_some_and(|s| s.starts_with("Nothing changes")),
        "{c}"
    );
    assert!(org.answer(&org.person, id, "no"));
    assert!(org.extended().is_empty());
    org.read(&[(1, false, Some("dispatched"), None), READY]);
    assert_eq!(org.fill(), Vec::<String>::new());
    assert!(org.dispatched(&format!("r{}-2", org.range)).is_none());
    let asked = org.asked(2);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].1, "answered");
}

#[test]
fn a_spent_budget_with_no_waiting_task_asks_nothing() {
    let org = Org::new("p2496f", false, READY);
    org.fill();
    org.fill();
    assert_eq!(org.any_asked(), 0);
    // A hold after an Issue the range does not hold asks nothing either.
    org.hold(7);
    org.fill();
    assert_eq!(org.any_asked(), 0);
}

#[test]
fn an_ended_range_withdraws_its_question() {
    let org = Org::new("p2496g", false, READY);
    org.hold(2);
    org.fill();
    let id = org.the_question();
    org.door
        .handle(
            Some(&org.person),
            "range",
            json!({"action": "end", "id": org.range, "reason": "enough"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("end: {e:?}"));
    assert!(!org.answer(&org.person, id, "yes"));
    assert!(org.extended().is_empty());
    org.fill();
    let asked = org.asked(2);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].1, "withdrawn", "{asked:?}");
    assert_eq!(asked[0].2["withdrawn_by"], "makibad", "{asked:?}");
}

#[test]
fn an_issue_closed_after_the_yes_is_not_started() {
    let org = Org::new("p2496h", false, READY);
    org.hold(2);
    org.fill();
    let id = org.the_question();
    assert!(org.answer(&org.person, id, "yes"));
    org.read(&[
        (1, false, Some("dispatched"), None),
        (2, false, Some("closed"), None),
    ]);
    assert_eq!(org.fill(), Vec::<String>::new());
    assert!(org.dispatched(&format!("r{}-2", org.range)).is_none());
}

#[test]
fn a_design_only_candidate_waiting_for_the_waiting_task_is_not_asked() {
    let org = Org::new("p2496i", false, (2, true, None, Some("[1]")));
    org.pull_request();
    org.hold(2);
    org.fill();
    org.fill();
    assert_eq!(org.any_asked(), 0);
}

#[test]
fn a_candidate_turned_design_only_for_the_waiting_task_after_the_yes_is_not_started() {
    let org = Org::new("p2496j", false, READY);
    org.pull_request();
    org.hold(2);
    org.fill();
    let id = org.the_question();
    assert!(org.answer(&org.person, id, "yes"));
    org.read(&[
        (1, false, Some("dispatched"), None),
        (2, true, None, Some("[1]")),
    ]);
    assert_eq!(org.fill(), Vec::<String>::new());
    assert!(org.dispatched(&format!("r{}-2", org.range)).is_none());
}
