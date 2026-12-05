//! Issue 1353: a curator's report is told from an earlier one by the ledger's order, not by the
//! wall clock.
//!
//! The host clock can step backwards (seen on a WSL2 host: systemd-journald's "Time jumped
//! backwards" and systemd-resolved's "Clock change detected" lines). A report written after such a
//! step carries an `occurred_at` earlier than its launch's `created_at`, though its event id is
//! higher than the `curator_counted` written with the launch. The pass runs in this process on the
//! stub base: no daemon, no terminal, no wall-clock wait.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::curator::{Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::params;
use serde_json::json;
use std::collections::BTreeMap;

const ORG: &str = "org";
const SPAWN: &str = "c-s1";
const LIMIT_NOTICE: &str = "The curator was ended after its time limit%";

struct Fixture {
    _dir: tempfile::TempDir,
    knowledge: tempfile::TempDir,
    w: StateWriter,
    base: Stub,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let knowledge = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    Fixture {
        _dir: dir,
        knowledge,
        w,
        base: Stub::new(),
    }
}

impl Fixture {
    /// A message of the curator to the secretary, as the door records a `send`, its event stamped
    /// `at` (an SQL time expression).
    fn report(&self, at: &str) {
        let stamp: String = self
            .w
            .conn()
            .query_row(&format!("SELECT {at}"), [], |r| r.get(0))
            .unwrap();
        let event = self
            .w
            .append_event(&NewEvent {
                kind: "message_sent",
                actor: Some("curator"),
                occurred_at: Some(&stamp),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                 VALUES (?1, 'curator', 'secretary', 'message', NULL, 'Curation cycle done.')",
                [event],
            )
            .unwrap();
    }

    /// The curator launch as `curator::pass` writes it (the row and its `curator_counted`),
    /// verified, and its live terminal.
    fn launch(&self) {
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (spawn_id, agent, brief, worktree, stage, role, verified_at)
                 VALUES (?1, 'fake', 'b', ?2, 'verified', 'curator',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![SPAWN, self.knowledge.path().display().to_string()],
            )
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind: "curator_counted",
                actor: Some("makibad"),
                payload: Some(&json!({
                    "spawn_id": SPAWN,
                    "knowledge": self.knowledge.path().display().to_string(),
                    "notes": [],
                })),
                ..Default::default()
            })
            .unwrap();
        self.base
            .launch(&LaunchSpec {
                argv: vec!["x".into()],
                cwd: self.knowledge.path().into(),
                name: "curator".into(),
                tags: BTreeMap::from([
                    ("makiba.role".to_string(), "curator".to_string()),
                    ("makiba.org".to_string(), ORG.to_string()),
                    ("makiba.spawn".to_string(), SPAWN.to_string()),
                ]),
                env: Default::default(),
                unset: vec![],
            })
            .unwrap();
    }

    fn pass(&self) {
        let mut c = Curator::new(ORG, self.knowledge.path().into(), TIMEOUT, "fake".into());
        c.pass(&self.w, &self.base).unwrap();
    }

    fn curators(&self) -> usize {
        self.base.list().unwrap().len()
    }

    fn limit_notices(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages
                 WHERE sender = 'makibad' AND kind = 'notice' AND body LIKE ?1",
                [LIMIT_NOTICE],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The launch's verification made older than its time limit.
    fn age_past_the_limit(&self) {
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET verified_at =
                   strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour') WHERE spawn_id = ?1",
                [SPAWN],
            )
            .unwrap();
    }
}

/// The report written after the clock stepped back: stamped before the launch was added.
const STEPPED_BACK: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-10 seconds')";
/// A report written before the clock stepped back: stamped after the launch that follows it.
const STEPPED_AHEAD: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 seconds')";

#[test]
fn a_report_stamped_before_its_launch_by_a_clock_step_ends_the_curator() {
    let f = fixture();
    f.launch();
    f.report(STEPPED_BACK);
    f.pass();
    assert_eq!(f.curators(), 0, "the reported curator was ended");
    assert_eq!(f.limit_notices(), 0);
}

#[test]
fn a_report_stamped_before_its_launch_is_not_ended_at_the_time_limit() {
    let f = fixture();
    f.launch();
    f.report(STEPPED_BACK);
    f.age_past_the_limit();
    f.pass();
    assert_eq!(f.curators(), 0);
    assert_eq!(f.limit_notices(), 0, "ended for its report, not its limit");
}

#[test]
fn a_report_recorded_before_the_launch_does_not_end_the_curator_whatever_its_stamp() {
    let f = fixture();
    // The previous cycle's report: before this launch in the ledger, but stamped after it, as when
    // the clock stepped back between the two.
    f.report(STEPPED_AHEAD);
    f.launch();
    f.pass();
    assert_eq!(
        f.curators(),
        1,
        "a report of an earlier cycle is not this curator's"
    );
    assert_eq!(f.limit_notices(), 0);
}
