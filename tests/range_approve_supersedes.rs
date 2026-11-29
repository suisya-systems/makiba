//! Issue 764: approving a range never needs a re-proposal because of an earlier range's state
//! (goal G2: the flow of work does not wait for the person's turn).
//!
//! - A range approved while another range of the same project is `active`, with no `replaces`,
//!   replaces the active one at approval: the active range ends as `replaced` (its runs go on to
//!   their own end), and the answer names it in `replaced`.
//! - A `replaces` naming a range that has already ended (an ended range, or a draft its own
//!   proposal ended) does not refuse the approval: it is ignored, the answer names it in
//!   `replaces_ignored`, and the range starts as usual (replacing the project's active range, if
//!   any).
//! - A `replaces` naming the active range is unchanged: that range ends as `replaced`, nothing is
//!   ignored. One naming a paused range while another is active ends both.
//! - Older drafts of the same project end as `replaced` at the approval (`drafts_ended`); a newer
//!   draft and a draft of another project stay `proposed`.
//!
//! No daemon runs: each test opens a state of its own with projects `p` and `q`, the person's and
//! the secretary's keys and a door on the stand-in base, seeds the ranges, and approves through the
//! door as `makiba range approve` sends it.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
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
        w.ensure_project("q", None, Some("https://github.com/o/q"))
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

    fn project(&self, slug: &str) -> i64 {
        self.w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = ?1", [slug], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// A range of project `slug` at `status` (`proposed`, `active`, `paused`, or `ended` with
    /// `ended_reason` `used_up`), naming `replaces`.
    fn range(&self, slug: &str, status: &str, replaces: Option<i64>) -> i64 {
        let approved = status != "proposed";
        let ended = (status == "ended").then_some("used_up");
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, replaces, status, ended_reason, approval_mode,
                                     approved_by, approved_at, ended_at)
                 VALUES (?1, '[5]', 1, 1, 'Do it.', 'secretary', ?2, ?3, ?4,
                         CASE WHEN ?5 THEN 'human' END, CASE WHEN ?5 THEN 'person' END,
                         CASE WHEN ?5 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END,
                         CASE WHEN ?4 IS NOT NULL THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![self.project(slug), replaces, status, ended, approved],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// A draft of `p` proposed through the door by the secretary, naming `replaces`.
    fn propose(&self, replaces: Option<i64>) -> i64 {
        self.door
            .handle(
                Some(&self.secretary),
                "range",
                json!({"action": "propose", "project": "p", "issues": [5], "at_once": 1,
                       "budget_tasks": 1, "brief_head": "Do it.", "replaces": replaces}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// The person approves range `id` on its newest complete read, under makibad's mode.
    fn approve(&self, id: i64) -> Result<Value, DoorError> {
        let read = self
            .w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": id, "complete": true, "through": 0})),
                ..Default::default()
            })
            .unwrap();
        self.door.handle(
            Some(&self.person),
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
            None,
            false,
        )
    }

    fn approved(&self, id: i64) -> Value {
        let v = self
            .approve(id)
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
        assert_eq!(v["status"], json!("active"), "{v}");
        v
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

/// Range A of `p` is active; range B of `p`, proposed with no `replaces`, is approved. A ends as
/// replaced, the answer and the notice name it, and B's `replaces` records it.
#[test]
fn an_approval_beside_an_active_range_replaces_it() {
    let org = Org::new();
    let a = org.range("p", "active", None);
    let b = org.range("p", "proposed", None);
    let v = org.approved(b);
    ended_replaced(&org, a);
    assert_eq!(ids(&v["replaced"]), vec![a], "{v}");
    assert_eq!(v["replaces_ignored"], Value::Null, "{v}");
    assert_eq!(org.state(b).2, Some(a));
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(&format!("replaced range {a}")),
        "{notices:?}"
    );
}

/// Range A of `p` ended (`used_up`); range B, naming A in `replaces`, is approved with no other
/// range active: A is ignored and said to be, nothing is replaced.
#[test]
fn a_replaces_that_has_ended_is_ignored() {
    let org = Org::new();
    let a = org.range("p", "ended", None);
    let b = org.range("p", "proposed", Some(a));
    let v = org.approved(b);
    assert_eq!(v["replaces_ignored"], json!(a), "{v}");
    assert_eq!(ids(&v["replaced"]), Vec::<i64>::new(), "{v}");
    let (status, reason, _) = org.state(a);
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("ended", Some("used_up"))
    );
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(&format!("range {a}")) && notices[0].contains("ignored"),
        "{notices:?}"
    );
}

/// The Issue's fourth case: range A of `p` is active; draft D is proposed, then draft E naming D,
/// which ends D at E's proposal. Approving E ignores D and replaces A.
#[test]
fn a_replaces_naming_a_draft_the_proposal_ended_replaces_the_active_range() {
    let org = Org::new();
    let a = org.range("p", "active", None);
    let d = org.propose(None);
    let e = org.propose(Some(d));
    ended_replaced(&org, d);
    let v = org.approved(e);
    assert_eq!(v["replaces_ignored"], json!(d), "{v}");
    assert_eq!(ids(&v["replaced"]), vec![a], "{v}");
    ended_replaced(&org, a);
    // The draft's chain is kept: E's `replaces` still names D.
    assert_eq!(org.state(e).2, Some(d));
}

/// Unchanged: range B naming the active range A replaces A, and nothing is ignored.
#[test]
fn a_replaces_naming_the_active_range_replaces_it() {
    let org = Org::new();
    let a = org.range("p", "active", None);
    let b = org.range("p", "proposed", Some(a));
    let v = org.approved(b);
    ended_replaced(&org, a);
    assert_eq!(ids(&v["replaced"]), vec![a], "{v}");
    assert_eq!(v["replaces_ignored"], Value::Null, "{v}");
    assert_eq!(org.state(b).2, Some(a));
}

/// Range A of `p` is paused and range B active; range C naming A is approved: both end as
/// replaced, and only C is active.
#[test]
fn a_replaces_naming_a_paused_range_also_replaces_the_active_one() {
    let org = Org::new();
    let a = org.range("p", "paused", None);
    let b = org.range("p", "active", None);
    let c = org.range("p", "proposed", Some(a));
    let v = org.approved(c);
    ended_replaced(&org, a);
    ended_replaced(&org, b);
    assert_eq!(ids(&v["replaced"]), vec![a, b], "{v}");
    let active: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM ranges WHERE status = 'active'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active, 1);
}

/// Older drafts of `p` end as replaced at the approval; a newer draft of `p` and a draft of `q`
/// stay proposed.
#[test]
fn older_drafts_of_the_project_end_at_the_approval() {
    let org = Org::new();
    let d1 = org.range("p", "proposed", None);
    let d2 = org.range("p", "proposed", None);
    let other = org.range("q", "proposed", None);
    let b = org.range("p", "proposed", None);
    let newer = org.range("p", "proposed", None);
    let v = org.approved(b);
    assert_eq!(ids(&v["drafts_ended"]), vec![d1, d2], "{v}");
    ended_replaced(&org, d1);
    ended_replaced(&org, d2);
    assert_eq!(org.state(other).0, "proposed");
    assert_eq!(org.state(newer).0, "proposed");
}
