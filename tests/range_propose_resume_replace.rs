//! Issue 794: `propose`, `resume` and the count against `at_once` follow `approve`'s replacing
//! (Issue 764; goal G2: the flow of work does not wait for the person's turn).
//!
//! - A proposal whose `replaces` names a range that has ended is not refused: the ended range is
//!   ignored (not recorded as the one the draft replaces), and the answer names it in
//!   `replaces_ignored`. An ignored range's runs do not count against the new range.
//! - Resuming a paused range while another range of the project is active is not refused: the
//!   active one ends as `replaced` (its runs go on to their own end), the answer names it in
//!   `replaced`, and the notice to the secretary says so.
//! - Every range an approval or a resume replaced counts its runs against the new range's
//!   `at_once` (`slots.in_range` of the read surface).
//!
//! No daemon runs: each test opens a state of its own with project `p`, the person's and the
//! secretary's keys and a door on the stand-in base, seeds the ranges, and acts through the door
//! as `makiba range` sends it.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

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

    /// A range of `p` at `status` (`proposed`, `active`, `paused`, or `ended` with
    /// `ended_reason` `reason`), naming `replaces`, with `at_once` 4.
    fn range(&self, status: &str, reason: Option<&str>, replaces: Option<i64>) -> i64 {
        let approved = status != "proposed";
        let project: i64 = self
            .w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = 'p'", [], |r| r.get(0))
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, replaces, status, ended_reason, approval_mode,
                                     approved_by, approved_at, ended_at)
                 VALUES (?1, '[5]', 4, 4, 'Do it.', 'secretary', ?2, ?3, ?4,
                         CASE WHEN ?5 THEN 'human' END, CASE WHEN ?5 THEN 'person' END,
                         CASE WHEN ?5 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END,
                         CASE WHEN ?4 IS NOT NULL THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![project, replaces, status, reason, approved],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// A run of range `range` at work (`in_use`).
    fn run(&self, task: &str, range: i64) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("A task"),
                status: Some("in_use"),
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
    }

    /// The secretary proposes a draft of `p` through the door, naming `replaces`.
    fn propose(&self, replaces: Option<i64>) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.secretary),
            "range",
            json!({"action": "propose", "project": "p", "issues": [5], "at_once": 4,
                   "budget_tasks": 4, "brief_head": "Do it.", "replaces": replaces}),
            None,
            true,
        )
    }

    /// The person approves range `id` on its newest complete read, under makibad's mode.
    fn approve(&self, id: i64) -> Value {
        let read = self
            .w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": id, "complete": true, "through": 0})),
                ..Default::default()
            })
            .unwrap();
        self.door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "approve", "id": id, "read": read,
                       "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"))
    }

    /// The person resumes range `id`.
    fn resume(&self, id: i64) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.person),
            "range",
            json!({"action": "resume", "id": id}),
            None,
            false,
        )
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The range's `status`, `ended_reason` and `replaces`.
    fn state(&self, id: i64) -> (String, Option<String>, Option<i64>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason, replaces FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    /// The runs that count against range `id`'s `at_once`, as the read surface shows them.
    fn in_range(&self, id: i64) -> i64 {
        let all = read_ranges(&self.conn()).unwrap();
        let r = all
            .iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not read: {all:?}"));
        r["slots"]["in_range"]
            .as_i64()
            .unwrap_or_else(|| panic!("no slots: {r}"))
    }

    /// The bodies of makibad's notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                   AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn ended_replaced(org: &Org, id: i64) {
    let (status, reason, _) = org.state(id);
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("ended", Some("replaced")),
        "range {id}"
    );
}

fn ids(v: &Value) -> Vec<i64> {
    let mut all: Vec<i64> = v
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    all.sort();
    all
}

/// Range A of `p` has ended (`used_up`); a draft naming A in `replaces` is proposed, not refused:
/// the answer names A as ignored, the draft records no `replaces`, A stays as it ended, and the
/// draft's approval starts it.
#[test]
fn a_proposal_naming_an_ended_range_is_not_refused() {
    let org = Org::new();
    let a = org.range("ended", Some("used_up"), None);
    let v = org
        .propose(Some(a))
        .unwrap_or_else(|e| panic!("propose naming ended range {a}: {e:?}"));
    assert_eq!(v["status"], json!("proposed"), "{v}");
    assert_eq!(v["replaces_ignored"], json!(a), "{v}");
    let b = v["id"].as_i64().unwrap();
    assert_eq!(org.state(b).2, None, "the ignored range is not recorded");
    assert_eq!(
        org.state(a),
        ("ended".to_string(), Some("used_up".to_string()), None)
    );
    let v = org.approve(b);
    assert_eq!(v["status"], json!("active"), "{v}");
}

/// A proposal naming a range that ended as replaced (B replaced A; the person has ended B) ignores
/// A: the new range's approval does not take A's runs into its count, and B stays as it ended.
/// (A paused B would be replaced by the approval since Issue 798, and A's runs count through it.)
#[test]
fn an_ignored_range_ended_as_replaced_does_not_count_for_the_new_range() {
    let org = Org::new();
    let a = org.range("ended", Some("replaced"), None);
    org.run("t-a", a);
    let b = org.range("ended", Some("person"), Some(a));
    let v = org
        .propose(Some(a))
        .unwrap_or_else(|e| panic!("propose naming replaced range {a}: {e:?}"));
    assert_eq!(v["replaces_ignored"], json!(a), "{v}");
    let c = v["id"].as_i64().unwrap();
    org.approve(c);
    assert_eq!(
        org.state(b),
        ("ended".to_string(), Some("person".to_string()), Some(a))
    );
    assert_eq!(org.in_range(c), 0, "A's run is not C's");
    assert_eq!(org.in_range(b), 1, "A's run is still B's");
}

/// Range P of `p` is paused and range A active; the person resumes P: not refused, A ends as
/// replaced, the answer and the notice name it, and P is the one active range.
#[test]
fn a_resume_beside_an_active_range_replaces_it() {
    let org = Org::new();
    let p = org.range("paused", None, None);
    let a = org.range("active", None, None);
    let v = org
        .resume(p)
        .unwrap_or_else(|e| panic!("resume {p} beside active {a}: {e:?}"));
    assert_eq!(v["status"], json!("active"), "{v}");
    assert_eq!(ids(&v["replaced"]), vec![a], "{v}");
    ended_replaced(&org, a);
    assert_eq!(org.state(p).0, "active");
    let active: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM ranges WHERE status = 'active'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active, 1);
    let notices = org.notices();
    assert!(
        notices.iter().any(
            |n| n.contains(&format!("range {p}")) && n.contains(&format!("replaced range {a}"))
        ),
        "{notices:?}"
    );
}

/// A resume with no other range active replaces nothing, and says so with an empty list.
#[test]
fn a_resume_alone_replaces_nothing() {
    let org = Org::new();
    let p = org.range("paused", None, None);
    let v = org
        .resume(p)
        .unwrap_or_else(|e| panic!("resume {p}: {e:?}"));
    assert_eq!(ids(&v["replaced"]), Vec::<i64>::new(), "{v}");
}

/// An approval naming paused A while B is active replaces both: the runs of both count against
/// the approved range's `at_once`.
#[test]
fn an_approval_replacing_two_ranges_counts_both_runs() {
    let org = Org::new();
    let a = org.range("paused", None, None);
    let b = org.range("active", None, None);
    org.run("t-a", a);
    org.run("t-b", b);
    let c = org.range("proposed", None, Some(a));
    let v = org.approve(c);
    assert_eq!(ids(&v["replaced"]), vec![a, b], "{v}");
    assert_eq!(org.in_range(c), 2);
}

/// A resume that replaces the active range counts that range's runs against its own `at_once`.
#[test]
fn a_resume_counts_the_runs_of_the_range_it_replaced() {
    let org = Org::new();
    let p = org.range("paused", None, None);
    let a = org.range("active", None, None);
    org.run("t-p", p);
    org.run("t-a", a);
    org.resume(p)
        .unwrap_or_else(|e| panic!("resume {p} beside active {a}: {e:?}"));
    assert_eq!(org.in_range(p), 2);
}
