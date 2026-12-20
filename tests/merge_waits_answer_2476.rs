//! Issue 2476 (step S-29): an unanswered question of a task to the person keeps its pull request
//! from landing.
//!
//! While a question of a task that follows the pull request was put to the person and is not
//! answered, makibad does not ask for its merge, and the door refuses every merge request of it
//! (the secretary's, the person's, the person's `merge approve`), naming the entry, before the
//! gate judges anything and again in the request's final transaction. The refusal is not the
//! head's request: makibad asks for the head itself once the entry is answered yes or withdrawn.
//! An answer other than yes keeps the stop until a head is pushed after the answer. Entries that
//! are not a question about the change (a read path, the gate's own stop, a screen prompt, entries
//! of no task) keep nothing.
//!
//! The harness is `tests/hold_refuses_merge_1976.rs`'s, copied and cut down: a local origin
//! publishes `refs/pull/<n>/head`, the project's clone sits in the repositories folder, and `gh`
//! is a stand-in script (`MAKIBA_GH`) that answers from files of the case's folder; while the file
//! `hold` of that folder exists, a call waits after it wrote `reached`. The door is called in
//! process; no makibad loop runs, the test calls `AutoMerge::pass` itself. Every case runs under
//! `merge_approval_mode` `acceptance`, but for the one project set to `human`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::{self, AutoMerge};
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`, as `tests/hold_refuses_merge_1976.rs`'s, with the `hold` file.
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
if [ -e "$dir/hold" ]; then
  : > "$dir/reached"
  while [ -e "$dir/hold" ]; do sleep 0.02; done
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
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

/// One pull request's world: an origin, the project's clone, `state.db` and the door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    base: String,
    /// PR 7's head, judged.
    head: String,
}

impl Case {
    /// Task `t1`, in use; PR 7 of `t1` passed, reviewed and told ready.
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
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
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
        c.reviewed(7, &c.head);
        c.read(&c.head);
        c.ready(&c.head.clone());
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content.unwrap()).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Publish `head` as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish_at(&self, pr: i64, head: &str) {
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head,
                          "headRefName": "makiba/t1"});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// An event of task `t1` written as makibad writes it, outside the door.
    fn append(&self, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap()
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
            self.append(
                "ci_completed",
                json!({"repo": self.repo, "pr": pr, "head_oid": sha,
                       "status": if ok { "passed" } else { "failed" },
                       "fail_count": 0, "pending_count": 0, "total_checks": 1,
                       "probe_attempts": 1}),
            );
        }
        head
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR `pr`.
    fn reviewed(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [&run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
        self.review_passed(head);
    }

    /// A passed, clean diff review of `head` by task `t1`.
    fn review_passed(&self, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [
                    &makiba::spec::worker_agent_id("t1"),
                    &json!({"result": answer}).to_string(),
                ],
            )
            .unwrap();
    }

    /// The GraphQL read of PR 7: open at `head`, on a branch with no merge queue.
    fn read(&self, head: &str) {
        let v = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_x", "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": Value::Null,
            "mergeCommit": Value::Null, "mergedAt": Value::Null,
        }}}});
        std::fs::write(self.gh.join("read.json"), v.to_string()).unwrap();
    }

    /// The PR watch's `queue_readiness` `ready` of `head` (the "can be queued" notice).
    fn ready(&self, head: &str) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        )
    }

    /// A new head of PR 7, pushed now: a commit, its `fix_pushed`, CI passed, a passed diff review
    /// and the "can be queued" notice. It becomes `self.head`.
    fn new_head(&mut self) {
        self.commit("fix again", &[("notes.md", Some("again\n"))]);
        let head = self.ci_all(7);
        self.append(
            "fix_pushed",
            json!({"repo": self.repo, "pr": 7, "head_oid": head}),
        );
        self.review_passed(&head);
        self.read(&head);
        self.ready(&head);
        self.head = head;
    }

    /// The door's answer to the secretary's tool `name` with `args`.
    fn tool(&self, name: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), name, args, None, true)
    }

    /// The door's answer to the person's verb `name` with `args`.
    fn person(&self, name: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), name, args, None, false)
    }

    /// The `merge` request of PR 7 at its head, by the secretary.
    fn request(&self) -> Result<Value, DoorError> {
        self.tool(
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head}),
        )
    }

    /// A worker's question of `t1`, put to the person as the secretary puts it (`pending add`
    /// with its parts, then `pending escalate`). Its id.
    fn question(&self) -> i64 {
        let v = self
            .tool(
                "pending",
                json!({"action": "add", "task": "t1",
                       "question": "Should the cache be kept between runs?",
                       "background": "The worker asks about its design.",
                       "if_yes": "The worker keeps the cache.",
                       "if_no": "The worker drops the cache.",
                       "recommend": "Yes.", "why": "It is faster."}),
            )
            .unwrap_or_else(|e| panic!("pending add: {e:?}"));
        let id = v["id"].as_i64().unwrap();
        let v = self
            .tool("pending", json!({"action": "escalate", "id": id}))
            .unwrap_or_else(|e| panic!("pending escalate: {e:?}"));
        assert_eq!(v["status"], json!("escalated"), "{v}");
        id
    }

    fn answer_entry(&self, id: i64, answer: &str) {
        self.person("answer", json!({"id": id, "answer": answer}))
            .unwrap_or_else(|e| panic!("answer {answer}: {e:?}"));
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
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

    /// The ids of every pending entry, oldest first.
    fn entries(&self) -> Vec<i64> {
        let db = self.conn();
        let mut st = db.prepare("SELECT id FROM pending ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `(id, actor, status, idem)` of every `merge` request command, oldest first.
    fn merge_requests(&self) -> Vec<(i64, String, String, Option<String>)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT id, actor, status, idem FROM commands WHERE verb = 'merge'
                 AND coalesce(json_extract(args_json, '$.action'), 'request') = 'request'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn makibad_requests(&self) -> Vec<(String, Option<String>)> {
        self.merge_requests()
            .into_iter()
            .filter(|(_, a, ..)| a == "makibad")
            .map(|(_, _, s, i)| (s, i))
            .collect()
    }

    /// One pass starts no request, and makibad has recorded none.
    fn asks_nothing(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        assert_eq!(m.in_flight(), 0, "{when}: a request was started");
        assert!(
            self.makibad_requests().is_empty(),
            "{when}: {:?}",
            self.merge_requests()
        );
    }

    /// The next pass starts makibad's request of the head, and its attempt is recorded (the head
    /// is queued for its landing).
    fn asks_at_once(&self, m: &mut AutoMerge, when: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        assert_eq!(m.in_flight(), 1, "{when}: no request was started");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            if m.in_flight() == 0 && !self.events("merge_auto_requested").is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "{when}: not done within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mine = self.makibad_requests();
        assert_eq!(mine.len(), 1, "{when}: {:?}", self.merge_requests());
        assert_eq!(mine[0].0, "accepted", "{when}: {:?}", self.merge_requests());
        let attempts = self.events("merge_attempted");
        assert_eq!(attempts.len(), 1, "{when}: {attempts:?}");
        assert_eq!(attempts[0]["head"], json!(self.head), "{when}");
    }

    /// The secretary's request, made on a thread while the stand-in holds the gate's first read
    /// of GitHub; `meanwhile` runs once that read is reached, then the read is let go. The
    /// request's answer.
    fn request_held(&self, meanwhile: impl FnOnce(&Case)) -> Result<Value, DoorError> {
        let hold = self.gh.join("hold");
        let reached = self.gh.join("reached");
        std::fs::write(&hold, "").unwrap();
        let (door, key) = (Arc::clone(&self.door), self.secretary.clone());
        let args = json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head});
        let asked = std::thread::spawn(move || door.handle(Some(&key), "merge", args, None, true));
        let deadline = Instant::now() + Duration::from_secs(60);
        while !reached.exists() {
            assert!(Instant::now() < deadline, "the gate's read was not reached");
            std::thread::sleep(Duration::from_millis(10));
        }
        meanwhile(self);
        std::fs::remove_file(&hold).unwrap();
        let r = asked.join().unwrap();
        let _ = std::fs::remove_file(&reached);
        r
    }
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

/// The refusal of a request while entry `id` waits: a conflict that names the entry, nothing
/// judged or sent.
fn waits(r: Result<Value, DoorError>, id: i64, when: &str) -> DoorError {
    let e = match r {
        Ok(v) => panic!("{when}: a request was taken while entry {id} waits: {v}"),
        Err(e) => e,
    };
    assert_eq!(e.kind, ErrorKind::Conflict, "{when}: {e:?}");
    assert!(
        e.message.contains(&format!("pending entry {id}")),
        "{when}: the refusal names the entry: {e:?}"
    );
    assert!(
        e.message.contains("nothing was judged or sent"),
        "{when}: {e:?}"
    );
    e
}

#[test]
fn an_unanswered_question_refuses_the_merge_and_its_yes_lets_makibad_ask() {
    let c = Case::new("unanswered");
    let id = c.question();
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "a question waits, CI passed, told ready");

    let e = waits(c.request(), id, "the secretary's request");
    assert!(e.message.contains("waits for the person's answer"), "{e:?}");
    assert!(c.events("acceptance_gate").is_empty(), "nothing is judged");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    assert_eq!(c.entries(), vec![id], "no gate stop, no hand-merge request");
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].2, "rejected", "{refused:?}");
    let seen = c.events("merge_request_unanswered");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");
    assert_eq!(seen[0]["pending_id"], json!(id), "{seen:?}");
    assert_eq!(seen[0]["head"], json!(c.head), "{seen:?}");
    c.asks_nothing(&mut m, "after the refused request, still unanswered");

    c.answer_entry(id, "yes");
    c.asks_at_once(&mut m, "after the person's yes");
}

#[test]
fn an_answer_of_no_keeps_the_stop_until_a_new_head() {
    let mut c = Case::new("answered-no");
    let id = c.question();
    c.answer_entry(id, "no");
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "answered no, at the head of before the answer");
    let e = waits(c.request(), id, "the secretary's request after the no");
    assert!(e.message.contains("waits for a new head"), "{e:?}");
    assert!(c.events("acceptance_gate").is_empty(), "nothing is judged");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    c.asks_nothing(&mut m, "after the refused request, still no new head");

    // A head pushed after the answer, built on it.
    std::thread::sleep(Duration::from_millis(20));
    c.new_head();
    c.asks_at_once(&mut m, "at the head pushed after the no");
}

#[test]
fn a_withdrawn_question_lifts_the_stop() {
    let c = Case::new("withdrawn");
    let id = c.question();
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "a question waits");
    c.tool("pending", json!({"action": "withdraw", "id": id}))
        .unwrap_or_else(|e| panic!("withdraw: {e:?}"));
    c.asks_at_once(&mut m, "after the withdrawal");
}

#[test]
fn the_persons_own_request_and_approval_are_refused_while_it_waits() {
    let c = Case::new("person");
    let id = c.question();
    let r = c.person(
        "merge",
        json!({"action": "request", "repo": c.repo, "pr": 7, "head": c.head}),
    );
    waits(r, id, "the person's own request");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");

    // Under human, a merge entry made before a question was put.
    let c = Case::new("approve");
    c.person(
        "config",
        json!({"action": "set", "key": "merge_approval_mode", "value": "human",
               "project": c.name}),
    )
    .unwrap_or_else(|e| panic!("config set: {e:?}"));
    let v = c.request().unwrap_or_else(|e| panic!("request: {e:?}"));
    assert_eq!(v["status"], json!("pending"), "{v}");
    let entry = v["pending_id"].as_i64().unwrap();
    let id = c.question();
    let printed = makiba::status_local::merge_entry_text(&c.db, entry)
        .unwrap_or_else(|e| panic!("entry {entry}: {e}"));
    let r = c.person(
        "merge",
        json!({"action": "approve", "id": entry, "shown": sha256_hex(&printed)}),
    );
    waits(r, id, "the person's approval");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
}

#[test]
fn a_question_escalated_while_the_gate_reads_github_refuses_in_the_final_transaction() {
    let c = Case::new("while-read");
    let mut id = 0;
    let r = c.request_held(|c| id = c.question());
    waits(r, id, "a question put while the gate read GitHub");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    assert!(
        c.events("acceptance_gate").is_empty(),
        "nothing judged stands"
    );
    assert_eq!(c.events("merge_request_unanswered").len(), 1);
}

#[test]
fn a_question_escalated_while_the_gate_reads_github_refuses_before_a_required_checks_refusal() {
    let c = Case::new("while-checks");
    let mut id = 0;
    let r = c.request_held(|c| {
        id = c.question();
        c.person(
            "config",
            json!({"action": "set", "key": "required_checks", "project": c.name,
                   "value": "tests"}),
        )
        .unwrap_or_else(|e| panic!("config set: {e:?}"));
        c.append(
            "required_checks_read",
            json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true,
                   "read": []}),
        );
    });
    waits(
        r,
        id,
        "a question and a required-checks read while the gate read",
    );
    assert!(
        c.events("acceptance_gate").is_empty(),
        "nothing judged stands"
    );
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    let seen = c.events("merge_request_unanswered");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");

    // The question withdrawn and the branch requiring the checks again: the refused request was
    // not the head's, so makibad asks for it.
    c.tool("pending", json!({"action": "withdraw", "id": id}))
        .unwrap_or_else(|e| panic!("withdraw: {e:?}"));
    c.append(
        "required_checks_read",
        json!({"project": c.name, "repo": c.repo, "branch": "main", "ok": true,
               "read": ["tests"]}),
    );
    let mut m = no_time(&c);
    c.asks_at_once(&mut m, "after the withdrawal");
}

#[test]
fn entries_that_do_not_concern_the_change_do_not_hold_it() {
    let c = Case::new("not-about");
    let w = StateWriter::open(&c.db).unwrap();
    let run = "(SELECT id FROM runs WHERE task_id = 't1')";
    let add = |run: &str, kind: &str, prompt: Option<&str>, context: Value| {
        w.conn()
            .execute(
                &format!(
                    "INSERT INTO pending (run_id, kind, question, prompt_text, context_json, status)
                     VALUES ({run}, ?1, 'q?', ?2, ?3, 'escalated')"
                ),
                rusqlite::params![kind, prompt, context.to_string()],
            )
            .unwrap();
    };
    add(
        run,
        "question",
        None,
        json!({"by": "makibad", "stop_line": "read_path", "read_path": "/x"}),
    );
    add(
        run,
        "question",
        None,
        json!({"by": "makibad", "stop_line": "gate", "key": "gate:x"}),
    );
    add(run, "question", Some("Allow this command?"), json!({}));
    add(run, "prompt", Some("Allow this command?"), json!({}));
    add(
        "NULL",
        "question",
        None,
        json!({"by": "shell_step", "shell": {"step": "s"}, "why": "w"}),
    );
    add(
        "NULL",
        "question",
        None,
        json!({"by": "makibad", "stop_line": "auto_mode", "subject": "secretary"}),
    );
    drop(w);
    let mut m = no_time(&c);
    c.asks_at_once(
        &mut m,
        "with entries that are not a question about the change",
    );
}
