//! Issue 1856: a range whose only candidates left wait for an Issue its own chain already built
//! ends `used_up`, instead of staying active with nothing to start.
//!
//! On 2026-12-10 range 194 stayed active for about 7 hours with no task running: its read
//! admitted nothing, and it was kept open only by #1795 `waits_for #1782`, where #1782 had been
//! dispatched in the range, its run had closed with its pull request merged, and #1782 was still
//! OPEN on GitHub. A `waits_for #d` candidate no longer keeps an active range open when #d was
//! dispatched in the range's chain, the run of that dispatch closed with `pr_merged`, and a
//! complete read that began after that close still leaves the candidate waiting. In every other
//! case (the read began before the close, the run closed with no merge, #d was never dispatched in
//! the chain, another dependency is still waited for) the range stays active, as before.
//!
//! No daemon: the range's rows are written as `makibad` writes them and `belt::fill` is called
//! from the library, so no test reaches the network.

use makiba::daemon::belt::fill;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};

/// How the dependency's run ends in a scenario.
#[derive(Clone, Copy, PartialEq)]
enum Dep {
    /// Closed `completed` with its pull request merged.
    Merged,
    /// Closed `abandoned` with no pull request merged.
    Abandoned,
}

struct Range {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    id: i64,
    slug: String,
}

impl Range {
    /// An active range of project `slug` (GitHub `o/<slug>`), approved by the person.
    fn new(slug: &str) -> Range {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let project = w
            .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at)
                 VALUES (?1, '[1, 2, 3]', 1, 5, 'Head.', 'secretary', 'active', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [project],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        let r = Range {
            _tmp: tmp,
            w,
            id,
            slug: slug.into(),
        };
        r.event("range_approved", None, json!({"range_id": id}));
        r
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

    fn activation(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_approved'
                   AND json_extract(payload_json, '$.range_id') = ?1",
                [self.id],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Issue `issue` dispatched in the range, its run closed as `how`. Returns the id of the
    /// run's `run_closed`.
    fn built(&self, issue: i64, how: Dep) -> i64 {
        let task = format!("r{}-{issue}", self.id);
        let refs = [format!("{}#{issue}", self.slug)];
        let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
        self.w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: &self.slug,
                title: Some("built"),
                status: Some("in_use"),
                issue_refs: Some(&refs),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = ?2",
                params![self.id, task],
            )
            .unwrap();
        self.event(
            "belt_dispatched",
            Some(&task),
            json!({"range_id": self.id, "issue": issue, "task_id": task, "design_only": false}),
        );
        let status = match how {
            Dep::Merged => {
                self.event(
                    "pr_merged",
                    Some(&task),
                    json!({"task_id": task, "repo": format!("o/{}", self.slug), "pr": 100 + issue}),
                );
                "completed"
            }
            Dep::Abandoned => "abandoned",
        };
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = ?1,
                   completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE task_id = ?2",
                params![status, task],
            )
            .unwrap();
        self.event(
            "run_closed",
            Some(&task),
            json!({"task_id": task, "status": status}),
        )
    }

    /// A complete read of the range that began at event `through`, with its candidates: each
    /// `(issue, left_out_why)`, none admitted.
    fn read(&self, through: i64, left_out: &[(i64, &str)]) {
        let read = self.event(
            "range_read",
            None,
            json!({"range_id": self.id, "complete": true, "through": through,
                   "activation": self.activation(), "repo": format!("o/{}", self.slug),
                   "candidate_refs": ""}),
        );
        self.w
            .conn()
            .execute(
                "DELETE FROM range_candidates WHERE range_id = ?1",
                [self.id],
            )
            .unwrap();
        for (pos, (issue, why)) in left_out.iter().enumerate() {
            self.w
                .conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                                   admitted, left_out_why)
                     VALUES (?1, ?2, ?3, ?4, 'An Issue', 'Body.', 0, ?5)",
                    params![self.id, read, pos as i64, issue, why],
                )
                .unwrap();
        }
    }

    fn fill(&self) {
        self.w.transaction(|w| fill(w, "fake")).unwrap();
    }

    fn status(&self) -> (String, Option<String>) {
        self.w
            .conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [self.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }
}

/// Range 194's case: #1 built and merged in the range, still open, and #2 waits for it in a read
/// that began after #1's run closed. The fill ends the range `used_up` and tells the secretary.
#[test]
fn a_range_waiting_only_for_an_issue_its_chain_built_ends_used_up() {
    let r = Range::new("p1856a");
    let closed = r.built(1, Dep::Merged);
    let dispatched = format!("dispatched r{}-1", r.id);
    r.read(closed, &[(1, &dispatched), (2, "waits_for #1")]);
    r.fill();
    assert_eq!(r.status(), ("ended".into(), Some("used_up".into())));
    let told: i64 =
        r.w.conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
               AND body LIKE ?1",
                [format!("Range {} of project p1856a ended (used_up)%", r.id)],
                |x| x.get(0),
            )
            .unwrap();
    assert_eq!(told, 1, "one end notice to the secretary");
}

/// A read that began before the dependency's run closed has not seen the Issue after its merge:
/// the range stays active (as a dependency that has just landed does, before its Issue closes).
#[test]
fn a_read_from_before_the_close_keeps_the_range_open() {
    let r = Range::new("p1856b");
    let before = r.activation();
    r.built(1, Dep::Merged);
    let dispatched = format!("dispatched r{}-1", r.id);
    r.read(before, &[(1, &dispatched), (2, "waits_for #1")]);
    r.fill();
    assert_eq!(r.status(), ("active".into(), None));
}

/// A dependency whose run closed with no merge was not built: the range stays active.
#[test]
fn a_dependency_closed_without_a_merge_keeps_the_range_open() {
    let r = Range::new("p1856c");
    let closed = r.built(1, Dep::Abandoned);
    r.read(closed, &[(2, "waits_for #1")]);
    r.fill();
    assert_eq!(r.status(), ("active".into(), None));
}

/// A dependency never dispatched in the range's chain may still be worked on elsewhere: the
/// range stays active.
#[test]
fn a_dependency_the_chain_never_dispatched_keeps_the_range_open() {
    let r = Range::new("p1856d");
    let closed = r.built(1, Dep::Merged);
    let dispatched = format!("dispatched r{}-1", r.id);
    r.read(closed, &[(1, &dispatched), (2, "waits_for #9")]);
    r.fill();
    assert_eq!(r.status(), ("active".into(), None));
}

/// One candidate waits for a built Issue, another for one never dispatched, and a third for
/// the built one and for an Issue of another repository: the range stays active.
#[test]
fn any_other_wait_keeps_the_range_open() {
    let r = Range::new("p1856e");
    let closed = r.built(1, Dep::Merged);
    let dispatched = format!("dispatched r{}-1", r.id);
    r.read(
        closed,
        &[
            (1, &dispatched),
            (2, "waits_for #1"),
            (3, "waits_for #1 #9"),
        ],
    );
    r.fill();
    assert_eq!(r.status(), ("active".into(), None));

    let r = Range::new("p1856f");
    let closed = r.built(1, Dep::Merged);
    let dispatched = format!("dispatched r{}-1", r.id);
    r.read(closed, &[(1, &dispatched), (2, "waits_for #1 o/other#5")]);
    r.fill();
    assert_eq!(r.status(), ("active".into(), None));
}
