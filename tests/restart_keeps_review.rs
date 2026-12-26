//! Issue 1354: a run in `review` when the organization stops is in `review` again once `makiba up`
//! has resumed it, and takes no slot of `max_concurrent_workers`, so the next candidate of its
//! range goes in. `makiba up` gives a resumed worker that is done the line "do nothing and do not
//! report again", so a run brought back as `in_use` would hold its slot until it is closed.
//!
//! The reports, the pull request records and the messages go through the door of this process; the
//! stop is `down::suspend`, the start `up::resume`, and the relaunches are run and verified by
//! `makibad` in this process on `Local` with the test agent. The range is paused while `makibad`
//! runs, so that only the fill asked for here dispatches. Every wait is a poll of the records with
//! a bound.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(180);
/// The runs of the range, and the candidate that waits for a slot.
const RUNS: i64 = 9;

/// The done run: reported, its pull request recorded.
const DONE: i64 = 1;
/// Done, then sent a message before the stop: at work.
const SENT: i64 = 2;
/// Done, then sent a message while stopped: its worker has it to act on.
const SENT_WHILE_STOPPED: i64 = 3;
/// Done, its test commit pushed alone since: its fix is due.
const FIX_DUE: i64 = 4;
/// Done, its resume fails: a fresh launch begins again from the brief.
const FRESH: i64 = 5;
/// Never reported done.
const AT_WORK: i64 = 6;
/// Done, then its worker reported a start: rework.
const STARTED: i64 = 7;
/// Done, then handed the full-suite grant while stopped.
const GRANTED: i64 = 8;
/// Done, then woken from parking.
const UNPARKED: i64 = 9;

struct EndAll(Local);

impl Drop for EndAll {
    fn drop(&mut self) {
        for t in self.0.list().unwrap_or_default() {
            let _ = self.0.end(&t.id);
        }
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    range: i64,
    secretary: String,
}

fn task(range: i64, issue: i64) -> String {
    format!("r{range}-{issue}")
}

fn event(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A range of `p` with room for `RUNS` tasks at once, all of them at work, and one candidate more.
fn org() -> Org {
    common::makibad::process_knowledge();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    // SAFETY: the one test of this file sets them before it starts a thread.
    unsafe {
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!([AGENT, "record", "env", "working", "hang"]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "20000");
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", RUNS.to_string());
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_GH", root.join("no-gh"));
    }
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "first\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let issues: Vec<i64> = (1..=RUNS + 1).collect();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approved_by, approved_at)
             VALUES (?1, ?2, ?3, ?3 + 1, 'Do it.', 'secretary', 'paused', 'person',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![project, json!(issues).to_string(), RUNS],
        )
        .unwrap();
    let range = w.conn().last_insert_rowid();
    let approved = event(&w, "range_approved", None, json!({"range_id": range}));
    let read = event(
        &w,
        "range_read",
        None,
        json!({"range_id": range, "complete": true, "activation": approved, "authors": true}),
    );
    for issue in &issues {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                                               body, admitted)
                 VALUES (?1, ?2, ?3, ?3, 'An Issue', 'Its body.', 1)",
                params![range, read, issue],
            )
            .unwrap();
    }
    for issue in 1..=RUNS {
        let task = task(range, issue);
        let work = root.join("workers/p").join(&task);
        makiba::daemon::run_repo::create(
            &repo,
            &makiba::daemon::run_repo::dir(&state.join("settings"), &task),
            &work,
            &format!("makiba/{task}"),
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        // The test agent resumes a conversation whose file is in its workplace, and only that.
        let conversation = if issue == FRESH {
            std::fs::write(work.join(".fake-conversation"), "conv-fresh").unwrap();
            "conv-fresh".to_string()
        } else {
            format!("conv-{issue}")
        };
        std::fs::write(work.join(conversation), "[]").unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: "p",
                title: Some("An Issue"),
                status: Some("in_use"),
                branch: Some(&format!("makiba/{task}")),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1, issue_refs = ?2,
                   dispatched_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?3",
                params![range, format!("p#{issue}"), run],
            )
            .unwrap();
        event(
            &w,
            "belt_dispatched",
            Some(&task),
            json!({"range_id": range, "issue": issue, "task_id": task, "design_only": false}),
        );
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage,
                                         conversation_id)
                 VALUES (?1, ?2, 'code', 'fake', 'Do it.', ?3, 'verified', ?4)",
                params![
                    run,
                    format!("{task}-s1"),
                    work.to_string_lossy(),
                    format!("conv-{issue}")
                ],
            )
            .unwrap();
    }
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        _tmp: tmp,
        root,
        state,
        range,
        secretary,
    }
}

impl Org {
    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) {
        let door = Door::new(self.writer(), Arc::new(Stub::new()), "fake".into());
        let r = door.handle(Some(key), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
    }

    fn task(&self, issue: i64) -> String {
        task(self.range, issue)
    }

    /// A report of the run's worker.
    fn report(&self, issue: i64, state: &str) {
        let task = self.task(issue);
        let w = self.writer();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [&task], |r| {
                r.get(0)
            })
            .unwrap();
        let key = issue_key(
            &w,
            Role::Worker,
            &format!("w-{task}"),
            Some(run),
            Some(&format!("{task}-s1")),
        )
        .unwrap();
        let mut args = json!({"state": state, "task": task, "text": "A report."});
        if state == "done" {
            args["lessons"] = json!("Lessons: none matched");
        }
        if state == "start" {
            let head = Command::new("git")
                .arg("-C")
                .arg(self.root.join("workers/p").join(&task))
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            let head = String::from_utf8_lossy(&head.stdout);
            args["text"] = json!(format!("A report at {}.", head.trim()));
        }
        self.call(&key, "report", args);
    }

    /// The worker's done report, then its branch pushed and its pull request recorded.
    fn done(&self, issue: i64) {
        let task = self.task(issue);
        let w = self.writer();
        self.report(issue, "done");
        let head = format!("{issue:040x}");
        event(
            &w,
            "branch_pushed",
            Some(&task),
            json!({"task_id": task, "head": head, "test_commit": issue == FIX_DUE}),
        );
        self.call(
            &self.secretary,
            "pr",
            json!({"state": "opened", "repo": "o/p", "pr": issue, "head": head, "task": task}),
        );
        assert_eq!(self.status(issue), "review", "{task} after its done report");
    }

    fn send(&self, issue: i64) {
        self.call(
            &self.secretary,
            "send",
            json!({"to": format!("w-{}", self.task(issue)), "text": "Change this."}),
        );
    }

    fn status(&self, issue: i64) -> String {
        self.writer()
            .conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [self.task(issue)],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn busy(&self) -> usize {
        makiba::daemon::dispatch::busy(&self.writer()).unwrap()
    }

    /// The stage of each launch of `issue`'s run, oldest first.
    fn stages(&self, issue: i64) -> Vec<String> {
        let w = self.writer();
        let mut q = w
            .conn()
            .prepare(
                "SELECT l.stage FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([self.task(issue)], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `makibad` on `Local` until the newest launch of every run is verified.
    fn relaunch(&self) {
        let local = Local::new();
        let _end_all = EndAll(local.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag): (PathBuf, Local, _) =
            (self.state.clone(), local.clone(), Arc::clone(&stop));
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        let until = Instant::now() + WAIT;
        let all = || (1..=RUNS).all(|i| self.stages(i).last().is_some_and(|s| s == "verified"));
        while Instant::now() < until && !all() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let verified = all();
        stop.store(true, Ordering::SeqCst);
        d.join().unwrap().unwrap();
        assert!(
            verified,
            "not relaunched: {:?}",
            (1..=RUNS).map(|i| self.stages(i)).collect::<Vec<_>>()
        );
    }
}

fn record(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("record")).unwrap_or_default()
}

fn statuses(org: &Org) -> Vec<String> {
    (1..=RUNS).map(|i| org.status(i)).collect()
}

#[test]
fn a_run_in_review_at_a_restart_is_in_review_after_it_and_frees_its_slot() {
    let org = org();
    for issue in (1..=RUNS).filter(|i| *i != AT_WORK) {
        org.done(issue);
    }
    org.send(SENT);
    assert_eq!(org.status(SENT), "in_use", "sent back before the stop");
    org.report(STARTED, "start");
    assert_eq!(org.status(STARTED), "in_use", "its rework begun");

    makiba::down::suspend(&org.writer()).unwrap();
    for issue in 1..=RUNS {
        assert_eq!(org.status(issue), "suspended", "run {issue} after the stop");
    }
    org.send(SENT_WHILE_STOPPED);
    let w = org.writer();
    let granted = org.task(GRANTED);
    event(
        &w,
        "suite_granted",
        Some(&granted),
        json!({"task_id": granted, "handed": true}),
    );
    let woken = org.task(UNPARKED);
    event(
        &w,
        "run_unparked",
        Some(&woken),
        json!({"task_id": woken, "reason": "landed", "detail": {}, "pending_max": 0}),
    );
    makiba::up::resume(&w).unwrap();
    org.relaunch();

    // The resumes and the one fresh launch were what this test says they were.
    assert_eq!(org.stages(FRESH), ["verified", "failed", "verified"]);
    for issue in (1..=RUNS).filter(|i| *i != FRESH) {
        assert_eq!(org.stages(issue), ["verified", "verified"], "run {issue}");
        let rec = record(&org.root.join("workers/p").join(org.task(issue)));
        assert!(rec.contains(&format!("arg steps:conv-{issue}")), "{rec}");
    }
    let mut expected = vec!["in_use"; RUNS as usize];
    expected[DONE as usize - 1] = "review";
    expected[FIX_DUE as usize - 1] = "review";
    assert_eq!(statuses(&org), expected, "after the first restart");
    // Only the done run takes no slot: the one whose fix is due counts in review, as before.
    assert_eq!(org.busy() as i64, RUNS - 1);

    // A later done report puts the run sent back in review again, and the next restart keeps it
    // there. The fresh launch, now resumed on the conversation it began, is still at work: its
    // old done report is from before it began again.
    org.report(SENT, "done");
    assert_eq!(org.status(SENT), "review");
    makiba::down::suspend(&w).unwrap();
    makiba::up::resume(&w).unwrap();
    org.relaunch();
    assert_eq!(
        org.stages(FRESH),
        ["verified", "failed", "verified", "verified"],
        "resumed on its fresh conversation"
    );
    expected[SENT as usize - 1] = "review";
    assert_eq!(statuses(&org), expected, "after the second restart");
    assert_eq!(org.busy() as i64, RUNS - 2);

    // So the next candidate goes in.
    w.conn()
        .execute("UPDATE ranges SET status = 'active'", [])
        .unwrap();
    let taken = w
        .transaction(|w| makiba::daemon::belt::fill(w, "fake"))
        .unwrap();
    assert_eq!(taken, [org.task(RUNS + 1)]);
}
