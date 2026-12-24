//! Issue 2726: `makiba down` ends a running curator of this organization and revokes its key, and
//! the cycle it cuts off is taken up again.
//!
//! In process on the stand-in base: the curator launches and keys are the rows makibad writes, and
//! `Curator::pass` stands for the running `makibad`.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, Detail, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::curator::{Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::down;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The stand-in, with a base that can be stopped and whose ends can be made to fail.
#[derive(Default)]
struct Ends {
    stub: Stub,
    fail: AtomicBool,
}

impl Base for Ends {
    fn name(&self) -> &'static str {
        self.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(BaseError::Other(Detail {
                kind: "end".into(),
                message: "the test refuses the end".into(),
                hint: None,
            }));
        }
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn stop(&self) -> Result<(), BaseError> {
        Ok(())
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

struct Org {
    tmp: tempfile::TempDir,
    dir: PathBuf,
    knowledge: PathBuf,
    base: Ends,
}

/// An organization whose knowledge folder holds 5 raw notes (the threshold).
fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (dir, knowledge) = (root.join("state"), root.join("knowledge"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(knowledge.join("raw")).unwrap();
    for n in 0..5 {
        std::fs::write(knowledge.join(format!("raw/note-{n}.md")), "a note").unwrap();
    }
    drop(StateWriter::open(&dir.join("state.db")).unwrap());
    Org {
        tmp,
        dir,
        knowledge,
        base: Ends::default(),
    }
}

const NOTES: [&str; 5] = [
    "note-0.md",
    "note-1.md",
    "note-2.md",
    "note-3.md",
    "note-4.md",
];

const CUT_NOTICES: &str = "SELECT count(*) FROM messages
     WHERE sender = 'makibad' AND recipient = 'secretary' AND kind = 'notice'
       AND body LIKE 'makiba down cut off the curator''s cycle%'";
const NOTICES: &str = "SELECT count(*) FROM messages WHERE kind = 'notice'";
const LIVE_KEYS: &str = "SELECT count(*) FROM agents WHERE role = 'curator' AND revoked_at IS NULL";
const LAUNCHES: &str = "SELECT count(*) FROM run_launch WHERE role = 'curator'";

impl Org {
    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.writer()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn text(&self, sql: &str) -> String {
        self.writer()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    /// A terminal of the curator of launch `spawn` of the organization `org`.
    fn terminal(&self, name: &str, org: &str, spawn: &str) {
        self.base
            .launch(&LaunchSpec {
                argv: vec!["curator".into()],
                cwd: self.tmp.path().into(),
                name: name.into(),
                tags: [
                    ("makiba.org", org),
                    ("makiba.role", "curator"),
                    ("makiba.spawn", spawn),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
                env: Default::default(),
                unset: vec![],
            })
            .unwrap();
    }

    /// The curator launch `spawn` at `stage`, with the notes it was counted on; with a key once
    /// past `settings_ready`, and a terminal when `terminal`.
    fn curator(&self, spawn: &str, stage: &str, terminal: bool) {
        let w = self.writer();
        w.conn()
            .execute(
                "INSERT INTO run_launch (spawn_id, agent, brief, worktree, stage, role, verified_at)
                 VALUES (?1, 'fake', 'b', '/k', ?2, 'curator',
                         CASE ?2 WHEN 'verified' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                [spawn, stage],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "curator_counted",
            actor: Some("makibad"),
            payload: Some(
                &json!({"spawn_id": spawn, "knowledge": self.knowledge.to_str(),
                                  "notes": NOTES, "closed_through": 0}),
            ),
            ..Default::default()
        })
        .unwrap();
        if terminal {
            w.conn()
                .execute(
                    "INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
                     VALUES ('curator', 'curator', ?1, ?1)",
                    [spawn],
                )
                .unwrap();
            self.terminal("curator", self.dir.to_str().unwrap(), spawn);
        }
    }

    /// The curator's report: what the door writes for its `send` to the secretary.
    fn report(&self) {
        let w = self.writer();
        let event = w
            .append_event(&NewEvent {
                kind: "message_sent",
                actor: Some("curator"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                 VALUES (?1, 'curator', 'secretary', 'message', NULL, 'Curation cycle done.')",
                [event],
            )
            .unwrap();
    }

    fn down(&self, opts: down::Options) -> Result<down::Summary, String> {
        down::run(&self.dir, &self.base, opts)
    }

    fn names(&self) -> Vec<String> {
        self.base
            .list()
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect()
    }

    /// The running `makibad`'s curator.
    fn makibad(&self) -> Curator {
        Curator::new(
            self.dir.to_str().unwrap(),
            self.knowledge.clone(),
            TIMEOUT,
            "fake".into(),
        )
    }

    fn pass(&self, curator: &mut Curator) {
        curator.pass(&self.writer(), &self.base).unwrap();
    }

    /// The notes the newest launch was counted on.
    fn counted(&self) -> Value {
        let payload = self.text(
            "SELECT payload_json FROM events WHERE kind = 'curator_counted' ORDER BY id DESC LIMIT 1",
        );
        serde_json::from_str::<Value>(&payload).unwrap()["notes"].clone()
    }
}

/// A pass runs at most once a second.
fn until_the_next_pass_is_due() {
    std::thread::sleep(Duration::from_millis(1100));
}

#[test]
fn down_ends_this_organizations_curator_and_records_the_cut_cycle() {
    let plain = down::Options::default();
    let all = down::Options {
        secretary: true,
        stop_base: true,
    };
    for opts in [plain, all] {
        let org = org();
        org.curator("s1", "verified", true);
        org.terminal("other", "/another/organization", "s2");

        let summary = org.down(opts).unwrap();
        assert_eq!(summary.ended, ["curator"], "{opts:?}");
        assert_eq!(org.names(), ["other"], "{opts:?}");
        assert_eq!(org.count(LIVE_KEYS), 0, "{opts:?}");
        assert_eq!(org.count(CUT_NOTICES), 1, "{opts:?}");

        org.down(opts).unwrap();
        assert_eq!(org.count(CUT_NOTICES), 1, "a second down: {opts:?}");
    }
}

#[test]
fn a_curator_that_had_reported_is_ended_with_no_notice() {
    let org = org();
    org.curator("s1", "verified", true);
    org.report();

    assert_eq!(org.down(Default::default()).unwrap().ended, ["curator"]);
    assert_eq!(org.count(LIVE_KEYS), 0);
    assert_eq!(org.count(NOTICES), 0);
}

#[test]
fn a_launch_under_way_is_failed_so_that_it_is_not_started_later() {
    let org = org();
    org.curator("s1", "settings_ready", false);

    org.down(Default::default()).unwrap();
    assert_eq!(org.text("SELECT stage FROM run_launch"), "failed");
    assert_eq!(
        org.text("SELECT failed_reason FROM run_launch"),
        "makiba down"
    );
    assert_eq!(org.count(CUT_NOTICES), 1);
}

#[test]
fn a_terminal_down_could_not_end_is_ended_by_makibad_and_the_notes_are_taken_up_again() {
    for stage in ["verified", "launched"] {
        let org = org();
        org.curator("s1", stage, true);
        org.base.fail.store(true, Ordering::SeqCst);

        let error = org.down(Default::default()).unwrap_err();
        assert!(error.contains("cannot end \"curator\""), "{stage}: {error}");
        assert_eq!(org.count(LIVE_KEYS), 0, "{stage}");
        assert_eq!(org.count(CUT_NOTICES), 1, "{stage}");

        // The end fails in the first pass too: nothing is launched beside the old terminal.
        let mut makibad = org.makibad();
        org.pass(&mut makibad);
        assert_eq!(org.count(LAUNCHES), 1, "{stage}");
        assert_eq!(org.names(), ["curator"], "{stage}");

        // Ended later, with no new close: the next cycle is launched on the same notes.
        org.base.fail.store(false, Ordering::SeqCst);
        until_the_next_pass_is_due();
        org.pass(&mut makibad);
        assert!(org.names().is_empty(), "{stage}");
        assert_eq!(org.count(LAUNCHES), 2, "{stage}");
        assert_eq!(org.counted(), json!(NOTES), "{stage}");
        assert_eq!(org.count(NOTICES), 1, "{stage}");
    }
}

#[test]
fn down_with_no_curator_writes_no_notice() {
    let org = org();

    assert!(org.down(Default::default()).unwrap().ended.is_empty());
    assert_eq!(org.count(NOTICES), 0);
}
