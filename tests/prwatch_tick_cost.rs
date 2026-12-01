//! Issue 1203: the PR watch and makibad's own merge requests (`prwatch` and `auto_merge`) took 2 to
//! 3 s each on every tick while pull requests were followed, so every tick was slow (`tick_slow`,
//! 5 to 8 s). Both passes read the followed pull requests (`prwatch::followed`) several times a
//! tick; that read compared each `merge_attempted` (and `merge_dequeued`, `pr_merged`) with every
//! run's current pull request by reading that pull request again from the run's events for each of
//! them, so its cost grew as (runs with an unmerged pull request) x (merge attempts) x (events of a
//! run). Reading it once per run keeps the passes quick.
//!
//! What is real: the binary as `makiba daemon` on the stand-in base (`MAKIBA_BASE=stub`), no
//! door, its standard error in `<state>/makibad.log`, on a state database written before the
//! start with that shape: 300 runs whose pull request merged after a merge act each (300
//! `merge_attempted`), 40 runs with an unmerged pull request and 100 events each, and two
//! completed runs of an ended range whose pull request is open, passed CI and was told ready for
//! the queue (followed whatever their age, as the window of the Issue had). The GitHub CLI is a
//! stand-in that writes each call's arguments to a file and fails, so nothing leaves the machine;
//! the PR watch starts a state read for each pull request it follows, so the calls show which pull
//! requests `followed` gave: exactly the two.
//!
//! The test waits on the loop's own marks: the start's rebuild (`base_resynced`, after which the
//! loop runs the PR passes) and a heartbeat written after it (10 s of ticks later), or a
//! `tick_slow` event, whichever comes first. It then ends makibad cleanly, so that a tick under
//! way finishes and records itself, and asserts on the final ledger and log: no slow tick, no
//! error of either pass, and the state reads of exactly the two followed pull requests.

mod common;

use common::makibad;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const REPO: &str = "o/p";
/// Runs whose pull request merged after a merge act of makibad.
const MERGED: i64 = 300;
/// Runs whose pull request has no `pr_merged` (closed, abandoned or old).
const UNMERGED: i64 = 40;
/// Events of each run with an unmerged pull request (terminal statuses).
const EVENTS_PER_RUN: i64 = 100;
/// A hang watchdog only: the test waits on the loop's marks or a `tick_slow` event.
const WATCHDOG: Duration = Duration::from_secs(300);

/// The GitHub CLI's stand-in: each call's arguments on one line of `calls` beside it, then a
/// failure, so that every read of GitHub fails at once.
const STAND_IN: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls"
echo "the stand-in answers nothing" >&2
exit 1
"#;

struct Org {
    root: tempfile::TempDir,
    child: Option<Child>,
}

impl Org {
    fn new() -> Org {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("state/makiba")).unwrap();
        Org { root, child: None }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    /// The calls the GitHub CLI's stand-in received, one per line.
    fn calls(&self) -> String {
        fs::read_to_string(self.path("calls")).unwrap_or_default()
    }

    /// Whether the stand-in was asked for the state of `pr`.
    fn state_read_of(&self, pr: i64) -> bool {
        self.calls()
            .lines()
            .any(|l| l.starts_with(&format!("pr view {pr} ")) && l.contains("--json state,"))
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state().join("makibad.log")).unwrap_or_default()
    }

    /// The ledger of the Issue's shape, written before makibad starts.
    fn seed(&self) {
        let w = StateWriter::open(&self.state().join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let run = |task: &str| {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        };
        for i in 0..MERGED {
            run(&format!("m{i}"));
        }
        for i in 0..UNMERGED {
            run(&format!("u{i}"));
        }
        run("f1");
        run("f2");
        let c = w.conn();
        c.execute_batch("BEGIN").unwrap();
        c.execute(
            "INSERT INTO ranges (project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, ended_reason, ended_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), 1, 1, 'h', 'secretary',
                     'ended', 'used_up', '2026-11-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let range = c.last_insert_rowid();
        let event = |kind: &str, task: &str, payload: serde_json::Value| {
            c.execute(
                "INSERT INTO events (occurred_at, actor, kind, run_id, payload_json)
                 VALUES ('2026-11-01T00:00:00Z', 'makibad', ?1,
                         (SELECT id FROM runs WHERE task_id = ?2), ?3)",
                params![kind, task, payload.to_string()],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let head = |n: i64| format!("{n:040x}");
        for i in 0..MERGED {
            let (task, pr) = (format!("m{i}"), 1000 + i);
            event(
                "pr_opened",
                &task,
                json!({"repo": REPO, "pr": pr, "head_oid": head(pr)}),
            );
            let attempt = event(
                "merge_attempted",
                &task,
                json!({"repo": REPO, "pr": pr, "head": head(pr)}),
            );
            event("merge_done", &task, json!({"attempt": attempt}));
            event("pr_merged", &task, json!({"repo": REPO, "pr": pr}));
        }
        for i in 0..UNMERGED {
            let (task, pr) = (format!("u{i}"), 2000 + i);
            event(
                "pr_opened",
                &task,
                json!({"repo": REPO, "pr": pr, "head_oid": head(pr)}),
            );
            for n in 0..EVENTS_PER_RUN {
                event("terminal_status", &task, json!({"state": "idle", "n": n}));
            }
        }
        for (task, pr) in [("f1", 3001), ("f2", 3002)] {
            let h = head(pr);
            event(
                "pr_opened",
                task,
                json!({"repo": REPO, "pr": pr, "head_oid": h}),
            );
            event(
                "ci_completed",
                task,
                json!({"repo": REPO, "pr": pr, "head_oid": h, "status": "passed"}),
            );
            event(
                "queue_readiness",
                task,
                json!({"repo": REPO, "pr": pr, "head_oid": h, "verdict": "ready"}),
            );
            for n in 0..EVENTS_PER_RUN {
                event("terminal_status", task, json!({"state": "idle", "n": n}));
            }
        }
        c.execute(
            "UPDATE runs SET status = 'completed', completed_at = '2026-11-01T00:00:00Z'",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE runs SET range_id = ?1 WHERE task_id IN ('f1', 'f2')",
            [range],
        )
        .unwrap();
        c.execute_batch("COMMIT").unwrap();
    }

    /// `makiba daemon` on this state folder, no door, its standard error in `makibad.log`.
    fn start(&mut self) {
        common::exe::write(&self.path("gh"), STAND_IN);
        let log = fs::File::create(self.state().join("makibad.log")).unwrap();
        let mut c = makibad::daemon(self.root.path());
        c.with(|c| {
            c.env_clear()
                .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", self.path("home"))
                .env("XDG_CONFIG_HOME", self.path("config"))
                .env("XDG_STATE_HOME", self.path("state"))
                .env("MAKIBA_STATE_DIR", self.state())
                .env("MAKIBA_PERSON_KEY", self.path("config/makiba/person.key"))
                .env("MAKIBA_REPOS_DIR", self.path("repos"))
                .env("MAKIBA_GH", self.path("gh"))
                .env("MAKIBA_BASE", "stub")
                .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0")
                .stdin(Stdio::null());
        });
        let child = c.stdout(Stdio::null()).stderr(log).spawn().unwrap();
        self.child = Some(child);
    }

    /// End `makibad` cleanly (SIGTERM) and wait for it.
    fn stop(&mut self) {
        let mut child = self.child.take().expect("makibad was started");
        // SAFETY: kill(2) of a child this test started.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(60);
        while Instant::now() < until {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("makibad did not end within 60 s of SIGTERM");
    }

    fn read(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    /// Whether the loop wrote a heartbeat after the start's rebuild (`base_resynced`), from which
    /// on every tick runs the PR passes.
    fn beat_since_resync(&self) -> bool {
        self.read()
            .and_then(|c| {
                c.query_row(
                    "SELECT coalesce(julianday(d.heartbeat_at) > julianday(
                              (SELECT max(occurred_at) FROM events WHERE kind = 'base_resynced')),
                            0)
                     FROM dispatcher d WHERE d.id = 1",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .ok()
            })
            .unwrap_or(false)
    }

    /// The payloads of the `tick_slow` events, oldest first.
    fn slow_ticks(&self) -> Vec<String> {
        let Some(c) = self.read() else {
            return Vec::new();
        };
        let Ok(mut q) =
            c.prepare("SELECT payload_json FROM events WHERE kind = 'tick_slow' ORDER BY id")
        else {
            return Vec::new();
        };
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap_or_default()
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[test]
fn followed_pull_requests_on_a_large_ledger_leave_no_slow_tick() {
    let mut org = Org::new();
    org.seed();
    org.start();
    let until = Instant::now() + WATCHDOG;
    loop {
        if !org.slow_ticks().is_empty() || org.beat_since_resync() {
            break;
        }
        assert!(
            Instant::now() < until,
            "neither a heartbeat after the start's rebuild nor a tick_slow within {WATCHDOG:?}:\n{}",
            org.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    org.stop();
    let log = org.log();
    let slow = org.slow_ticks();
    assert!(
        slow.is_empty(),
        "slow ticks while two pull requests are followed: {slow:?}\n{log}"
    );
    let failed: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("makibad: pr watch: ") || l.starts_with("makibad: auto merge: "))
        .collect();
    assert!(failed.is_empty(), "a PR pass failed: {failed:?}\n{log}");
    let calls = org.calls();
    for pr in [3001, 3002] {
        assert!(
            org.state_read_of(pr),
            "no state read of the followed pull request {pr}; the stand-in's calls:\n{calls}"
        );
    }
    let others: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("pr view ") && l.contains("--json state,"))
        .filter(|l| !l.starts_with("pr view 3001 ") && !l.starts_with("pr view 3002 "))
        .collect();
    assert!(
        others.is_empty(),
        "state reads of pull requests no run follows: {others:?}"
    );
}
