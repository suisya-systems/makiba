//! Issue 1081: a range resume replaces the project's other paused ranges, as the approval does
//! (Issue 798), and not only its active one (Issue 794; goal G2: the flow of work does not wait
//! for the person's turn).
//!
//! - Resuming a paused range beside the project's active range and another paused one ends both
//!   as `replaced`: the answer and the notice to the secretary name both, the resumed range is the
//!   project's one live range, and the runs of both count against its `at_once` (`slots.in_range`
//!   of the read surface). A paused range of another project stays paused.
//! - Resuming a paused range beside only another paused range of the project replaces that one.
//!
//! No daemon runs: each test opens a state of its own with projects `p` and `q`, the person's key
//! and a door on the stand-in base, seeds the ranges, and acts through the door as `makiba range`
//! sends it.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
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
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.ensure_project("q", None, Some("https://github.com/o/q"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
        }
    }

    /// An approved range of project `slug` at `status` (`active` or `paused`), with `at_once` 4.
    fn range(&self, slug: &str, status: &str) -> i64 {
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
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES (?1, '[5]', 4, 4, 'Do it.', 'secretary', ?2, 'human', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![project, status],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// A run of range `range` of project `slug` at work (`in_use`).
    fn run(&self, task: &str, slug: &str, range: i64) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: slug,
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

    /// The person resumes range `id` through the door.
    fn resume(&self, id: i64) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "resume", "id": id}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("resume {id}: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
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

    /// The ranges of the project `slug` at `status`.
    fn at(&self, slug: &str, status: &str) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT g.id FROM ranges g JOIN projects p ON p.id = g.project_id
                 WHERE p.slug = ?1 AND g.status = ?2 ORDER BY g.id",
            )
            .unwrap();
        q.query_map([slug, status], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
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
    assert_eq!(
        org.state(id),
        ("ended".to_string(), Some("replaced".to_string())),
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

/// P1 is resumed beside active A, paused P2 (both of `p`) and paused Q of `q`: A and P2 end as
/// replaced and are named, Q stays paused, and the runs of A and P2 count against P1.
#[test]
fn a_resume_replaces_the_active_and_every_paused_range_of_the_project() {
    let org = Org::new();
    let a = org.range("p", "active");
    let p1 = org.range("p", "paused");
    let p2 = org.range("p", "paused");
    let other = org.range("q", "paused");
    org.run("t-a", "p", a);
    org.run("t-p1", "p", p1);
    org.run("t-p2", "p", p2);
    let v = org.resume(p1);
    assert_eq!(v["status"], json!("active"), "{v}");
    assert_eq!(ids(&v["replaced"]), vec![a, p2], "{v}");
    ended_replaced(&org, a);
    ended_replaced(&org, p2);
    assert_eq!(org.state(other), ("paused".to_string(), None));
    assert_eq!(org.at("p", "active"), vec![p1]);
    assert_eq!(org.at("p", "paused"), Vec::<i64>::new());
    let notices = org.notices();
    assert!(
        notices
            .iter()
            .any(|n| n.contains(&format!("resumed range {p1} "))
                && n.contains(&format!("replaced range {a},"))
                && n.contains(&format!("replaced range {p2},"))),
        "{notices:?}"
    );
    assert_eq!(org.in_range(p1), 3, "P1's run, A's and P2's");
}

/// P1 is resumed beside paused P2 alone (no active range): P2 ends as replaced and is named.
#[test]
fn a_resume_beside_only_a_paused_range_replaces_it() {
    let org = Org::new();
    let p1 = org.range("p", "paused");
    let p2 = org.range("p", "paused");
    let v = org.resume(p1);
    assert_eq!(ids(&v["replaced"]), vec![p2], "{v}");
    ended_replaced(&org, p2);
    assert_eq!(org.at("p", "active"), vec![p1]);
    assert_eq!(org.at("p", "paused"), Vec::<i64>::new());
}
