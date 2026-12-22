//! Issue 2614: after `makiba move`, the curator goes on where the old machine's stopped, though
//! the knowledge folder has another path: a close with no new note launches none, and the next
//! account of the closed tasks starts after the last one given.
//!
//! The harness is tests/curator_new_notes.rs's: the daemon in this process on `Local` with the
//! test agent; `makiba move` runs as the person's command.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::Base;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
/// A hang watchdog, not a deadline: every wait is for a recorded state or event.
const WATCHDOG: Duration = Duration::from_secs(240);

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// One machine's makibad, stopped and its terminals ended when it goes.
struct Machine {
    state: PathBuf,
    knowledge: PathBuf,
    mark: PathBuf,
    base: Local,
    daemon: Option<Daemon>,
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop();
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

impl Machine {
    fn new(root: &Path) -> Machine {
        let m = Machine {
            state: root.join("state"),
            knowledge: root.join("knowledge"),
            mark: root.join("curator-pass.mark"),
            base: Local::new(),
            daemon: None,
        };
        std::fs::create_dir_all(&m.state).unwrap();
        std::fs::create_dir_all(m.knowledge.join("raw")).unwrap();
        std::fs::write(
            m.knowledge.join("steps.json"),
            json!(["working", "hang"]).to_string(),
        )
        .unwrap();
        m
    }

    fn start(&mut self) {
        // SAFETY: one test in this file; no daemon runs while it is set.
        unsafe { std::env::set_var("MAKIBA_CURATOR_PASS_MARK", &self.mark) };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.state.clone(), self.base.clone(), Arc::clone(&stop));
        let daemon =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, daemon));
    }

    fn stop(&mut self) {
        if let Some((stop, daemon)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = daemon.join();
        }
    }

    fn note(&self, name: &str) {
        std::fs::write(self.knowledge.join(format!("raw/{name}.md")), "a note").unwrap();
    }

    /// Writes with the daemon writing too: a busy database is tried again.
    fn write(&self, f: impl Fn(&StateWriter) -> Result<i64, makiba::db::Error>) -> i64 {
        let once = || {
            let w = StateWriter::open(&self.state.join("state.db"))?;
            w.transaction(|w| f(w))
        };
        let until = Instant::now() + WATCHDOG;
        loop {
            match once() {
                Ok(id) => return id,
                Err(e) => assert!(Instant::now() < until, "cannot write: {e}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A close of `task`, its event id.
    fn close(&self, task: &str) -> i64 {
        self.write(|w| {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("completed"),
                ..Default::default()
            })?;
            w.append_event(&NewEvent {
                kind: "run_closed",
                actor: Some("person"),
                payload: Some(&json!({"task_id": task})),
                run_task_id: Some(task),
                ..Default::default()
            })
        })
    }

    /// What the door writes for the curator's `send` to the secretary.
    fn report(&self) {
        self.write(|w| {
            let event = w.append_event(&NewEvent {
                kind: "message_sent",
                actor: Some("curator"),
                ..Default::default()
            })?;
            w.conn().execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                 VALUES (?1, 'curator', 'secretary', 'message', NULL, 'Curation cycle done.')",
                [event],
            )?;
            w.conn().execute(
                "UPDATE events SET payload_json = json_object('message_id', ?1) WHERE id = ?2",
                params![w.conn().last_insert_rowid(), event],
            )?;
            w.conn().execute(
                "INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
                 VALUES (?1, 'secretary', 'pending', 0)",
                [event],
            )?;
            Ok(event)
        });
    }

    fn count(&self, sql: &str) -> i64 {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
    }

    fn until(&self, what: &str, f: impl Fn(&Machine) -> bool) {
        let until = Instant::now() + WATCHDOG;
        while !f(self) {
            assert!(Instant::now() < until, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The newest close each whole curator pass answered.
    fn marks(&self) -> Vec<i64> {
        let text = std::fs::read_to_string(&self.mark).unwrap_or_default();
        let whole = text.rfind('\n').map_or("", |end| &text[..end]);
        whole
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["seen"]
                    .as_i64()
                    .unwrap()
            })
            .collect()
    }

    fn moved(&self, action: &str, file: &Path) {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["move", action, file.to_str().unwrap()])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.state.parent().unwrap())
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_KNOWLEDGE_DIR", &self.knowledge)
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "makiba move {action}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

const LAUNCHES: &str = "SELECT count(*) FROM run_launch WHERE role = 'curator'";
const VERIFIED: &str =
    "SELECT count(*) FROM run_launch WHERE role = 'curator' AND stage = 'verified'";
const GONE: &str = "SELECT count(*) FROM events
     WHERE kind = 'terminal_gone' AND json_extract(payload_json, '$.role') = 'curator'";

#[test]
fn after_a_move_the_curator_goes_on_from_the_last_report_in_another_folder() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    // SAFETY: the one test of this file, before any daemon runs.
    unsafe {
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!([AGENT, "record", "steps:steps.json"]).to_string(),
        );
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "20000");
    }
    let mut old = Machine::new(&root.join("old"));
    let mut new = Machine::new(&root.join("new"));
    drop(StateWriter::open(&old.state.join("state.db")).unwrap());

    // The old machine: one cycle on five notes, given the first close, that reported.
    let held = makibad::use_knowledge(&old.knowledge);
    for n in 0..5 {
        old.note(&format!("old-{n}"));
    }
    old.start();
    old.close("t-first");
    old.until("the curator verified", |o| o.count(VERIFIED) == 1);
    old.report();
    old.until("the reported curator ended", |o| o.count(GONE) == 1);
    old.stop();
    let file = root.join("moved.db");
    old.moved("out", &file);
    drop(held);

    // The new machine: the same notes under another path.
    let _held = makibad::use_knowledge(&new.knowledge);
    for n in 0..5 {
        new.note(&format!("old-{n}"));
    }
    new.moved("in", &file);
    new.start();
    let close = new.close("t-second");
    new.until("a pass that answered the close", |o| {
        o.marks().iter().any(|&s| s >= close)
    });
    assert_eq!(new.count(LAUNCHES), 1, "no note is new since the report");

    // Five new notes: the next curator is given the second close and the third, not the first.
    for n in 0..5 {
        new.note(&format!("new-{n}"));
    }
    new.close("t-third");
    new.until("a second curator launched", |o| o.count(LAUNCHES) == 2);
    let account = std::fs::read_to_string(new.knowledge.join("closed-tasks.md")).unwrap();
    assert!(account.contains("## t-second"), "{account}");
    assert!(account.contains("## t-third"), "{account}");
    assert!(!account.contains("## t-first"), "{account}");
}
