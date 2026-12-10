//! Issue 1793: makibad drafts the successor of a range by itself when 3 or fewer of its admitted
//! candidates are left, once per range, and the draft changes nothing until the person approves
//! it with `makiba range approve <id>`.
//!
//! - The draft is a `proposed` range by makibad that replaces the range, with the same condition,
//!   budget, slots and brief head, every Issue the range still holds (admitted, or left out only
//!   for now) and then the triage's Issues the range does not hold (Issue 1858); its `range_proposed` names the range in `successor_of`. makibad tells the
//!   secretary, naming `makiba range approve <id>`.
//! - Four admitted candidates left: no draft. Three: the draft. It is written once per range, also
//!   after it was replaced or ended; not while another ordinary proposal of the project waits for
//!   the person (that proposal's end lets the next fill draft, with no read or dispatch between);
//!   a skip counts at once; a triage lane and a list with nothing left get none.
//! - Until the person's approval the draft dispatches nothing and the range runs on unchanged;
//!   the secretary cannot approve it, the person's approval makes it active and ends the range as
//!   `replaced`.
//!
//! No daemon: the ranges' rows are written as `makibad` writes them, `belt::fill` runs in this
//! process, and the door is called in this process on the stand-in base with the person's and the
//! secretary's keys. `gh` is a stand-in that refuses every call, so no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

const HEAD: &str = "Brief head of the range.";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folders the tests share and a `gh` that refuses every call.
fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 2\n",
        );
        for d in ["repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
}

/// A candidate row of a read: the Issue, admitted or the reason it is left out.
#[derive(Clone, Copy)]
enum Cand {
    In(i64),
    Out(i64, &'static str),
}

/// The terms of a range written by hand.
struct Terms {
    issues: Vec<i64>,
    takes: &'static str,
    at_once: i64,
    budget: i64,
    hours: Option<f64>,
    fixes: i64,
    follow_ups: &'static str,
    design_ahead: bool,
    /// The extra fields of its `range_proposed` (model, design_first, lane).
    proposed: Value,
}

impl Terms {
    fn list(issues: &[i64], at_once: i64) -> Terms {
        Terms {
            issues: issues.to_vec(),
            takes: "",
            at_once,
            budget: 20,
            hours: None,
            fixes: 3,
            follow_ups: "inside",
            design_ahead: false,
            proposed: json!({}),
        }
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            secretary,
            project,
        };
        // Issue 1858: a draft needs an Issue the range does not hold.
        org.scan(&[90]);
        org
    }

    /// A triage scan of the project's repository whose candidates are `issues`.
    fn scan(&self, issues: &[i64]) {
        let candidates: Vec<Value> = issues
            .iter()
            .map(|n| json!({"repo": null, "issue": n}))
            .collect();
        self.event(
            "work_discovery_scanned",
            json!({"status": "ok", "repos": ["o/p"], "candidates": candidates}),
        );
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

    /// A range of `terms` in `status`, proposed by the secretary (and approved by the person when
    /// active), with its `range_proposed`.
    fn range(&self, t: &Terms, status: &str) -> i64 {
        let approved = status != "proposed";
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, takes, at_once, budget_tasks,
                                     budget_hours, budget_fixes, brief_head, proposed_by, status,
                                     follow_ups, design_ahead, approval_mode, approved_by,
                                     approved_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'secretary', ?9, ?10, ?11,
                         CASE WHEN ?12 THEN 'human' END, CASE WHEN ?12 THEN 'person' END,
                         CASE WHEN ?12 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![
                    self.project,
                    json!(t.issues).to_string(),
                    t.takes,
                    t.at_once,
                    t.budget,
                    t.hours,
                    t.fixes,
                    HEAD,
                    status,
                    t.follow_ups,
                    t.design_ahead,
                    approved
                ],
            )
            .unwrap();
        let id = self.w.conn().last_insert_rowid();
        let mut proposed = json!({"range_id": id, "project": "p", "replaces": null,
                                  "replaces_ignored": null, "design_first": false});
        for (k, v) in t.proposed.as_object().unwrap() {
            proposed[k] = v.clone();
        }
        self.event("range_proposed", proposed);
        id
    }

    /// An active range of `terms` with a complete read since its approval holding `cands`.
    fn active(&self, t: &Terms, cands: &[Cand]) -> i64 {
        let id = self.range(t, "active");
        let approved = self.event("range_approved", json!({"range_id": id}));
        self.read(id, Some(approved), cands);
        id
    }

    /// A complete read of range `id` holding `cands`, in that order; its event id.
    fn read(&self, id: i64, activation: Option<i64>, cands: &[Cand]) -> i64 {
        let read = self.event(
            "range_read",
            json!({"range_id": id, "complete": true, "activation": activation}),
        );
        self.w
            .conn()
            .execute("DELETE FROM range_candidates WHERE range_id = ?1", [id])
            .unwrap();
        for (pos, c) in cands.iter().enumerate() {
            let (issue, why) = match *c {
                Cand::In(n) => (n, None),
                Cand::Out(n, why) => (n, Some(why)),
            };
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                                                   body, admitted, left_out_why)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        id,
                        read,
                        pos as i64,
                        issue,
                        format!("Issue {issue}"),
                        format!("Body of {issue}."),
                        why.is_none(),
                        why
                    ],
                )
                .unwrap();
        }
        read
    }

    fn fill(&self) -> Vec<String> {
        self.w
            .transaction(|w| fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"))
    }

    /// The run of task `task` is closed as completed.
    fn complete(&self, task: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
                [task],
            )
            .unwrap();
    }

    /// A run at work in range `id` that is none of its candidates: it holds one of its slots.
    fn busy(&self, id: i64, task: &str) {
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
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, id],
            )
            .unwrap();
    }

    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    fn person(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), "range", args, None, false)
    }

    /// The secretary's proposal of a range of `issues` in the project; its id.
    fn propose(&self, issues: &[i64]) -> i64 {
        self.secretary(
            json!({"action": "propose", "project": "p", "issues": issues,
                              "at_once": 1, "budget_tasks": 1, "brief_head": "Another head."}),
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    fn end(&self, id: i64) {
        self.secretary(json!({"action": "end", "id": id}))
            .unwrap_or_else(|e| panic!("end {id}: {e:?}"));
    }

    /// The person approves range `id` on its read `read`, under makibad's mode.
    fn approve(&self, id: i64, read: i64) -> Value {
        self.person(json!({"action": "approve", "id": id, "read": read,
                           "approval_mode": makiba::daemon::gate::merge_approval_mode()}))
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"))
    }

    /// The ranges whose `range_proposed` names `source` in `successor_of`.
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

    /// The one draft of `source`.
    fn draft_of(&self, source: i64) -> i64 {
        let d = self.drafts_of(source);
        assert_eq!(d.len(), 1, "one draft of range {source}: {d:?}");
        d[0]
    }

    /// The notices to the secretary that name `makiba range approve <draft>`.
    fn notices_naming(&self, draft: i64) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        let all: Vec<String> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let cmd = format!("makiba range approve {draft}");
        all.into_iter().filter(|b| b.contains(&cmd)).collect()
    }

    /// Every range of the project that is `proposed`.
    fn proposed(&self) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT id FROM ranges WHERE status = 'proposed' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The columns of range `id` that say what it is and where it stands.
    fn row(&self, id: i64) -> Value {
        self.conn()
            .query_row(
                "SELECT json_object('issues', json(issues_json), 'takes', takes,
                        'at_once', at_once, 'budget_tasks', budget_tasks,
                        'budget_hours', budget_hours, 'budget_fixes', budget_fixes,
                        'brief_head', brief_head, 'replaces', replaces,
                        'proposed_by', proposed_by, 'status', status,
                        'ended_reason', ended_reason, 'follow_ups', follow_ups,
                        'design_ahead', design_ahead, 'approved_at', approved_at)
                 FROM ranges WHERE id = ?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .map(|s| serde_json::from_str(&s).unwrap())
            .unwrap()
    }

    /// The `range_proposed` payload of range `id`.
    fn proposal(&self, id: i64) -> Value {
        self.conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'range_proposed'
                   AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id LIMIT 1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .map(|s| serde_json::from_str(&s).unwrap())
            .unwrap()
    }

    /// The tasks dispatched in range `id`.
    fn dispatched_in(&self, id: i64) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.task_id') FROM events
                 WHERE kind = 'belt_dispatched'
                   AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([id], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

/// The range of the first test: five admitted, one waiting for #1, one at a time, with every term
/// set apart from its default.
fn five(org: &Org) -> i64 {
    let t = Terms {
        issues: vec![1, 2, 3, 4, 5, 6],
        takes: "label:belt",
        at_once: 1,
        budget: 9,
        hours: Some(5.0),
        fixes: 2,
        follow_ups: "inside",
        design_ahead: true,
        proposed: json!({"model": "opus", "design_first": true}),
    };
    org.active(
        &t,
        &[
            Cand::In(1),
            Cand::In(2),
            Cand::In(3),
            Cand::In(4),
            Cand::In(5),
            Cand::Out(6, "waits_for #1"),
        ],
    )
}

#[test]
fn the_draft_comes_at_three_left_with_the_ranges_terms_and_a_notice() {
    let org = Org::new();
    let src = five(&org);

    assert_eq!(org.fill(), vec![format!("r{src}-1")]);
    assert!(
        org.drafts_of(src).is_empty(),
        "four admitted left: no draft yet"
    );
    assert_eq!(org.proposed(), Vec::<i64>::new(), "no proposed range");

    org.complete(&format!("r{src}-1"));
    assert_eq!(org.fill(), vec![format!("r{src}-2")]);
    let draft = org.draft_of(src);

    let row = org.row(draft);
    assert_eq!(row["status"], json!("proposed"), "{row}");
    assert_eq!(row["proposed_by"], json!("makibad"), "{row}");
    assert_eq!(row["replaces"], json!(src), "{row}");
    assert_eq!(row["issues"], json!([3, 4, 5, 6, 90]), "{row}");
    let old = org.row(src);
    for k in [
        "takes",
        "at_once",
        "budget_tasks",
        "budget_hours",
        "budget_fixes",
        "brief_head",
        "follow_ups",
        "design_ahead",
    ] {
        assert_eq!(row[k], old[k], "{k}: the draft {row}, the range {old}");
    }
    let p = org.proposal(draft);
    assert_eq!(p["successor_of"], json!(src), "{p}");
    assert_eq!(p["replaces"], json!(src), "{p}");
    assert_eq!(p["model"], json!("opus"), "{p}");
    assert_eq!(p["design_first"], json!(true), "{p}");
    assert!(p.get("lane").is_none_or(Value::is_null), "{p}");

    let told = org.notices_naming(draft);
    assert_eq!(told.len(), 1, "one notice to the secretary: {told:?}");
    assert!(told[0].contains(&format!("range {src}")), "{}", told[0]);
}

#[test]
fn a_read_that_leaves_three_or_fewer_drafts_with_no_dispatch() {
    let org = Org::new();
    let src = org.active(&Terms::list(&[1, 2], 1), &[Cand::In(1), Cand::In(2)]);
    org.busy(src, "other-1");
    assert!(org.fill().is_empty(), "the one slot is taken");
    let draft = org.draft_of(src);
    assert_eq!(org.row(draft)["issues"], json!([1, 2, 90]));
    assert_eq!(org.notices_naming(draft).len(), 1);
}

#[test]
fn a_pending_proposal_holds_the_draft_until_it_ends() {
    let org = Org::new();
    let src = org.active(
        &Terms::list(&[1, 2, 3, 4, 5], 2),
        &[
            Cand::In(1),
            Cand::In(2),
            Cand::In(3),
            Cand::In(4),
            Cand::In(5),
        ],
    );
    let other = org.propose(&[9]);
    assert_eq!(org.fill().len(), 2, "two slots");
    assert_eq!(org.fill(), Vec::<String>::new(), "the slots are taken");
    assert!(
        org.drafts_of(src).is_empty(),
        "a proposal of the project waits for the person: no draft"
    );
    org.end(other);
    assert!(org.fill().is_empty(), "the slots are still taken");
    let draft = org.draft_of(src);
    assert_eq!(org.row(draft)["issues"], json!([3, 4, 5, 90]));
}

#[test]
fn a_proposal_older_than_the_approval_holds_the_draft() {
    let org = Org::new();
    let a = org.propose(&[1, 2]);
    let b = org.propose(&[7]);
    assert!(b > a);
    let read = org.read(a, None, &[Cand::In(1), Cand::In(2)]);
    let v = org.approve(a, read);
    assert_eq!(v["status"], json!("active"), "{v}");
    assert_eq!(
        org.row(b)["status"],
        json!("proposed"),
        "B outlives A's approval"
    );
    let approved: i64 = org
        .conn()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'range_approved'
               AND json_extract(payload_json, '$.range_id') = ?1",
            [a],
            |r| r.get(0),
        )
        .unwrap();
    org.read(a, Some(approved), &[Cand::In(1), Cand::In(2)]);
    org.fill();
    assert!(
        org.drafts_of(a).is_empty(),
        "B waits for the person: no draft of A"
    );
}

#[test]
fn the_draft_is_written_once_per_range() {
    let org = Org::new();
    let src = five(&org);
    for n in 1..=2 {
        org.fill();
        org.complete(&format!("r{src}-{n}"));
    }
    let draft = org.draft_of(src);
    for n in 3..=5 {
        assert_eq!(org.fill(), vec![format!("r{src}-{n}")]);
        org.complete(&format!("r{src}-{n}"));
    }
    org.fill();
    assert_eq!(
        org.drafts_of(src),
        vec![draft],
        "still one draft at none left"
    );
    assert_eq!(org.notices_naming(draft).len(), 1, "still one notice");

    let replacing = org
        .secretary(
            json!({"action": "propose", "project": "p", "issues": [6], "at_once": 1,
                          "budget_tasks": 1, "brief_head": "Another head.",
                          "replaces": draft}),
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    assert_eq!(org.row(draft)["status"], json!("ended"));
    org.end(replacing);
    org.fill();
    assert_eq!(
        org.drafts_of(src),
        vec![draft],
        "no second draft once the first is gone"
    );
}

#[test]
fn the_draft_does_nothing_until_the_person_approves_it() {
    let org = Org::new();
    let src = five(&org);
    org.fill();
    org.complete(&format!("r{src}-1"));
    org.fill();
    let draft = org.draft_of(src);
    let before = org.row(src);

    org.complete(&format!("r{src}-2"));
    assert_eq!(
        org.fill(),
        vec![format!("r{src}-3")],
        "the range dispatches on"
    );
    org.complete(&format!("r{src}-3"));
    org.fill();
    assert!(
        org.dispatched_in(draft).is_empty(),
        "the draft dispatched nothing"
    );
    assert_eq!(org.row(draft)["status"], json!("proposed"));
    assert_eq!(org.row(src), before, "the range is as it was");

    let read = org.read(draft, None, &[Cand::In(5)]);
    let refused = org.secretary(json!({"action": "approve", "id": draft, "read": read,
                                       "approval_mode": "human"}));
    assert!(
        refused.is_err(),
        "the secretary approves no range: {refused:?}"
    );
    assert_eq!(org.row(draft)["status"], json!("proposed"));

    let v = org.approve(draft, read);
    assert_eq!(v["status"], json!("active"), "{v}");
    let old = org.row(src);
    assert_eq!(old["status"], json!("ended"), "{old}");
    assert_eq!(old["ended_reason"], json!("replaced"), "{old}");
}

#[test]
fn a_skip_counts_at_once() {
    let org = Org::new();
    let src = org.active(
        &Terms::list(&[1, 2, 3, 4], 1),
        &[Cand::In(1), Cand::In(2), Cand::In(3), Cand::In(4)],
    );
    org.busy(src, "other-1");
    org.fill();
    assert!(org.drafts_of(src).is_empty(), "four left: no draft");
    org.secretary(json!({"action": "skip", "id": src, "issue": 4, "reason": "not now"}))
        .unwrap_or_else(|e| panic!("skip: {e:?}"));
    org.fill();
    let draft = org.draft_of(src);
    assert_eq!(org.row(draft)["issues"], json!([1, 2, 3, 90]));
}

#[test]
fn a_spent_budget_gets_no_draft() {
    let org = Org::new();
    let mut t = Terms::list(&[1, 2, 3, 4, 5], 1);
    t.budget = 2;
    let src = org.active(
        &t,
        &[
            Cand::In(1),
            Cand::In(2),
            Cand::In(3),
            Cand::In(4),
            Cand::In(5),
        ],
    );
    org.fill();
    org.complete(&format!("r{src}-1"));
    assert_eq!(org.fill(), vec![format!("r{src}-2")]);
    org.fill();
    assert!(
        org.drafts_of(src).is_empty(),
        "the budget is spent: only the person widens it"
    );
}

#[test]
fn a_lane_and_a_range_with_nothing_left_get_no_draft() {
    let org = Org::new();
    let mut t = Terms::list(&[], 1);
    t.proposed = json!({"lane": "triage"});
    let lane = org.active(&t, &[Cand::In(1), Cand::In(2)]);
    let list = org.active(&Terms::list(&[3], 1), &[Cand::In(3)]);
    // The only Issue the triage has is one the list range holds, and the lane does not.
    org.scan(&[3]);
    org.fill();
    org.fill();
    assert!(org.drafts_of(lane).is_empty(), "a lane gets no draft");
    assert!(
        org.drafts_of(list).is_empty(),
        "a list with nothing left gets no draft"
    );
    assert_eq!(org.proposed(), Vec::<i64>::new());
}
