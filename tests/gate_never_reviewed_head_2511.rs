//! Issue 2511: a range task's head that no diff review ever read is sent back to its worker for a
//! diff round, and the person is asked nothing. makibad asks for the merge again itself once the
//! worker reported done: a head a round passed lands, and a head left unread, by a round that
//! failed or by a worker that ran none, is the person's stop as before. A head whose round had
//! already ended with no reading is a stop at once. A refusal that waits for a round does not
//! count toward the range's pause.
//!
//! The harness is `tests/auto_merge_tests_yes_2252.rs`'s, trimmed (that file keeps its own): a
//! local origin publishes `refs/pull/<n>/head`, the project's clone sits in the repositories
//! folder, and `gh` is a stand-in script (`MAKIBA_GH`). The door is called in process; no makibad
//! loop runs, the test calls `AutoMerge::pass` itself. Every case runs under `merge_approval_mode`
//! `acceptance`; the pull request only adds a test, with no test commit. A round that runs is a
//! real `review` call whose stand-in reader waits (Issue 2857: the gate reads from the door which
//! round runs).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

/// The stand-in for `gh`, as `tests/auto_merge_tests_yes_2252.rs`'s.
const STAND_IN: &str = r#"#!/bin/sh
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

/// The reader: it waits until `.go` is there, then answers that it read the diff and found nothing.
const READER: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
: > "$0.waiting"
i=0
while [ ! -e "$0.go" ] && [ "$i" -lt 3000 ]; do sleep 0.02; i=$((i + 1)); done
echo '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", home.path().join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", home.path().join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", home.path().join("share"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::remove_var(auto_merge::AFTER_ENV);
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One project's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    /// The key of the worker of `t1`.
    worker: String,
    base: String,
    /// The pull requests' head: it only adds a test, and its CI passed.
    head: String,
}

/// A diff round of the worker of `t1` whose reader waits. It is let go when this is dropped, also
/// when an assertion before it fails.
struct Held {
    go: PathBuf,
    round: Option<JoinHandle<Response>>,
}

impl Held {
    /// The reader answers, and the round is answered as passed.
    fn passes(mut self) {
        std::fs::write(&self.go, "").unwrap();
        let v = self.round.take().unwrap().join().unwrap();
        assert_eq!(v.as_ref().unwrap()["verdict"], json!("passed"), "{v:?}");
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

impl Case {
    /// PR 7 of the range task `t1`, whose worker is at work: the head adds `tests/test_new.py`
    /// alone, its CI passed, it is told ready for the queue, and no diff review ever ran.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        let git = |args: &[&str]| git_in(&origin, args);
        let commit = |msg: &str, files: &[(&str, &str)]| {
            for (path, content) in files {
                let dest = origin.join(path);
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, content).unwrap();
            }
            git(&["add", "--all"]);
            git(&["commit", "-q", "-m", msg]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q", "-b", "main"]);
        let base = commit(
            "base",
            &[
                ("calc.py", "def add(a, b):\n    return a + b\n"),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &url,
            ],
        );
        git(&["checkout", "-q", "-b", "feature"]);
        let head = commit(
            "test: add is tested",
            &[(
                "tests/test_new.py",
                "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n",
            )],
        );

        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let put = |file: &str, v: Value| std::fs::write(gh.join(file), format!("{v}\n")).unwrap();
        put(
            &format!("{head}.check-runs"),
            json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                   "completed_at": T1, "suite": 1}),
        );
        put(
            &format!("{head}.runs"),
            json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]}),
        );
        put(
            "read.json",
            json!({"data": {"repository": {"pullRequest": {
                "id": "PR_x", "state": "OPEN", "headRefOid": head,
                "isMergeQueueEnabled": false, "isInMergeQueue": false,
                "mergeQueueEntry": Value::Null, "mergeCommit": Value::Null,
                "mergedAt": Value::Null}}}}),
        );

        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &url],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [name],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let bin = |name: &str| state.join("bin").join(name);
        for (name, text) in [
            ("reader/codex", READER),
            ("fresh/claude", "#!/bin/sh\nexit 1\n"),
            // It drops its own arguments and runs the reader as its child, as bubblewrap does.
            (
                "boundary/bwrap",
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\n\"$@\"\nexit $?\n",
            ),
        ] {
            std::fs::create_dir_all(bin(name).parent().unwrap()).unwrap();
            common::exe::write(&bin(name), text);
        }
        let door = Arc::new(
            Door::new(w, Arc::new(Stub::new()), "claude_code".into())
                .with_review_programs(bin("reader/codex"), bin("fresh/claude"))
                .with_review_boundary(bin("boundary/bwrap"))
                .with_review_waits(vec![Duration::from_millis(5)]),
        );
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            worker: String::new(),
            base,
            head,
        };
        c.pull_request("t1", 7);
        let run: i64 = c
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        c.worker = issue_key(
            &StateWriter::open(&c.db).unwrap(),
            Role::Worker,
            &makiba::spec::worker_agent_id("t1"),
            Some(run),
            Some("t1-s1"),
        )
        .unwrap();
        c
    }

    /// The worker of `t1` runs a diff round at the head, through the door, whose reader waits.
    fn holds_a_round(&self) -> Held {
        let home = std::fs::canonicalize(init()).unwrap();
        let state = self.db.parent().unwrap();
        let worktree = home.join("workers").join(&self.name).join("t1");
        makiba::daemon::run_repo::create(
            &home.join("repos").join(&self.name),
            &makiba::daemon::run_repo::dir(&state.join("settings"), "t1"),
            &worktree,
            "makiba/t1",
            "main",
            &state.join("git-hooks"),
        )
        .unwrap();
        let origin = self.origin.to_str().unwrap();
        git_in(&worktree, &["fetch", "-q", origin, "feature"]);
        git_in(&worktree, &["reset", "-q", "--hard", &self.head]);
        let c = self.conn();
        c.execute(
            "UPDATE runs SET branch = 'makiba/t1' WHERE task_id = 't1'",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE run_launch SET worktree = ?1 WHERE spawn_id = 't1-s1'",
            [worktree.to_str().unwrap()],
        )
        .unwrap();

        let reader = state.join("bin/reader/codex");
        let (door, worker) = (Arc::clone(&self.door), self.worker.clone());
        let held = Held {
            go: reader.with_extension("go"),
            round: Some(std::thread::spawn(move || {
                let args = json!({"kind": "diff"});
                door.handle(Some(&worker), "review", args, None, true)
            })),
        };
        // A hang watchdog only.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !reader.with_extension("waiting").exists() {
            assert!(Instant::now() < deadline, "the reader never waited");
            std::thread::sleep(Duration::from_millis(10));
        }
        held
    }

    /// `task`, a code task of the range at work, has PR `pr` at the head: CI passed there and it
    /// is told ready for the queue.
    fn pull_request(&self, task: &str, pr: i64) {
        git_in(
            &self.origin,
            &["update-ref", &format!("refs/pull/{pr}/head"), &self.head],
        );
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": self.head,
                          "headRefName": format!("makiba/{task}")});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        StateWriter::open(&self.db)
            .unwrap()
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: &self.name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let c = self.conn();
        c.execute(
            "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
            [task],
        )
        .unwrap();
        c.execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             SELECT id, ?1 || '-s1', 'code', 'fake', 'b', '/nonexistent', 'verified'
               FROM runs WHERE task_id = ?1",
            [task],
        )
        .unwrap();
        c.execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
             SELECT ?1, ?2, ?3, id FROM runs WHERE task_id = ?4",
            rusqlite::params![self.repo, pr, self.head, task],
        )
        .unwrap();
        self.append(
            task,
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": self.head, "status": "passed",
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
        self.append(
            task,
            "queue_readiness",
            json!({"repo": self.repo, "pr": pr, "head_oid": self.head, "task_id": task,
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// An event of `task` written as makibad writes it, outside the door.
    fn append(&self, task: &str, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    /// The worker of `t1` reports done at `head`, as the door records it: its message, its
    /// `worker_reported`, whose id is the answer, and its run in review.
    fn reports_done_at(&self, head: &str) -> i64 {
        let ev = self.append("t1", "message_sent", json!({}));
        self.conn()
            .execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, body)
                 VALUES (?1, ?2, 'secretary', 'report_done', 'r')",
                rusqlite::params![ev, makiba::spec::worker_agent_id("t1")],
            )
            .unwrap();
        let report = self.append(
            "t1",
            "worker_reported",
            json!({"task": "t1", "state": "done", "review": Value::Null, "head": head}),
        );
        self.conn()
            .execute("UPDATE runs SET status = 'review' WHERE task_id = 't1'", [])
            .unwrap();
        report
    }

    fn reports_done(&self) -> i64 {
        self.reports_done_at(&self.head)
    }

    /// A diff round of the worker of `t1` starts at the head, as the door records it; its id.
    fn round_starts(&self) -> i64 {
        self.append(
            "t1",
            "codex_round_started",
            json!({"task": "t1", "mode": "diff", "head": self.head, "round": 1, "allowed": 3,
                   "ended_recorded": true}),
        )
    }

    /// The round `started` ends, as the door records it.
    fn round_ends(&self, started: i64) {
        self.append(
            "t1",
            "codex_round_ended",
            json!({"task": "t1", "mode": "diff", "started": started, "counted": true}),
        );
    }

    /// The review command of `task`'s worker answers `verdict` for the head.
    fn review_answers(&self, task: &str, verdict: &str) {
        self.review_answers_at(task, verdict, &self.head);
    }

    fn review_answers_at(&self, task: &str, verdict: &str, head: &str) {
        let answer = json!({"verdict": verdict, "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    makiba::spec::worker_agent_id(task),
                    json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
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

    /// `(idem, status)` of every merge request of makibad's, oldest first.
    fn makibad_requests(&self) -> Vec<(String, String)> {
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
    /// recorded; then assert that it made no more than `n`. A request the door refuses with
    /// nothing recorded is made again by a later pass: so ends one whose wait began, by the wall
    /// clock, after now (the host's clock was set back meanwhile).
    fn settle(&self, m: &mut AutoMerge, n: usize, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        // A hang watchdog only: the pass reports the request's end itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            let mine = self.makibad_requests();
            if m.in_flight() == 0
                && mine.len() >= n
                && self.events("merge_auto_requested").len() == mine.len()
            {
                assert_eq!(mine.len(), n, "{when}: {mine:?}");
                break;
            }
            assert!(Instant::now() < deadline, "{when}: not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The secretary's merge request of PR `pr` at the head, refused for its review.
    fn refused(&self, pr: i64) {
        let v = self
            .door
            .handle(
                Some(&self.secretary),
                "merge",
                json!({"action": "request", "repo": self.repo, "pr": pr, "head": self.head,
                       "method": "squash"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"));
        assert_eq!(
            (&v["status"], &v["verdict"]),
            (&json!("refused"), &json!("review_missing")),
            "{v}"
        );
    }

    /// The status of each stop of `line` makibad wrote for the person, oldest first. No pending
    /// entry may say that nobody is asked, the words of a refusal that waits for a round.
    fn stops_of(&self, line: &str) -> Vec<String> {
        let db = self.conn();
        let waits: i64 = db
            .query_row(
                "SELECT count(*) FROM pending
                 WHERE question || coalesce(context_json, '') LIKE '%nobody is asked%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(waits, 0, "a pending entry says that nobody is asked");
        let mut st = db
            .prepare(
                "SELECT status FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad'
                   AND json_extract(context_json, '$.stop_line') = ?1 ORDER BY id",
            )
            .unwrap();
        st.query_map([line], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn stops(&self) -> Vec<String> {
        self.stops_of("gate")
    }

    /// The person has one gate stop, and it gives the refusal's reason in the words it had before
    /// Issue 2511.
    fn one_stop_in_the_words_of_before(&self) {
        assert_eq!(self.stops(), ["escalated"]);
        let context: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'gate'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            context.contains(
                "lets no code pull request land without a passed diff review of this head: the \
                 person merges it in the GitHub web UI"
            ),
            "{context}"
        );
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

    /// The notices makibad sent to the worker of `t1`.
    fn told(&self) -> Vec<String> {
        self.notices(&makiba::spec::worker_agent_id("t1"))
    }

    /// The newest judgement refused the head for its review.
    fn judged_unreviewed(&self) {
        let gate = self.events("acceptance_gate");
        let last = gate.last().expect("the gate judged the head");
        assert_eq!(last["verdict"], json!("review_missing"), "{last}");
        assert_eq!(last["allow"], json!(false), "{last}");
    }

    /// The newest judgement waits for a round, and there is no pending entry of any kind.
    fn waits_and_asks_nobody(&self) {
        let gate = self.events("acceptance_gate");
        let last = gate.last().expect("the gate judged the head");
        assert_eq!(last["waits_for_round"], json!(true), "{last}");
        let entries: i64 = self
            .conn()
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap();
        assert_eq!(entries, 0, "an entry was written while the head waits");
    }

    /// The worker reported done and makibad's first request was refused: the worker is sent back
    /// for a round, and the person is asked nothing.
    fn sent_back(&self, m: &mut AutoMerge) {
        self.reports_done();
        self.settle(m, 1, "the first request");
        self.judged_unreviewed();
        self.waits_and_asks_nobody();
        let told = self.told();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains(&self.head) && told[0].contains("Run one diff round"),
            "{told:?}"
        );
    }

    /// makibad's second request follows the done report `report`, with `status`.
    fn asked_again_after(&self, report: i64, status: &str) {
        let mine = self.makibad_requests();
        assert_eq!(mine.len(), 2, "{mine:?}");
        assert!(mine[1].0.ends_with(&format!("#round-{report}")), "{mine:?}");
        assert_eq!(mine[1].1, status, "{mine:?}");
    }
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

#[test]
fn a_done_report_at_a_head_no_review_read_sends_the_worker_back_and_a_passed_round_lands() {
    let c = Case::new("never1");
    let mut m = no_time(&c);
    c.sent_back(&mut m);
    // The secretary is not told that the person merges it.
    let said = c.notices("secretary").join("\n");
    assert!(said.contains("asks again"), "{said}");
    assert!(!said.contains("web UI"), "{said}");

    // Nothing more is asked or told while the worker has not reported done again, though the
    // round passed: a finding may bring a new head.
    c.settle(&mut m, 1, "after the refusal");
    let started = c.round_starts();
    c.review_answers("t1", "passed");
    c.round_ends(started);
    c.settle(&mut m, 1, "before the report");

    let report = c.reports_done();
    c.settle(&mut m, 2, "after the report");
    c.asked_again_after(report, "accepted");
    assert_eq!(c.events("merge_attempted").len(), 1);
    assert!(c.stops().is_empty(), "{:?}", c.stops());
    c.settle(&mut m, 2, "after the second request");
    assert_eq!(c.told().len(), 1, "{:?}", c.told());
}

#[test]
fn a_first_round_still_running_is_waited_for_and_told_to_nobody() {
    let c = Case::new("never2");
    let mut m = no_time(&c);
    let round = c.holds_a_round();
    c.settle(&mut m, 1, "while the round runs");
    c.judged_unreviewed();
    c.waits_and_asks_nobody();
    assert!(c.told().is_empty(), "{:?}", c.told());

    round.passes();
    let report = c.reports_done();
    c.settle(&mut m, 2, "after the report");
    c.asked_again_after(report, "accepted");
    assert!(c.stops().is_empty(), "{:?}", c.stops());
}

#[test]
fn a_refusal_that_waits_for_a_round_does_not_count_toward_the_pause() {
    let c = Case::new("never3");
    let _round = c.holds_a_round();
    c.refused(7);
    assert!(c.stops().is_empty(), "{:?}", c.stops());

    // Another pull request of the range is refused with a stop: the range's first that counts.
    c.pull_request("t2", 8);
    c.review_answers("t2", "not-established");
    c.refused(8);
    assert_eq!(c.stops(), ["escalated"]);
    assert!(
        c.stops_of("pause").is_empty(),
        "one stop paused the range: {:?}",
        c.stops_of("pause")
    );
    let status: String = c
        .conn()
        .query_row("SELECT status FROM ranges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "active");
}

#[test]
fn a_round_that_left_the_head_unread_or_failed_is_still_a_stop() {
    // The reader answered that it established nothing.
    let c = Case::new("never4");
    c.review_answers("t1", "not-established");
    c.reports_done();
    c.settle(&mut no_time(&c), 1, "an unread round");
    c.judged_unreviewed();
    assert_eq!(c.stops(), ["escalated"]);
    assert!(c.told().is_empty(), "{:?}", c.told());

    // The round ended with no answer.
    let c = Case::new("never5");
    let started = c.round_starts();
    c.round_ends(started);
    c.reports_done();
    c.settle(&mut no_time(&c), 1, "a failed round");
    c.judged_unreviewed();
    c.one_stop_in_the_words_of_before();
    assert!(c.told().is_empty(), "{:?}", c.told());
}

#[test]
fn a_failed_round_after_an_older_heads_passed_review_is_a_stop_at_once() {
    let c = Case::new("never9");
    c.review_answers_at("t1", "passed", &c.base);
    let started = c.round_starts();
    c.review_answers("t1", "not-established");
    c.round_ends(started);
    c.reports_done();
    c.settle(&mut no_time(&c), 1, "a failed round at the newer head");
    c.judged_unreviewed();
    assert_eq!(c.stops(), ["escalated"]);
    assert!(c.told().is_empty(), "{:?}", c.told());
}

#[test]
fn a_done_report_after_a_failed_round_or_none_reaches_the_stop_by_itself() {
    // The worker was sent back, and its round established nothing.
    let c = Case::new("never6");
    let mut m = no_time(&c);
    c.sent_back(&mut m);
    let started = c.round_starts();
    c.review_answers("t1", "not-established");
    c.round_ends(started);
    let report = c.reports_done();
    c.settle(&mut m, 2, "after the failed round");
    c.asked_again_after(report, "rejected");
    c.one_stop_in_the_words_of_before();

    // The worker was sent back, and ran no round.
    let c = Case::new("never7");
    let mut m = no_time(&c);
    c.sent_back(&mut m);
    let report = c.reports_done();
    c.settle(&mut m, 2, "after the report without a round");
    c.asked_again_after(report, "rejected");
    c.one_stop_in_the_words_of_before();
    assert_eq!(c.told().len(), 1, "{:?}", c.told());
    // The stop is the person's: a further report asks nothing.
    c.reports_done();
    c.settle(&mut m, 2, "after a further report");
}

#[test]
fn a_done_report_that_names_a_newer_head_asks_nothing_at_the_old_one() {
    let c = Case::new("never8");
    let mut m = no_time(&c);
    c.sent_back(&mut m);
    c.reports_done_at("dddddddddddddddddddddddddddddddddddddddd");
    c.settle(&mut m, 1, "before the newer head is pushed");
    assert!(c.stops().is_empty(), "{:?}", c.stops());
}
