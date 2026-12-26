//! Issue 2857: a range task's head that no diff round has read does not wait for good on a round
//! that ended without a record. Which round runs is the door's to know: a start with no end that
//! no door of this makibad runs has lost its round, so the worker is told to run one, and a done
//! report without one is the person's stop. A head the gate held during a round is asked for again
//! once makibad has started again. A round that runs holds back both, as before.
//!
//! The round and the merge gate run on one ledger. The door runs in this process on the stand-in
//! base; the reader is a stand-in script that waits while told to; pull request 7 is the worker's
//! branch in a local origin, and `gh` is a stand-in script. No makibad loop runs: the test calls
//! `AutoMerge::pass` itself, and a second door on the ledger, with a `dispatcher_started`, stands
//! for makibad after a restart. The merge approval mode is `acceptance`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const NEWER: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

/// The record of every `review` call and of every round's end fails.
const NO_RECORD: &str = "CREATE TRIGGER t_answer BEFORE INSERT ON commands
    WHEN NEW.verb = 'review' BEGIN SELECT RAISE(ABORT, 'test: no answer'); END;
    CREATE TRIGGER t_end BEFORE INSERT ON events
    WHEN NEW.kind = 'codex_round_ended' BEGIN SELECT RAISE(ABORT, 'test: no end'); END;";
const MENDED: &str = "DROP TRIGGER t_answer; DROP TRIGGER t_end;";

/// The reader: a run waits while told to (`Org::holds_a_round`), then answers with `.reply`.
const READER: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
if [ -e "$0.hold" ] && rm "$0.hold"; then
  : > "$0.waiting"
  i=0
  while [ ! -e "$0.go" ] && [ "$i" -lt 3000 ]; do sleep 0.02; i=$((i + 1)); done
fi
cat "$0.reply"
"#;

/// `gh`: with `hold` beside a repository's answers, the next `pr view` waits until `go` is there.
const GH: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if [ -e "$dir/hold" ] && rm "$dir/hold"; then
    : > "$dir/waiting"
    i=0
    while [ ! -e "$dir/go" ] && [ "$i" -lt 3000 ]; do sleep 0.02; i=$((i + 1)); done
  fi
  cat "$dir/view.$3"; exit 0
fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    common::exe::write(path, text);
}

fn wait_for(mark: &Path) {
    let since = Instant::now();
    while !mark.exists() {
        assert!(since.elapsed() < WAIT, "{} never came", mark.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The root of the organizations' folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(root.join("repos")).unwrap();
        let gh = root.join("gh/gh");
        program(&gh, GH);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("gh"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::remove_var(auto_merge::AFTER_ENV);
        }
        root
    })
}

/// One code run `name` of a range of the project `name`, whose branch is pull request 7: it only
/// adds a test, its CI passed, it is told ready for the queue, and no diff round has read it.
struct Org {
    name: String,
    repo: String,
    gh: PathBuf,
    state: PathBuf,
    worker: String,
    secretary: String,
    reader: PathBuf,
    base: String,
    head: String,
}

/// A real diff round whose reader waits. It is let go when this is dropped, also when an assertion
/// before it fails.
struct Held {
    go: PathBuf,
    round: Option<JoinHandle<Response>>,
}

impl Held {
    /// The reader answers, and the round is answered as passed.
    fn passes(mut self) {
        write(&self.go, "");
        let v = self.round.take().unwrap().join().unwrap();
        assert_eq!(v.as_ref().unwrap()["verdict"], "passed", "{v:?}");
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.go, "");
        if let Some(round) = self.round.take() {
            let _ = round.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join("origins").join(name);
    for (path, text) in [
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("pyproject.toml", "[project]\nname = 'x'\n"),
        (".github/workflows/ci.yml", "on: push\n"),
    ] {
        write(&origin.join(path), text);
    }
    git(&origin, &["init", "-q", "-b", "main"]);
    git(&origin, &["add", "--all"]);
    git(&origin, &["commit", "-q", "-m", "base"]);
    let base = git(&origin, &["rev-parse", "HEAD"]);
    let url = format!("https://github.com/o/{name}");
    let repos = root.join("repos");
    git(&repos, &["clone", "-q", origin.to_str().unwrap(), name]);
    let clone = repos.join(name);
    git(&clone, &["remote", "set-url", "origin", &url]);
    let instead = format!("url.{}.insteadOf", origin.display());
    git(&clone, &["config", &instead, &url]);

    let state = root.join("states").join(name);
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name).join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    write(
        &worktree.join("tests/test_new.py"),
        "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n",
    );
    git(&worktree, &["add", "--all"]);
    git(&worktree, &["commit", "-q", "-m", "test: add is tested"]);
    let head = git(&worktree, &["rev-parse", "HEAD"]);
    git(
        &origin,
        &["fetch", "-q", worktree.to_str().unwrap(), "HEAD"],
    );
    git(&origin, &["update-ref", "refs/pull/7/head", &head]);

    let gh = root.join("gh").join(name);
    let put = |file: &str, v: Value| write(&gh.join(file), &format!("{v}\n"));
    put(
        "view.7",
        json!({"number": 7, "url": format!("file://{}/pull/7", origin.display()),
               "baseRefName": "main", "headRefOid": head, "headRefName": branch}),
    );
    put(
        &format!("{head}.check-runs"),
        json!({"app": ACTIONS, "name": "test", "conclusion": "success", "completed_at": T1,
               "suite": 1}),
    );
    put(
        &format!("{head}.runs"),
        json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
    );
    put(
        "read.json",
        json!({"data": {"repository": {"pullRequest": {
            "id": "PR_x", "state": "OPEN", "headRefOid": head, "isMergeQueueEnabled": false,
            "isInMergeQueue": false, "mergeQueueEntry": Value::Null, "mergeCommit": Value::Null,
            "mergedAt": Value::Null}}}}),
    );

    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute_batch(&format!(
            "UPDATE projects SET origin_url = '{url}' WHERE slug = '{name}';
             INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = '{name}'), '[1]', 1, 5, 'h', 'secretary',
                     'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'));
             UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = '{name}';
             INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ({run}, '{spawn}', 'code', 'fake', 'the brief', '{}', 'verified');",
            worktree.display()
        ))
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{name}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    prwatch::register(&w, "pr_opened", name, &format!("o/{name}"), 7, &head).unwrap();
    drop(w);

    let reader = state.join("bin/other/codex");
    program(&reader, READER);
    program(&state.join("bin/same/claude"), "#!/bin/sh\nexit 1\n");
    // The boundary drops its own arguments and runs the reader as its child, as bubblewrap does.
    program(
        &state.join("bin/boundary/bwrap"),
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\n\"$@\"\nexit $?\n",
    );
    let read = json!({"type": "item.completed", "item": {"type": "command_execution",
        "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}});
    let said = json!({"type": "item.completed", "item": {"type": "agent_message",
        "text": "FINDINGS: blocker=0 major=0 minor=0"}});
    write(
        &reader.with_extension("reply"),
        &format!("{read}\n{said}\n"),
    );

    let o = Org {
        name: name.into(),
        repo: format!("o/{name}"),
        gh,
        state,
        worker,
        secretary,
        reader,
        base,
        head,
    };
    o.append(
        "ci_completed",
        json!({"repo": o.repo, "pr": 7, "head_oid": o.head, "status": "passed", "fail_count": 0,
               "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
    );
    o.sql("UPDATE pr_watches SET status = 'completed'");
    o.append(
        "queue_readiness",
        json!({"repo": o.repo, "pr": 7, "head_oid": o.head, "task_id": name, "base": "main",
               "base_tip": o.base, "ci_base": o.base, "merge_state": "clean", "verdict": "ready",
               "reason": Value::Null, "own_checks": [], "landings": [], "watched": false,
               "command": Value::Null}),
    );
    o
}

/// makibad's own requests through `door`, with no wait before the first.
fn asks(door: &Arc<Door>) -> AutoMerge {
    AutoMerge::new(Arc::clone(door), Duration::ZERO)
}

impl Org {
    /// A door on the ledger that runs no round.
    fn new_door(&self) -> Door {
        Door::new(
            StateWriter::open(&self.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        )
        .with_review_programs(
            self.state.join("bin/other/codex"),
            self.state.join("bin/same/claude"),
        )
        .with_review_boundary(self.state.join("bin/boundary/bwrap"))
        .with_review_waits(vec![Duration::from_millis(5)])
    }

    fn door(&self) -> Arc<Door> {
        Arc::new(self.new_door())
    }

    /// makibad starts again: its new door knows no round of the one before.
    fn restarts(&self) -> Arc<Door> {
        self.append("dispatcher_started", json!({}));
        self.door()
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(self.state.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c
    }

    fn sql(&self, sql: &str) {
        self.conn().execute_batch(sql).unwrap();
    }

    /// An event of the task written as makibad writes it, outside the door.
    fn append(&self, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.state.join("state.db"))
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&self.name),
                ..Default::default()
            })
            .unwrap()
    }

    /// The payloads of every event of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The ledger holds the start of a diff round at the head that no door runs; its id.
    fn lost_start(&self) -> i64 {
        self.append(
            "codex_round_started",
            json!({"task": self.name, "mode": "diff", "head": self.head, "base": self.base,
                   "round": 1, "allowed": 3, "ended_recorded": true}),
        )
    }

    /// The task's next round ended the round `started`, which makibad's stop had cut off.
    fn ends_as_stopped(&self, started: i64) {
        self.append(
            "codex_round_ended",
            json!({"task": self.name, "mode": "diff", "round": 1, "head": self.head,
                   "started": started, "counted": false, "cause": "stopped"}),
        );
    }

    /// An older head of the task was answered as passed, so the head's review is stale.
    fn an_older_head_passed(&self) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": self.base,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id(&self.name),
                    json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
    }

    /// The worker runs a diff round through `door`, whose reader waits.
    fn holds_a_round(&self, door: &Arc<Door>) -> Held {
        for old in ["waiting", "go"] {
            let _ = std::fs::remove_file(self.reader.with_extension(old));
        }
        write(&self.reader.with_extension("hold"), "");
        let (door, worker) = (Arc::clone(door), self.worker.clone());
        let held = Held {
            go: self.reader.with_extension("go"),
            round: Some(std::thread::spawn(move || {
                door.handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
            })),
        };
        wait_for(&self.reader.with_extension("waiting"));
        held
    }

    /// The worker reports `state` at `head`, as the door records it: its message, its
    /// `worker_reported`, whose id is the answer, and its run's status.
    fn reports_at(&self, state: &str, head: &str) -> i64 {
        let ev = self.append("message_sent", json!({}));
        self.conn()
            .execute(
                "INSERT INTO messages (event_id, run_id, sender, recipient, kind, body)
                 VALUES (?1, (SELECT id FROM runs WHERE task_id = ?2), ?3, 'secretary', ?4, 'r')",
                rusqlite::params![
                    ev,
                    self.name,
                    makiba::spec::worker_agent_id(&self.name),
                    format!("report_{state}")
                ],
            )
            .unwrap();
        let report = self.append(
            "worker_reported",
            json!({"task": self.name, "state": state, "review": Value::Null, "head": head}),
        );
        match state {
            "done" => self.status("review"),
            "start" => self.status("in_use"),
            _ => {}
        }
        report
    }

    fn reports_done(&self) -> i64 {
        self.reports_at("done", &self.head)
    }

    fn status(&self, status: &str) {
        self.sql(&format!("UPDATE runs SET status = '{status}'"));
    }

    fn status_is(&self, status: &str) {
        let now: String = self
            .conn()
            .query_row("SELECT status FROM runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(now, status);
    }

    /// `(idem, status)` of every merge request of makibad's, oldest first.
    fn requests(&self) -> Vec<(String, String)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT idem, status FROM commands WHERE verb = 'merge' AND actor = 'makibad'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Run passes until makibad has made `n` requests in all, none is in flight and each is
    /// recorded; then a few more, which make none.
    fn settle(&self, m: &mut AutoMerge, n: usize, when: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let since = Instant::now();
        let mut quiet = 0;
        while quiet < 5 {
            m.pass(&w).unwrap();
            let mine = self.requests();
            assert!(mine.len() <= n, "{when}: {mine:?}");
            if m.in_flight() == 0
                && mine.len() == n
                && self.events("merge_auto_requested").len() == n
            {
                quiet += 1;
            } else {
                quiet = 0;
            }
            assert!(
                since.elapsed() < WAIT / 2,
                "{when}: not {n} requests, each recorded: {mine:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// makibad's newest request follows the event `after`, with `status`.
    fn newest_request(&self, after: i64, status: &str) {
        let (idem, now) = self.requests().pop().unwrap();
        assert!(idem.ends_with(&format!("#round-{after}")), "{idem}");
        assert_eq!(now, status, "{idem}");
    }

    /// The bodies of the notices makibad sent to `to`, oldest first.
    fn notices(&self, to: &str) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1 ORDER BY id",
            )
            .unwrap();
        st.query_map([to], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The worker was told `n` times in all, each time to run a diff round at the head, and there
    /// is no pending entry of any kind.
    fn told_and_nobody_asked(&self, n: usize) {
        let told = self.notices(&makiba::spec::worker_agent_id(&self.name));
        assert_eq!(told.len(), n, "{told:?}");
        for t in &told {
            assert!(
                t.contains(&self.head) && t.contains("Run one diff round"),
                "{told:?}"
            );
        }
        assert_eq!(self.stops(), 0, "the person was asked");
        let last = self.events("acceptance_gate").pop().unwrap();
        assert_eq!(last["verdict"], "review_missing", "{last}");
        assert_eq!(last["waits_for_round"], true, "{last}");
    }

    /// How many pending entries there are; each is the gate's stop.
    fn stops(&self) -> i64 {
        let (all, gate): (i64, i64) = self
            .conn()
            .query_row(
                "SELECT count(*),
                        count(*) FILTER (WHERE json_extract(context_json, '$.by') = 'makibad'
                                           AND json_extract(context_json, '$.stop_line') = 'gate')
                   FROM pending",
                [],
                |r| r.try_into(),
            )
            .unwrap();
        assert_eq!(all, gate, "an entry that is not the gate's stop");
        all
    }

    fn lands(&self) {
        assert_eq!(self.events("merge_attempted").len(), 1);
        assert_eq!(self.stops(), 0);
    }
}

/// 1. The first request comes after makibad's stop cut the round off. The worker is told once to
///    run one, and nobody is asked; a done report with no round is the person's stop.
#[test]
fn a_start_no_door_runs_sends_the_worker_back_and_a_report_without_a_round_is_a_stop() {
    for (name, stale) in [("lost-stale", true), ("lost-none", false)] {
        let o = org(name);
        if stale {
            o.an_older_head_passed();
        }
        o.lost_start();
        let mut m = asks(&o.restarts());
        o.settle(&mut m, 1, "after the restart");
        o.told_and_nobody_asked(1);

        let report = o.reports_done();
        o.settle(&mut m, 2, "after the report without a round");
        o.newest_request(report, "rejected");
        assert_eq!(o.stops(), 1);
        o.reports_done();
        o.settle(&mut m, 2, "after a further report");
    }
}

/// 2. The gate held the head while the round ran, and then makibad stopped. It asks once more
///    after its start, and the worker is told once.
#[test]
fn a_head_held_during_a_round_is_asked_for_again_after_a_restart() {
    let o = org("held-restart");
    let door = o.door();
    let _held = o.holds_a_round(&door);
    let mut m = asks(&door);
    o.settle(&mut m, 1, "while the round runs");
    o.told_and_nobody_asked(0);

    let door = o.restarts();
    let start: i64 = o
        .conn()
        .query_row(
            "SELECT max(id) FROM events WHERE kind = 'dispatcher_started'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut m = asks(&door);
    o.settle(&mut m, 2, "after the restart");
    o.newest_request(start, "rejected");
    o.told_and_nobody_asked(1);
    let said = o.notices("secretary").pop().unwrap();
    assert!(said.contains("makibad has started again since"), "{said}");

    // The worker owes a report now: a further restart asks nothing.
    let mut m = asks(&o.restarts());
    o.settle(&mut m, 2, "after a further restart");
    o.told_and_nobody_asked(1);
}

/// 3. The worker's new round after the restart ended the cut one as `stopped`. While the new one
///    runs, nobody is told or asked; once it has passed, a restart asks nothing before the report.
#[test]
fn the_retry_of_a_cut_round_is_waited_for() {
    let o = org("lost-retry");
    o.lost_start();
    let door = o.restarts();
    let held = o.holds_a_round(&door);
    assert_eq!(o.events("codex_round_ended")[0]["cause"], "stopped");
    let mut m = asks(&door);
    o.settle(&mut m, 1, "while the retry runs");
    o.told_and_nobody_asked(0);

    held.passes();
    let mut m = asks(&o.restarts());
    o.settle(&mut m, 1, "after a restart with the round answered");
    let report = o.reports_done();
    o.settle(&mut m, 2, "after the report");
    o.newest_request(report, "accepted");
    o.lands();
}

/// 4. Neither the answer nor the end could be written: the round is lost while makibad goes on.
#[test]
fn a_round_with_no_record_at_all_is_not_waited_for() {
    let o = org("lost-record");
    let door = o.door();
    let mut held = o.holds_a_round(&door);
    o.sql(NO_RECORD);
    write(&held.go, "");
    let r = held.round.take().unwrap().join().unwrap();
    o.sql(MENDED);
    assert!(r.unwrap_err().message.contains("REVIEW_ROUND_NOT_RECORDED"));
    assert!(o.events("codex_round_ended").is_empty());
    let mut m = asks(&door);
    o.settle(&mut m, 1, "after the lost round");
    o.told_and_nobody_asked(1);
}

/// 5. Two rounds in a row were cut off: the first has its `stopped` end, the second none.
#[test]
fn two_cut_rounds_in_a_row_send_the_worker_back() {
    let o = org("lost-twice");
    let first = o.lost_start();
    o.ends_as_stopped(first);
    o.lost_start();
    let mut m = asks(&o.restarts());
    o.settle(&mut m, 1, "after the second restart");
    o.told_and_nobody_asked(1);
}

/// 6. After the restart a design round is admitted before makibad's pass, and ends the lost diff
///    round as `stopped`. That end says nothing of the head: makibad still asks.
#[test]
fn a_lost_round_ended_by_a_round_of_another_kind_is_still_lost() {
    let o = org("lost-design");
    let door = o.door();
    let _held = o.holds_a_round(&door);
    o.settle(&mut asks(&door), 1, "while the round runs");

    let door = o.restarts();
    let v = door
        .handle(
            Some(&o.worker),
            "review",
            json!({"kind": "design", "note": "The design of the test. ".repeat(20)}),
            None,
            true,
        )
        .unwrap();
    assert_eq!(v["kind"], "design", "{v}");
    assert_eq!(o.events("codex_round_ended")[0]["cause"], "stopped");
    o.settle(&mut asks(&door), 2, "after the design round");
    o.told_and_nobody_asked(1);
}

/// 7. A done report at a newer head, whatever report follows it, asks nothing at the old one.
#[test]
fn a_done_report_at_a_newer_head_asks_nothing_at_the_held_one() {
    for (name, restart, then) in [
        ("newer-same", false, None),
        ("newer-restart", true, None),
        ("newer-start", true, Some("start")),
        ("newer-blocked", true, Some("blocked")),
    ] {
        let o = org(name);
        let door = o.door();
        let _held = o.holds_a_round(&door);
        o.settle(&mut asks(&door), 1, "while the round runs");
        o.reports_at("done", NEWER);
        if let Some(state) = then {
            o.reports_at(state, NEWER);
        }
        let door = if restart { o.restarts() } else { door };
        o.settle(&mut asks(&door), 1, "before the newer head is pushed");
        o.told_and_nobody_asked(0);
    }
}

/// 7. A done report at the held head whose round is lost: the request is recorded once, the worker
///    is told once, and a further done report with no round is the person's stop. Nothing is asked
///    while the run is suspended.
#[test]
fn a_done_report_after_a_lost_round_ends_the_wait() {
    for (name, restart, suspended) in [
        ("done-same", false, false),
        ("done-restart", true, false),
        ("done-suspended", true, true),
    ] {
        let o = org(name);
        let door = o.door();
        let _held = o.holds_a_round(&door);
        o.settle(&mut asks(&door), 1, "while the round runs");
        let report = o.reports_done();
        if suspended {
            o.status("suspended");
        }
        // With no restart, a door that runs no round stands for one whose round left no record.
        let mut m = asks(&if restart { o.restarts() } else { o.door() });
        if suspended {
            o.settle(&mut m, 1, "while the run is suspended");
            o.told_and_nobody_asked(0);
            o.status("review");
        }
        o.settle(&mut m, 2, "after the report");
        o.newest_request(report, "rejected");
        o.told_and_nobody_asked(1);
        o.status_is("in_use");

        let report = o.reports_done();
        o.settle(&mut m, 3, "after the report without a round");
        o.newest_request(report, "rejected");
        assert_eq!(o.stops(), 1);
    }
}

/// 7. A done report at the held head while its round still runs: the worker is told once, and once
///    the round has passed the next done report lands the head.
#[test]
fn a_done_report_while_the_round_runs_does_not_stop_the_landing() {
    let o = org("done-running");
    let door = o.door();
    let held = o.holds_a_round(&door);
    let mut m = asks(&door);
    o.settle(&mut m, 1, "while the round runs");
    let report = o.reports_done();
    o.settle(&mut m, 2, "after the report");
    o.newest_request(report, "rejected");
    o.told_and_nobody_asked(1);

    held.passes();
    let report = o.reports_done();
    o.settle(&mut m, 3, "after the round and the next report");
    o.newest_request(report, "accepted");
    o.lands();
}

/// 8. Another request is judged while makibad's own, made after the restart, reads GitHub:
///    makibad's records nothing, and the worker is told once.
#[test]
fn a_request_judged_meanwhile_leaves_makibads_unrecorded() {
    let o = org("lost-meanwhile");
    let door = o.door();
    let _held = o.holds_a_round(&door);
    o.settle(&mut asks(&door), 1, "while the round runs");

    let door = o.restarts();
    let mut m = asks(&door);
    write(&o.gh.join("hold"), "");
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    m.pass(&w).unwrap();
    wait_for(&o.gh.join("waiting"));
    let v = door
        .handle(
            Some(&o.secretary),
            "merge",
            json!({"action": "request", "repo": o.repo, "pr": 7, "head": o.head,
                   "method": "squash"}),
            None,
            true,
        )
        .unwrap();
    assert_eq!(v["verdict"], "review_missing", "{v}");
    let judged = o.events("acceptance_gate").len();
    write(&o.gh.join("go"), "");
    o.settle(&mut m, 1, "after both requests");
    assert_eq!(o.events("acceptance_gate").len(), judged);
    o.told_and_nobody_asked(1);
}

/// 9. makibad's two doors share the rounds that run: the one that asks holds the head while the
///    other runs its round.
#[test]
fn a_round_of_makibads_other_door_is_waited_for() {
    let o = org("held-other-door");
    let door = o.door();
    let _held = o.holds_a_round(&door);
    let other = Arc::new(o.new_door().with_rounds(door.rounds()));
    o.settle(&mut asks(&other), 1, "while the other door's round runs");
    o.told_and_nobody_asked(0);
}
