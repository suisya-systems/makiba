//! Issue 948 (docs/design/stop-pass.md sections 2 to 5.1 and 7.1): the person's `makiba pass`
//! lets one stopped case of the merge gate past it, once, recorded.
//!
//! A range task's pull request under `merge_approval_mode` `acceptance` whose head its diff review
//! left unread (`not-established`) is refused `review_missing`: a stop of line `gate` whose entry carries the case (`pass`).
//! The person passes it with `makiba pass` (the real binary, over the door's test endpoint): the
//! entry is answered `passed` and `stop_passed` is written. The secretary's next `merge` request at
//! that head is allowed by the pass, its attempt claims it (`stop_pass_used`), and makibad's merge
//! pass lands it. A `gate` query claims nothing; another reason, another head, a failed CI, a
//! second request after a failed act and the secretary's `answer` find no pass to claim; an entry
//! whose texts do not give its sums is neither shown nor sent.
//!
//! The world is that of `tests/merge_act.rs`, copied (that file keeps its own): a local origin
//! publishes `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh`
//! is a stand-in script that answers from files of the case's folder and logs every call.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::merge::Merge;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
const MERGE_SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdef0123";
const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`, as `tests/merge_act.rs` has it, and a file `fail` in the case's folder
/// makes every call fail (a read of GitHub that fails).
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
echo "$*" >> "$dir/calls"
if [ -e "$dir/fail" ]; then echo "no auth" >&2; exit 1; fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
moved() { if [ -e "$dir/read.after.json" ]; then cat "$dir/read.after.json" > "$dir/read.json"; fi; }
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *enqueuePullRequest*) cat "$dir/enqueue.out"; moved; exit "$(cat "$dir/enqueue.exit")" ;;
  *"-X PUT"*) cat "$dir/put.out"; moved; exit "$(cat "$dir/put.exit")" ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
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
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "10");
        }
        makiba::transport::allow_test_endpoints();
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

/// One pull request's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    /// The pull request's head, judged.
    head: String,
}

impl Case {
    /// PR 7 of task `t1`, a task of a range approved under `acceptance`: the test commit failed
    /// CI and the head passed it, but the worker's diff review left it unread, so the gate refuses
    /// the head `review_missing`. GitHub reads it open at the head, and the REST merge lands.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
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
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        c.commit("fix", &[("calc.py", Some(FIXED))]);
        c.head = c.ci_all(7);
        c.tie(7, &c.head);
        c.review_answers(&c.head, "not-established", 0);
        c.in_range();
        c.read(&c.head);
        c.put(
            "HTTP/2.0 200 OK\nContent-Type: application/json; charset=utf-8\n\n",
            0,
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Publish `head` as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A `ci_completed` row, written while no makibad runs.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.append(
            "ci_completed",
            None,
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// Publish HEAD as PR `pr`: every commit of the PR but its head failed the job `test`, the
    /// head passed it, all on base C. Its head.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.publish_at(pr, &head);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            self.answer(
                sha,
                "check-runs",
                &[
                    json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1}),
                ],
            );
            self.answer(
                sha,
                "runs",
                &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
            );
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
        self.ci(pr, "passed", &head);
        head
    }

    /// The code task `t1` is launched, and a watch ties it to PR `pr` at `head`; no review.
    fn tie(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
            &[&run],
        );
        t(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
            &[&self.repo, &pr, &head, &run],
        );
    }

    /// A diff review of `head` by the worker of `t1` that passed with `blockers` blockers.
    fn review(&self, head: &str, blockers: i64) {
        self.review_answers(head, "passed", blockers);
    }

    /// A diff review of `head` by the worker of `t1` that answered `verdict`.
    fn review_answers(&self, head: &str, verdict: &str, blockers: i64) {
        let w = StateWriter::open(&self.db).unwrap();
        let answer = json!({"verdict": verdict, "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": blockers, "major": 0, "minor": 0}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// Make `t1` a task of a range of this project approved under `acceptance`.
    fn in_range(&self) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[1]', 1, 5, 'h', 'secretary',
                         'active', 'acceptance', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [self.name.as_str()],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        w.conn()
            .execute("UPDATE runs SET range_id = ?1 WHERE task_id = 't1'", [id])
            .unwrap();
    }

    /// The GraphQL read of PR 7: open at `head`, no merge queue.
    fn read(&self, head: &str) {
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{}", self.name), "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null,
        }}}});
        std::fs::write(self.gh.join("read.json"), v.to_string()).unwrap();
    }

    /// The REST merge's answer: `head` (the status line and headers) and the body, and the exit.
    fn put(&self, head: &str, exit: i32) {
        let body = json!({"sha": MERGE_SHA, "merged": true, "message": "Pull Request successfully merged"});
        self.put_raw(&format!("{head}{body}\n"), exit);
    }

    fn put_raw(&self, out: &str, exit: i32) {
        std::fs::write(self.gh.join("put.out"), out).unwrap();
        std::fs::write(self.gh.join("put.exit"), exit.to_string()).unwrap();
    }

    fn handle(&self, key: &str, verb: &str, args: Value, tool: bool) -> Result<Value, DoorError> {
        self.door.handle(Some(key), verb, args, None, tool)
    }

    /// Issue 2021: the PR watch's `queue_readiness` `ready` of `head` of PR `pr`, which a merge
    /// request at that head needs.
    fn told_ready(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "queue_readiness",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": pr, "head_oid": head,
                                  "verdict": "ready"})),
            ..Default::default()
        })
        .unwrap();
    }

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.handle(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
            true,
        )
        .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The person's `gate` query of PR 7 at `head`.
    fn gate(&self, head: &str) -> Value {
        self.handle(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": 7, "head": head}),
            false,
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The person's `pass` of entry `id`, as the door sees it, with the sum the entry shows.
    fn pass_in_process(&self, id: i64) -> Result<Value, DoorError> {
        let sum = self.context(id)["pass"]["case_sum"].clone();
        self.handle(&self.person, "pass", json!({"id": id, "shown": sum}), false)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// `(id, payload)` of every event of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|r| {
            let (id, t) = r.unwrap();
            (id, serde_json::from_str(&t).unwrap())
        })
        .collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.events(kind).len()
    }

    /// The stops makibad wrote of line `gate`: (id, status, key, answer), oldest first.
    fn gate_stops(&self) -> Vec<(i64, String, String, Option<String>)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, status, json_extract(context_json, '$.key'), answer FROM pending
                 WHERE json_extract(context_json, '$.by') = 'makibad'
                   AND json_extract(context_json, '$.stop_line') = 'gate' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn context(&self, id: i64) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// The notices makibad wrote to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Whether every `merge_attempted` has an outcome.
    fn settled(&self) -> bool {
        let outcomes: Vec<i64> = [
            "merge_done",
            "merge_enqueued",
            "merge_failed",
            "merge_unknown",
        ]
        .iter()
        .flat_map(|k| self.events(k))
        .filter_map(|(_, v)| v["attempt"].as_i64())
        .collect();
        self.events("merge_attempted")
            .iter()
            .all(|(id, _)| outcomes.contains(id))
    }

    /// makibad's merge pass, until every attempt has its outcome (at most 30 s).
    fn run_passes(&self) {
        let mut m = Merge::new();
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if self.settled() {
                break;
            }
            assert!(Instant::now() < deadline, "no outcome within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// An event written as makibad or a test writes it, outside the door.
    fn append(&self, kind: &str, task: Option<&str>, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap()
    }

    /// The refusal at the head: one escalated `gate` stop that carries the case; its id.
    fn refused(&self) -> i64 {
        let v = self.request(&self.head);
        assert_eq!(
            (&v["status"], &v["verdict"]),
            (&json!("refused"), &json!("review_missing")),
            "{v}"
        );
        let stops = self.gate_stops();
        assert_eq!(stops.len(), 1, "{stops:?}");
        assert_eq!(stops[0].1, "escalated", "{stops:?}");
        let pass = &self.context(stops[0].0)["pass"];
        assert_eq!(pass["holder"], json!("gate"), "{pass}");
        assert_eq!(pass["case"]["head"], json!(self.head), "{pass}");
        assert_eq!(pass["case"]["verdict"], json!("review_missing"), "{pass}");
        stops[0].0
    }

    /// The refusal at the head, passed by the person in process; the entry's id and the
    /// `stop_passed` event's id.
    fn passed(&self) -> (i64, i64) {
        let id = self.refused();
        let v = self
            .pass_in_process(id)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        assert_eq!(v["status"], json!("passed"), "{v}");
        (id, v["event"].as_i64().unwrap())
    }

    /// The `makiba` binary as the person, on this case's `state.db`, with `door` as the door.
    fn makiba(&self, door: &Path, args: &[&str]) -> std::process::Output {
        let key = self.tmp.path().join("person.key");
        std::fs::write(&key, &self.person).unwrap();
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.db.parent().unwrap())
            .env("MAKIBA_PERSON_KEY", &key)
            .env("MAKIBA_DOOR", door)
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .output()
            .unwrap()
    }

    /// The door served on a test endpoint at a path of this case: one JSON line in, one out.
    fn serve(&self) -> PathBuf {
        let path = self.tmp.path().join("door.sock");
        let listener = makiba::transport::listen(&path).unwrap();
        let door = Arc::clone(&self.door);
        std::thread::spawn(move || {
            listener.serve(move |s| {
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_err() {
                    return;
                }
                let req: Value = serde_json::from_str(&line).unwrap_or_default();
                let answer = match door.handle(
                    req["key"].as_str(),
                    req["verb"].as_str().unwrap_or_default(),
                    req.get("args").cloned().unwrap_or_else(|| json!({})),
                    req["idem"].as_str(),
                    false,
                ) {
                    Ok(v) => json!({"ok": true, "result": v}),
                    Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                     "message": e.message, "hint": e.hint}}),
                };
                let mut s = s;
                let _ = writeln!(s, "{answer}");
            })
        });
        path
    }
}

/// No `stop_pass_used` was written, and no attempt.
fn nothing_claimed(c: &Case) {
    assert_eq!(c.count("stop_pass_used"), 0);
    assert_eq!(c.count("merge_attempted"), 0);
}

// ---- 1. a passed stop lands ----------------------------------------------------------------------

#[test]
fn a_review_missing_stop_passed_with_makiba_pass_lands_once() {
    let c = Case::new("passlands");
    let id = c.refused();
    let door = c.serve();
    let out = c.makiba(&door, &["pass", &id.to_string(), "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let sum = c.context(id)["pass"]["case_sum"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(stdout.contains("verdict: review_missing"), "{stdout}");
    assert!(stdout.contains(&format!("case sum: {sum}")), "{stdout}");

    let stops = c.gate_stops();
    assert_eq!(
        (stops[0].1.as_str(), stops[0].3.as_deref()),
        ("answered", Some("passed")),
        "{stops:?}"
    );
    let passed = c.events("stop_passed");
    assert_eq!(passed.len(), 1, "{passed:?}");
    let (event, p) = &passed[0];
    assert_eq!(
        (&p["pending_id"], &p["holder"], &p["case_sum"]),
        (&json!(id), &json!("gate"), &json!(sum)),
        "{p}"
    );
    assert!(
        c.notices()
            .last()
            .unwrap()
            .contains("The person passed the merge gate's stop"),
        "{:?}",
        c.notices()
    );

    let v = c.request(&c.head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let attempt = v["attempt"].as_i64().unwrap();
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0].1["pass"], json!(event), "{}", attempts[0].1);
    let used = c.events("stop_pass_used");
    assert_eq!(used.len(), 1, "{used:?}");
    assert_eq!(
        (&used[0].1["pass_event"], &used[0].1["where"]),
        (&json!(event), &json!({"merge_attempted": attempt})),
        "{}",
        used[0].1
    );
    let gate = c.events("acceptance_gate").pop().unwrap().1;
    assert_eq!(gate["allow"], json!(true), "{gate}");
    assert_eq!(
        gate["pass"],
        json!({"event": event, "pending_id": id}),
        "{gate}"
    );

    c.run_passes();
    let done = c.events("merge_done");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0].1["attempt"], json!(attempt));
}

// ---- 2. a gate query claims nothing --------------------------------------------------------------

#[test]
fn a_gate_query_names_the_pass_and_claims_nothing() {
    let c = Case::new("passquery");
    let (_, event) = c.passed();
    let v = c.gate(&c.head);
    assert_eq!(v["allow"], json!(false), "{v}");
    assert_eq!(v["pass"], json!(event), "{v}");
    nothing_claimed(&c);
    let v = c.request(&c.head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.count("stop_pass_used"), 1);
}

// ---- 3. another reason at the same head ----------------------------------------------------------

#[test]
fn another_reason_at_the_same_head_is_a_new_stop_and_the_pass_is_not_claimed() {
    let c = Case::new("passreason");
    let (id, _) = c.passed();
    // A review with a blocker: still `review_missing`, with another reason.
    c.review(&c.head, 1);
    let v = c.request(&c.head);
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("review_missing")),
        "{v}"
    );
    nothing_claimed(&c);
    let stops = c.gate_stops();
    assert_eq!(stops.len(), 2, "{stops:?}");
    assert_eq!((stops[0].0, stops[0].1.as_str()), (id, "answered"));
    assert_eq!(stops[1].1, "escalated", "{stops:?}");
    assert_ne!(stops[0].2, stops[1].2, "{stops:?}");
}

// ---- 4. a new head -------------------------------------------------------------------------------

#[test]
fn a_new_head_is_stopped_again_and_the_pass_is_not_claimed() {
    let c = Case::new("passnewhead");
    c.passed();
    c.commit("more", &[("README", Some("x\n"))]);
    let head = c.ci_all(7);
    c.review_answers(&head, "not-established", 0);
    c.append(
        "fix_pushed",
        Some("t1"),
        json!({"repo": c.repo, "pr": 7, "head_oid": head, "task_id": "t1"}),
    );
    let v = c.request(&head);
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("review_missing")),
        "{v}"
    );
    nothing_claimed(&c);
    let stops = c.gate_stops();
    let last = stops.last().unwrap();
    assert_eq!(last.1, "escalated", "{stops:?}");
    assert_eq!(c.context(last.0)["pass"]["case"]["head"], json!(head));
}

// ---- 5. a second merge after a failed act --------------------------------------------------------

#[test]
fn a_second_merge_at_the_same_head_finds_the_pass_spent() {
    let c = Case::new("passspent");
    let (_, event) = c.passed();
    c.put_raw(
        "HTTP/2.0 405 Method Not Allowed\nContent-Type: application/json\n\n{\"message\":\"Pull Request is not mergeable\"}\n",
        1,
    );
    let v = c.request(&c.head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    c.run_passes();
    assert_eq!(c.count("merge_failed"), 1);

    let v = c.request(&c.head);
    assert_eq!(
        (&v["status"], &v["verdict"]),
        (&json!("refused"), &json!("review_missing")),
        "{v}"
    );
    assert_eq!(c.count("stop_pass_used"), 1);
    assert_eq!(c.count("merge_attempted"), 1);
    let stops = c.gate_stops();
    let last = stops.last().unwrap();
    assert_eq!(last.1, "escalated", "{stops:?}");
    assert!(last.2.ends_with(&format!("#after-{event}")), "{stops:?}");
}

// ---- 6. the secretary's answer passes nothing ----------------------------------------------------

#[test]
fn the_secretarys_answer_yes_passes_nothing_and_its_pass_is_denied() {
    let c = Case::new("passsecretary");
    let id = c.refused();
    let sum = c.context(id)["pass"]["case_sum"].clone();
    let denied = c
        .handle(&c.secretary, "pass", json!({"id": id, "shown": sum}), false)
        .unwrap_err();
    assert_eq!(denied.kind, ErrorKind::Denied, "{denied:?}");
    c.handle(
        &c.secretary,
        "answer",
        json!({"id": id, "answer": "yes"}),
        true,
    )
    .unwrap_or_else(|e| panic!("answer: {e:?}"));
    let v = c.request(&c.head);
    assert_eq!(v["status"], json!("refused"), "{v}");
    nothing_claimed(&c);
    assert_eq!(c.count("stop_passed"), 0);
}

// ---- 7. a head whose CI did not pass there -------------------------------------------------------

#[test]
fn a_pass_is_not_claimed_when_the_newest_ci_is_failed_missing_or_at_another_head() {
    for (name, newest) in [
        ("passcifailed", Some("failed")),
        ("passcimissing", None),
        ("passciother", Some("passed")),
    ] {
        let c = Case::new(name);
        c.passed();
        match newest {
            Some("failed") => c.ci(7, "failed", &c.head),
            Some(_) => c.ci(7, "passed", &"e".repeat(40)),
            None => {
                c.conn()
                    .execute("DELETE FROM events WHERE kind = 'ci_completed'", [])
                    .unwrap();
            }
        }
        let v = c.request(&c.head);
        assert_eq!(v["status"], json!("refused"), "{name}: {v}");
        nothing_claimed(&c);
    }
}

// ---- 8. texts that do not give their sums --------------------------------------------------------

#[test]
fn makiba_pass_shows_and_sends_nothing_for_texts_that_do_not_give_their_sums() {
    let c = Case::new("passtampered");
    let id = c.refused();
    c.conn()
        .execute(
            "UPDATE pending SET context_json =
               json_set(context_json, '$.pass.texts.reason', 'another reason') WHERE id = ?1",
            [id],
        )
        .unwrap();
    let nowhere = c.tmp.path().join("no-door.sock");
    let out = c.makiba(&nowhere, &["pass", &id.to_string(), "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{stdout}\n{stderr}"
    );
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("do not give its sums"), "{stderr}");
    assert!(!stderr.contains("not running"), "{stderr}");
    assert_eq!(c.count("stop_passed"), 0);
    assert_eq!(c.gate_stops()[0].1, "escalated");
}

// ---- 9. a failed read after the refusal ----------------------------------------------------------

#[test]
fn a_failed_read_after_the_refusal_leaves_the_stop_with_its_case_as_the_one_question() {
    let c = Case::new("passread");
    let id = c.refused();
    std::fs::write(c.gh.join("fail"), "").unwrap();
    let v = c.request(&c.head);
    assert_eq!(v["verdict"], json!("unavailable"), "{v}");
    let escalated: Vec<i64> = c
        .conn()
        .prepare("SELECT id FROM pending WHERE status = 'escalated'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(escalated, vec![id]);
}
