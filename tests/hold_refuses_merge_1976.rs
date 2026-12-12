//! Issue 1976: a hold on a pull request is kept by makibad at every merge path.
//!
//! A hold that stands (`merge` `hold`: ordinary, until a landing, or for the person's answer)
//! refuses every merge request of the pull request, the secretary's, the person's and makibad's
//! own, and the person's `merge approve`, and says why; a request refused for a hold does not
//! count as the head's request, so makibad asks for the head after the lift. A hold on any run
//! that follows the pull request counts. No hold is recorded while a merge act of makibad awaits
//! its landing, and a held task does not take up a pull request whose merge act awaits, so a hold
//! and an act in flight never stand together.
//!
//! The harness is `tests/ask_at_once_1556.rs`'s: a local origin publishes `refs/pull/<n>/head`,
//! the project's clone sits in the repositories folder, and `gh` is a stand-in script
//! (`MAKIBA_GH`) that answers from files of the case's folder. The door is called in process; no
//! makibad loop runs, the test calls `AutoMerge::pass` itself, which decides synchronously whether
//! it starts a request. Every case runs under `merge_approval_mode` `acceptance`, but for the one
//! project set to `human`.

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

/// The stand-in for `gh`, as `tests/ask_at_once_1556.rs`'s.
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
    /// Tasks `t1` and `t2`, in use; PR 7 of `t1` passed, reviewed and told ready.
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
        for task in ["t1", "t2"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        // t2 builds on t1's branch, so that it may take up t1's pull request (a shared one).
        w.conn()
            .execute(
                "UPDATE runs SET branch = 'makiba/t1' WHERE task_id = 't2'",
                [],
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
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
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
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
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

    /// An ordinary hold of PR 7 by the secretary; its event id.
    fn hold(&self) -> i64 {
        let v = self
            .tool(
                "merge",
                json!({"action": "hold", "repo": self.repo, "pr": 7,
                       "reason": "the person checks it first"}),
            )
            .unwrap_or_else(|e| panic!("hold: {e:?}"));
        assert_eq!(v["status"], json!("held"), "{v}");
        v["hold"].as_i64().unwrap()
    }

    fn lift(&self) {
        let v = self
            .tool(
                "merge",
                json!({"action": "lift", "repo": self.repo, "pr": 7}),
            )
            .unwrap_or_else(|e| panic!("lift: {e:?}"));
        assert_eq!(v["status"], json!("lifted"), "{v}");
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
    /// is queued for its landing). makibad's request, with its idem.
    fn asks_at_once(&self, m: &mut AutoMerge, when: &str) -> Option<String> {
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
        mine[0].1.clone()
    }

    /// `t2` records PR 7 at its head, as the `pr` verb does.
    fn t2_takes_up_pr_7(&self) -> Result<Value, DoorError> {
        self.tool(
            "pr",
            json!({"state": "opened", "task": "t2", "repo": self.repo, "pr": 7,
                   "head": self.head}),
        )
    }

    /// An ordinary hold of task `t2`, before it records any pull request; its event id.
    fn hold_t2(&self) -> i64 {
        let v = self
            .tool(
                "merge",
                json!({"action": "hold", "task": "t2", "reason": "t2 waits for the person"}),
            )
            .unwrap_or_else(|e| panic!("hold t2: {e:?}"));
        v["hold"].as_i64().unwrap()
    }
}

fn no_time(c: &Case) -> AutoMerge {
    AutoMerge::new(Arc::clone(&c.door), Duration::ZERO)
}

/// The refusal of a request for a hold: a conflict that names the hold, nothing judged or sent.
fn held(r: Result<Value, DoorError>, hold: i64, when: &str) -> DoorError {
    let e = match r {
        Ok(v) => panic!("{when}: a held pull request's request was taken: {v}"),
        Err(e) => e,
    };
    assert_eq!(e.kind, ErrorKind::Conflict, "{when}: {e:?}");
    assert!(
        e.message.contains(&format!("is held (hold {hold}")),
        "{when}: {e:?}"
    );
    assert!(
        e.message.contains("nothing was judged or sent"),
        "{when}: {e:?}"
    );
    e
}

#[test]
fn a_held_pull_request_is_refused_to_the_secretary_and_asked_for_after_the_lift() {
    let c = Case::new("held");
    let hold = c.hold();
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "held, CI passed, told ready");

    let e = held(c.request(), hold, "the secretary's request");
    assert!(
        e.hint.contains("lifted") && e.hint.contains("lands"),
        "the hint says what ends the hold: {e:?}"
    );
    assert!(c.events("acceptance_gate").is_empty(), "nothing is judged");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
    let refused = c.merge_requests();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].2, "rejected", "{refused:?}");
    let seen = c.events("merge_request_held");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["command_id"], json!(refused[0].0), "{seen:?}");
    assert_eq!(seen[0]["hold"], json!(hold), "{seen:?}");
    c.asks_nothing(&mut m, "after the refused request, still held");

    c.lift();
    c.asks_at_once(&mut m, "after the lift");
}

#[test]
fn a_hold_for_the_persons_answer_refuses_the_persons_own_request_until_their_yes() {
    let c = Case::new("for-person");
    let v = c
        .tool(
            "merge",
            json!({"action": "hold", "repo": c.repo, "pr": 7, "for_person": true,
                   "reason": "Has the person seen it in the app?",
                   "background": "A look change.", "if_yes": "makibad asks for its merge.",
                   "if_no": "It stays held.", "recommend": "Yes, once seen.",
                   "why": "The person's rule for look changes."}),
        )
        .unwrap_or_else(|e| panic!("hold for the person: {e:?}"));
    let hold = v["hold"].as_i64().unwrap();
    let entry = v["pending_id"].as_i64().unwrap();
    let mut m = no_time(&c);
    c.asks_nothing(&mut m, "held for the person");

    let r = c.person(
        "merge",
        json!({"action": "request", "repo": c.repo, "pr": 7, "head": c.head}),
    );
    let e = held(r, hold, "the person's own request");
    assert!(
        e.hint.contains(&format!("pending entry {entry}")),
        "the hint names the person's entry: {e:?}"
    );
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");

    c.person("answer", json!({"id": entry, "answer": "yes"}))
        .unwrap_or_else(|e| panic!("yes: {e:?}"));
    c.asks_at_once(&mut m, "after the person's yes");
}

#[test]
fn the_persons_approval_of_a_pending_merge_is_refused_while_a_hold_stands() {
    let c = Case::new("approve");
    c.person(
        "config",
        json!({"action": "set", "key": "merge_approval_mode", "value": "human",
               "project": c.name}),
    )
    .unwrap_or_else(|e| panic!("config set: {e:?}"));
    let v = c.request().unwrap_or_else(|e| panic!("request: {e:?}"));
    assert_eq!(v["status"], json!("pending"), "{v}");
    let id = v["pending_id"].as_i64().unwrap();
    let hold = c.hold();

    let printed = makiba::status_local::merge_entry_text(&c.db, id)
        .unwrap_or_else(|e| panic!("entry {id}: {e}"));
    let r = c.person(
        "merge",
        json!({"action": "approve", "id": id, "shown": sha256_hex(&printed)}),
    );
    held(r, hold, "the person's approval");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
}

#[test]
fn a_hold_of_another_run_that_follows_the_pull_request_refuses_the_request() {
    let c = Case::new("shared");
    let hold = c.hold_t2();
    c.t2_takes_up_pr_7()
        .unwrap_or_else(|e| panic!("t2 records PR 7: {e:?}"));
    held(c.request(), hold, "a request while t2's hold stands");
    assert!(c.events("merge_attempted").is_empty(), "nothing is sent");
}

#[test]
fn a_request_refused_for_a_hold_does_not_hide_one_that_could_not_be_run() {
    let c = Case::new("again");
    // A request of the head that could not be run (the gate answered unavailable, no entry),
    // long enough ago to be asked again.
    let ended: i64 = {
        let db = c.conn();
        db.execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json, error_kind,
                                   finished_at)
             VALUES ('secretary', 'merge', ?1, 'done', ?2, NULL, '2026-01-01T00:00:00.000Z')",
            [
                json!({"action": "request", "repo": c.repo, "pr": 7, "head": c.head}).to_string(),
                json!({"result": {"status": "unavailable", "verdict": "unavailable"}}).to_string(),
            ],
        )
        .unwrap();
        db.last_insert_rowid()
    };
    let hold = c.hold();
    held(c.request(), hold, "the secretary's request");
    c.lift();
    let idem = c.asks_at_once(&mut no_time(&c), "after the lift");
    assert!(
        idem.as_deref()
            .is_some_and(|i| i.ends_with(&format!("#again-{ended}"))),
        "makibad asks again after the request that could not be run: {idem:?}"
    );
}

#[test]
fn a_hold_is_refused_while_a_merge_act_awaits_its_landing() {
    let c = Case::new("awaits");
    let v = c.request().unwrap_or_else(|e| panic!("request: {e:?}"));
    let attempt = v["attempt"].as_i64();
    assert_eq!(c.events("merge_attempted").len(), 1, "{v}");
    for args in [
        json!({"action": "hold", "repo": c.repo, "pr": 7, "reason": "too late"}),
        json!({"action": "hold", "task": "t1", "reason": "too late"}),
    ] {
        let e = c
            .tool("merge", args.clone())
            .expect_err("a hold over an awaiting act is refused");
        assert_eq!(e.kind, ErrorKind::Conflict, "{args}: {e:?}");
        assert!(
            e.message.contains("awaiting its landing")
                && e.message.contains("a hold cannot stop it"),
            "{args}: {e:?} (attempt {attempt:?})"
        );
    }
    assert!(c.events("merge_held").is_empty(), "no hold is recorded");
}

#[test]
fn a_held_task_does_not_take_up_a_pull_request_whose_merge_act_awaits() {
    let c = Case::new("take-up");
    c.hold_t2();
    c.request().unwrap_or_else(|e| panic!("request: {e:?}"));
    assert_eq!(c.events("merge_attempted").len(), 1);
    let e = c
        .t2_takes_up_pr_7()
        .expect_err("a held task takes up no pull request under an act");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("was not recorded"), "{e:?}");
    let t2: i64 = c
        .conn()
        .query_row(
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE r.task_id = 't2' AND e.kind IN ('pr_opened', 'fix_pushed')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(t2, 0, "nothing is recorded for t2");
}
