//! Issue 2297: a launch refused after an in-flight request of a stopped `makibad` leaves no
//! terminal of the failed run. The daemon runs in this process on `Local` (as
//! tests/launch_in_flight.rs). The wrapper answers the first `launch` call by keeping its spec and
//! ending the calling thread (the base has the request and has not started the child). A second
//! daemon starts on the same folder and its launch is refused with `spawn_failed` while no tagged
//! terminal is listed, so the launch and its run fail and the keys are revoked. Only then is the
//! kept request carried out: the terminal that appears for the failed launch is ended by a later
//! pass.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, Detail, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(30);
const TASK: &str = "t-in-flight-refused";
const SPAWN: &str = "spawn-in-flight-refused";

/// `Local`, whose first `launch` is the one the daemon dies in and whose second is refused.
#[derive(Clone)]
struct InFlight {
    local: Local,
    calls: Arc<AtomicUsize>,
    /// The request of the call the daemon died in, not yet carried out.
    kept: Arc<Mutex<Option<LaunchSpec>>>,
}

impl Base for InFlight {
    fn name(&self) -> &'static str {
        self.local.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.local.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => {
                *self.kept.lock().unwrap() = Some(spec.clone());
                std::panic::resume_unwind(Box::new("makibad died in flight".to_string()));
            }
            1 => Err(BaseError::Other(Detail {
                kind: "spawn_failed".into(),
                message: "the base could not start the child".into(),
                hint: None,
            })),
            _ => self.local.launch(spec),
        }
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.local.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.local.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.local.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.local.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.local.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.local.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.local.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.local.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.local.worker_denies()
    }
}

struct Org {
    dir: PathBuf,
    base: InFlight,
    _tmp: tempfile::TempDir,
}

/// Ends every terminal when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

fn org() -> Org {
    let agent = json!([AGENT, "record", "steps:steps.json"]).to_string();
    // SAFETY: this file has one test; nothing else runs a thread yet.
    unsafe { std::env::set_var("MAKIBA_FAKE_AGENT", agent) };
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("state");
    let work = root.join(TASK);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("steps.json"),
        json!(["working", "hang"]).to_string(),
    )
    .unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: TASK,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'document', 'fake',
                     'the brief', ?3, 'planned')",
            [TASK, SPAWN, &work.to_string_lossy()],
        )
        .unwrap();
    drop(w);
    Org {
        dir,
        base: InFlight {
            local: Local::new(),
            calls: Arc::new(AtomicUsize::new(0)),
            kept: Arc::new(Mutex::new(None)),
        },
        _tmp: tmp,
    }
}

impl Org {
    fn daemon(&self) -> JoinHandle<Result<(), String>> {
        let (dir, base) = (self.dir.clone(), self.base.clone());
        std::thread::spawn(move || makibad::run(&dir, &|| Box::new(base.clone())))
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> Option<T> {
        let conn = Connection::open_with_flags(
            self.dir.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?;
        conn.query_row(sql, [], |r| r.get(0)).ok()
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let until = Instant::now() + WAIT;
        while Instant::now() < until && !done() {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(done(), "timed out waiting for {what}");
    }

    /// Terminals of the failed launch the base lists now.
    fn tagged(&self) -> usize {
        self.base
            .list()
            .unwrap()
            .iter()
            .filter(|t| t.tags.get("makiba.spawn").map(String::as_str) == Some(SPAWN))
            .count()
    }
}

#[test]
fn a_terminal_that_appears_for_a_failed_launch_is_ended() {
    let org = org();
    let first = org.daemon();
    org.until("the first daemon to die in the launch call", || {
        first.is_finished()
    });
    let payload = first.join().expect_err("makibad ended without dying");
    assert_eq!(
        payload.downcast_ref::<String>().map(String::as_str),
        Some("makibad died in flight")
    );
    assert_eq!(org.tagged(), 0, "nothing is up yet");

    let _restarted = org.daemon();
    org.until("the refused launch to fail", || {
        org.one::<String>("SELECT stage FROM run_launch").as_deref() == Some("failed")
    });
    assert_eq!(org.tagged(), 0, "the refusal left nothing up");

    // The kept request is carried out after the launch failed.
    let late = org.base.kept.lock().unwrap().take().unwrap();
    org.base.local.launch(&late).unwrap();
    assert_eq!(org.tagged(), 1, "the delayed terminal appeared");

    org.until("the terminal of the failed launch to be ended", || {
        org.tagged() == 0
    });
}
