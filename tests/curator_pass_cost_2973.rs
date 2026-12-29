//! Issue 2973: a pass of the curator with nothing changed does not grow with the launches the
//! ledger holds, and after one change it grows no faster than they do. The work is counted, not
//! timed: SQLite's progress handler, called at every step of its virtual machine, counts the steps
//! of one pass.
//!
//! - With no curator terminal and with one at work: a pass with nothing changed costs the same on
//!   twice the launches; a first pass, a pass after a write and a pass after a close cost less than
//!   two and a half times as much (the square costs four times).
//! - A curator that keeps what it read and one that reads everything again each pass record the
//!   same after every change, in the same pass, and what they record is what is written here.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::curator::{Curator, TIMEOUT};
use makiba::db::writer::StateWriter;
use makiba::spec::{TAG_ORG, TAG_ROLE, TAG_SPAWN};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Longer than the curator's once-a-second throttle.
const NEXT_PASS: Duration = Duration::from_millis(1050);

struct Org {
    db: PathBuf,
    knowledge: PathBuf,
    _dir: tempfile::TempDir,
}

fn org() -> Org {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let knowledge = dir.path().join("knowledge");
    std::fs::create_dir_all(knowledge.join("raw")).unwrap();
    drop(StateWriter::open(&db).unwrap());
    Org {
        db,
        knowledge,
        _dir: dir,
    }
}

fn event(c: &Connection, kind: &str, payload: Value) -> i64 {
    c.execute(
        "INSERT INTO events (kind, actor, payload_json) VALUES (?1, 'makibad', ?2)",
        params![kind, payload.to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// A curator launch at `stage` with its count and its key.
fn launch(c: &Connection, knowledge: &Path, spawn: &str, stage: &str) {
    c.execute(
        "INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage, verified_at)
         VALUES ('curator', ?1, 'fake', 'b', '/k', ?2,
                 CASE ?2 WHEN 'verified' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
        [spawn, stage],
    )
    .unwrap();
    c.execute(
        "INSERT INTO agents (agent_id, role, key_sha256, spawn_id)
         VALUES ('curator', 'curator', ?1, ?1)",
        [spawn],
    )
    .unwrap();
    event(
        c,
        "curator_counted",
        json!({"spawn_id": spawn, "knowledge": knowledge.display().to_string(), "notes": [],
               "closed_through": 0}),
    );
}

fn spawned(c: &Connection, spawn: &str) {
    event(c, "worker_spawned", json!({"spawn_id": spawn}));
}

/// The curator of launch `spawn` reports and is done: the message and its key revoked.
fn report(c: &Connection, spawn: &str) {
    let id = event(c, "message_sent", json!({}));
    c.execute(
        "INSERT INTO messages (event_id, sender, recipient, kind, body)
         VALUES (?1, 'curator', 'secretary', 'message', 'done')",
        [id],
    )
    .unwrap();
    revoke(c, spawn);
}

fn revoke(c: &Connection, spawn: &str) {
    c.execute(
        "UPDATE agents SET revoked_at = 'x' WHERE spawn_id = ?1",
        [spawn],
    )
    .unwrap();
}

/// The terminal of launch `spawn`.
fn terminal(base: &Stub, knowledge: &Path, spawn: &str) {
    base.launch(&LaunchSpec {
        argv: vec!["x".into()],
        cwd: knowledge.into(),
        name: spawn.into(),
        tags: std::collections::BTreeMap::from([
            (TAG_ROLE.to_string(), "curator".to_string()),
            (TAG_ORG.to_string(), "org".to_string()),
            (TAG_SPAWN.to_string(), spawn.to_string()),
        ]),
        env: Default::default(),
        unset: vec![],
    })
    .unwrap();
}

fn curator(o: &Org) -> Curator {
    Curator::new("org", o.knowledge.clone(), TIMEOUT, "fake".into())
}

/// The steps of the passes of one curator on a ledger.
#[derive(Debug)]
struct Steps {
    /// The first pass, which answers the newest close.
    first: u64,
    /// A pass with nothing changed.
    idle: u64,
    /// A pass after a write that is none of the curator's.
    written: u64,
    /// A pass after a close.
    closed: u64,
}

/// `launches` curator launches, one in ten failed before it spawned, each other one spawned and
/// started; all reported, but for the last one when `at_work`, which then has its terminal.
fn steps(launches: i64, at_work: bool) -> Steps {
    let o = org();
    let mut w = StateWriter::open(&o.db).unwrap();
    let base = Stub::new();
    w.begin().unwrap();
    for i in 1..=launches {
        let spawn = format!("c{i}");
        let c = w.conn();
        if i % 10 == 0 && i != launches {
            launch(c, &o.knowledge, &spawn, "failed");
            revoke(c, &spawn);
            continue;
        }
        launch(c, &o.knowledge, &spawn, "verified");
        spawned(c, &spawn);
        event(c, "curator_started", json!({"spawn_id": spawn}));
        if !(at_work && i == launches) {
            report(c, &spawn);
        }
    }
    event(w.conn(), "run_closed", json!({}));
    w.commit().unwrap();
    if at_work {
        terminal(&base, &o.knowledge, &format!("c{launches}"));
    }
    let count = Arc::new(AtomicU64::new(0));
    let of = count.clone();
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                of.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let mut c = curator(&o);
    let mut pass = |w: &StateWriter| {
        std::thread::sleep(NEXT_PASS);
        count.store(0, Ordering::Relaxed);
        c.pass(w, &base).unwrap();
        count.load(Ordering::Relaxed)
    };
    let first = pass(&w);
    let idle = pass(&w);
    event(w.conn(), "message_sent", json!({}));
    let written = pass(&w);
    event(w.conn(), "run_closed", json!({}));
    let closed = pass(&w);
    assert_eq!(
        base.list().unwrap().len(),
        usize::from(at_work),
        "the curator at work is left, and no other is launched"
    );
    Steps {
        first,
        idle,
        written,
        closed,
    }
}

#[test]
fn a_pass_grows_with_the_launches_only_after_a_change_and_not_by_their_square() {
    for at_work in [false, true] {
        let (short, long) = (steps(100, at_work), steps(200, at_work));
        let told = format!("at work {at_work}: 100 launches {short:?}, 200 launches {long:?}");
        eprintln!("{told}");
        assert_eq!(short.idle, long.idle, "nothing changed; {told}");
        for (what, short, long) in [
            ("first", short.first, long.first),
            ("written", short.written, long.written),
            ("closed", short.closed, long.closed),
        ] {
            assert!(2 * long < 5 * short, "{what}; {told}");
        }
    }
}

/// One organization of the comparison: its ledger, its base and its curator.
struct World {
    o: Org,
    base: Stub,
    curator: Curator,
    /// The handle the curator reads with, kept from pass to pass; none: a new one each pass, so
    /// that nothing read before is left.
    kept: Option<StateWriter>,
}

impl World {
    fn new(keeps: bool) -> World {
        let o = org();
        let kept = keeps.then(|| StateWriter::open(&o.db).unwrap());
        World {
            base: Stub::new(),
            curator: curator(&o),
            kept,
            o,
        }
    }

    /// Make `change` on another connection, or, with `own`, on the handle the curator reads with,
    /// pass once, and say how things stand.
    fn step(&mut self, own: bool, change: &dyn Fn(&Connection, &Stub, &Path)) -> Value {
        let other = StateWriter::open(&self.o.db).unwrap();
        let w = match &self.kept {
            Some(w) if own => w,
            _ => &other,
        };
        change(w.conn(), &self.base, &self.o.knowledge);
        let fresh;
        let w = match &self.kept {
            Some(w) => w,
            None => {
                fresh = StateWriter::open(&self.o.db).unwrap();
                &fresh
            }
        };
        self.curator.pass(w, &self.base).unwrap();
        let list = |sql: &str| -> Vec<String> {
            let mut st = other.conn().prepare(sql).unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let mut terminals: Vec<String> = self
            .base
            .list()
            .unwrap()
            .into_iter()
            .map(|t| t.tags[TAG_SPAWN].clone())
            .collect();
        terminals.sort();
        json!({
            "started": list("SELECT json_extract(payload_json, '$.spawn_id') FROM events
                             WHERE kind = 'curator_started' ORDER BY id"),
            "keys": list("SELECT spawn_id FROM agents WHERE revoked_at IS NULL ORDER BY spawn_id"),
            "terminals": terminals,
            "notices": list("SELECT substr(body, 1, 40) FROM messages WHERE kind = 'notice'
                             ORDER BY id"),
        })
    }
}

#[test]
fn a_curator_that_keeps_what_it_read_records_what_one_that_reads_again_does() {
    let mut worlds = [World::new(true), World::new(false)];
    let mut step =
        |what: &str, own: bool, change: &dyn Fn(&Connection, &Stub, &Path), expected: Value| {
            std::thread::sleep(NEXT_PASS);
            for (world, name) in worlds.iter_mut().zip(["keeps", "reads again"]) {
                assert_eq!(world.step(own, change), expected, "{what}: {name}");
            }
        };
    let failed = "The curator whose launch failed was ende";
    let limit = "The curator was ended after its time lim";

    step(
        "a launch under way, one that spawned and one that failed before it",
        false,
        &|c, _, k| {
            launch(c, k, "a", "planned");
            launch(c, k, "b", "verified");
            spawned(c, "b");
            launch(c, k, "f", "failed");
        },
        json!({"started": ["b"], "keys": ["a", "b", "f"], "terminals": [], "notices": []}),
    );
    step(
        "nothing",
        false,
        &|_, _, _| {},
        json!({"started": ["b"], "keys": ["a", "b", "f"], "terminals": [], "notices": []}),
    );
    step(
        "a launch spawned, written by another connection",
        false,
        &|c, _, _| spawned(c, "a"),
        json!({"started": ["b", "a"], "keys": ["a", "b", "f"], "terminals": [], "notices": []}),
    );
    step(
        "a launch spawned, written by makibad's own connection",
        true,
        &|c, base, k| {
            launch(c, k, "g", "verified");
            spawned(c, "g");
            terminal(base, k, "g");
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f", "g"], "terminals": ["g"],
               "notices": []}),
    );
    step(
        "nothing, with a curator at work",
        false,
        &|_, _, _| {},
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f", "g"], "terminals": ["g"],
               "notices": []}),
    );
    step(
        "its report",
        false,
        &|c, _, _| {
            let id = event(c, "message_sent", json!({}));
            c.execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, body)
                 VALUES (?1, 'curator', 'secretary', 'message', 'done')",
                [id],
            )
            .unwrap();
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f"], "terminals": [],
               "notices": []}),
    );
    step(
        "a curator at work again",
        true,
        &|c, base, k| {
            launch(c, k, "h", "verified");
            terminal(base, k, "h");
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f", "h"], "terminals": ["h"],
               "notices": []}),
    );
    step(
        "its key revoked by makiba down",
        false,
        &|c, _, _| revoke(c, "h"),
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f"], "terminals": [],
               "notices": []}),
    );
    step(
        "one more at work",
        false,
        &|c, base, k| {
            launch(c, k, "i", "launched");
            terminal(base, k, "i");
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f", "i"], "terminals": ["i"],
               "notices": []}),
    );
    step(
        "its launch failed",
        true,
        &|c, _, _| {
            c.execute(
                "UPDATE run_launch SET stage = 'failed' WHERE spawn_id = 'i'",
                [],
            )
            .unwrap();
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f"], "terminals": [],
               "notices": [failed]}),
    );
    step(
        "one a second and a half before its time limit",
        false,
        &|c, base, k| {
            launch(c, k, "j", "verified");
            let ago = TIMEOUT.as_secs_f64() - 1.5;
            c.execute(
                "UPDATE run_launch SET verified_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)
                 WHERE spawn_id = 'j'",
                [format!("-{ago} seconds")],
            )
            .unwrap();
            terminal(base, k, "j");
        },
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f", "j"], "terminals": ["j"],
               "notices": [failed]}),
    );
    // Nothing is written from here on: the limit comes with the time alone.
    std::thread::sleep(NEXT_PASS);
    step(
        "its time limit",
        false,
        &|_, _, _| {},
        json!({"started": ["b", "a", "g"], "keys": ["a", "b", "f"], "terminals": [],
               "notices": [failed, limit]}),
    );
}
