//! Issue 1805: makibad asks again for a merge it could not run. After a merge request at a head
//! (anyone's) ends `unavailable` with no pending entry, or its merge act ends `merge_unknown` with
//! the pull request open, makibad asks for that head again itself, through the same gate, bound to
//! the same head and by the same method, `AGAIN_AFTER_MS` later, at most `AGAIN_TRIES` times; once
//! the tries are used up, one `merge_auto_again_spent` and one notice say so. A refusal by the gate
//! is not asked again, nor is any outcome that stays the secretary's or the person's.
//!
//! The world is that of `tests/merge_order_waits_1663.rs` (its helpers copied here): the door and
//! makibad's own merge request (`AutoMerge`) run in this process on real git repositories, `gh` is
//! a stand-in script that fails while the case's folder holds `down`, under
//! `merge_approval_mode` `acceptance`. No merge act runs: an allowed request leaves its attempt
//! open. A pass "later" measures its waits to a clock far ahead (`AutoMerge::clock`).

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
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

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`. While the repository's folder
/// holds `down`, every call fails as GitHub does.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  if [ -e "$dir/down" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
if [ -e "$dir/down" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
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

/// One repository's world: an origin with a branch per pull request, the project's clone,
/// `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
    person: String,
    base: String,
}

impl Case {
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let mut c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                ("tools/old_check.py", Some("raise SystemExit(0)\n")),
                ("tests/common/helper.rs", Some("// a helper\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        git_in(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/o/{name}"),
            ],
        );
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &format!("https://github.com/o/{name}"),
            ],
        );
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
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
        self.head()
    }

    /// A new branch for PR `pr` from the base, checked out.
    fn branch(&self, pr: i64) {
        self.git(&["checkout", "-q", "-b", &format!("pr{pr}"), &self.base]);
    }

    /// A test commit declaring `declared`, which writes those files and `extra`.
    fn test_commit(&self, declared: &[&str], extra: &[(&str, &str)]) -> String {
        let trailers: Vec<String> = declared
            .iter()
            .map(|d| format!("Acceptance-Test: {d}"))
            .collect();
        let mut files: Vec<(&str, Option<&str>)> =
            declared.iter().map(|d| (*d, Some("// a test\n"))).collect();
        files.extend(extra.iter().map(|(p, t)| (*p, Some(*t))));
        self.commit(
            &format!("test: failing test\n\n{}", trailers.join("\n")),
            &files,
        )
    }

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        self.view(pr, &head);
        head
    }

    fn view(&self, pr: i64, head: &str) {
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap();
    }

    /// CI as the secretary's procedure leaves it: every own commit but the head failed (job
    /// `test`), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            self.answer(
                sha,
                "check-runs",
                &[json!({"app": ACTIONS, "name": "test",
                         "conclusion": if ok { "success" } else { "failure" },
                         "completed_at": T1, "suite": 1})],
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

    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.event(
            "ci_completed",
            None,
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1, "probe_attempts": 1}),
        );
    }

    /// The run of task `task` in `review`, its pull request `pr` recorded at `head`.
    fn run(&self, task: &str, pr: i64, head: &str) {
        let slug = self.repo.trim_start_matches("o/").to_string();
        let w = StateWriter::open(&self.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &slug,
            title: Some("T"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        drop(w);
        self.registered(task, pr, head);
    }

    /// A `pr_opened` of `task`'s run at `head`.
    fn registered(&self, task: &str, pr: i64, head: &str) {
        self.event(
            "pr_opened",
            Some(task),
            json!({"repo": self.repo, "pr": pr, "head_oid": head}),
        );
    }

    /// The code task `task` tied by a watch to PR `pr` at `head`, its last diff review passed at
    /// `head` with no blocker.
    fn reviewed(&self, task: &str, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, format!("{task}-s1")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id(task),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// A pull request `pr` of task `t<pr>` whose test commit declares `tests/pr<pr>.rs` and whose
    /// fix changes `files` too; CI and the diff review passed at its head. Its head.
    fn pr(&self, pr: i64, files: &[(&str, Option<&str>)]) -> String {
        self.branch(pr);
        self.test_commit(&[&format!("tests/pr{pr}.rs")], &[]);
        let mut fix = vec![("calc.py", Some(FIXED))];
        fix.extend_from_slice(files);
        self.commit("fix", &fix);
        let head = self.ci_all(pr);
        let task = format!("t{pr}");
        self.run(&task, pr, &head);
        self.reviewed(&task, pr, &head);
        self.git(&["update-ref", &format!("refs/heads/makiba/{task}"), &head]);
        head
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn events(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The PR watch's `queue_readiness` `ready` of `head`.
    fn ready(&self, pr: i64, head: &str) {
        self.event(
            "queue_readiness",
            Some(&format!("t{pr}")),
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "task_id": format!("t{pr}"),
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        );
    }

    /// A pass of makibad's own merge request, then passes until its requests ended.
    fn pass(&self, m: &mut AutoMerge) {
        let w = StateWriter::open(&self.db).unwrap();
        m.pass(&w).unwrap();
        let hang = Instant::now() + Duration::from_secs(120);
        while m.in_flight() > 0 {
            assert!(Instant::now() < hang, "a request did not end");
            std::thread::sleep(Duration::from_millis(10));
            m.pass(&w).unwrap();
        }
    }

    fn auto_merge(&self) -> AutoMerge {
        AutoMerge::new(Arc::clone(&self.door), Duration::ZERO)
    }

    /// A merge request at `head` by the secretary's side (the person's key), by `method`.
    fn merge_by(&self, pr: i64, head: &str, method: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "merge",
                json!({"repo": self.repo, "pr": pr, "head": head, "method": method}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("merge: {e:?}"))
    }

    /// The pass's clock far after every record of the case.
    fn later(&self) -> AutoMerge {
        self.auto_merge()
            .clock(|| "2099-01-01T00:00:00Z".to_string())
    }

    fn down(&self) {
        std::fs::write(self.gh.join("down"), "").unwrap();
    }

    fn up(&self) {
        std::fs::remove_file(self.gh.join("down")).unwrap();
    }

    /// makibad's requests (merge commands of actor `makibad`) at `pr`.
    fn asked(&self, pr: i64) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT idem, args_json, coalesce(result_json, '{}') FROM commands
                 WHERE verb = 'merge' AND actor = 'makibad'
                   AND json_extract(args_json, '$.pr') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([pr], |r| {
            let idem: String = r.get(0)?;
            let args: String = r.get(1)?;
            let result: String = r.get(2)?;
            Ok(json!({"idem": idem,
                      "args": serde_json::from_str::<Value>(&args).unwrap(),
                      "result": serde_json::from_str::<Value>(&result).unwrap()}))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// The id of the newest merge command.
    fn newest_command(&self) -> i64 {
        self.count("SELECT max(id) FROM commands WHERE verb = 'merge'")
    }

    /// The id of the `merge_attempted` of `command`.
    fn attempt_of(&self, command: i64) -> i64 {
        self.conn()
            .query_row(
                "SELECT id FROM events WHERE kind = 'merge_attempted'
                   AND json_extract(payload_json, '$.command') = ?1",
                [command],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The merge act's outcome `merge_unknown` of `attempt`, GitHub showing it `observed`.
    fn unknown(&self, task: &str, attempt: i64, observed: &str) {
        self.event(
            "merge_unknown",
            Some(task),
            json!({"attempt": attempt, "observed": observed, "actor": "unknown",
                   "state": Value::Null, "why": "the answer was cut off"}),
        );
    }

    /// The notices to the secretary whose body holds `part`.
    fn told(&self, part: &str) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                   AND instr(body, ?1) > 0",
                [part],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// PR `pr`, ready for the queue, whose first request (makibad's own) the gate answered
    /// `unavailable`: GitHub is down. Its head.
    fn unavailable(&self, pr: i64) -> String {
        let head = self.pr(pr, &[]);
        self.ready(pr, &head);
        self.down();
        self.pass(&mut self.auto_merge());
        let asked = self.asked(pr);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(
            asked[0]["result"]["result"]["status"],
            json!("unavailable"),
            "{asked:?}"
        );
        assert!(
            asked[0]["result"]["result"]["pending_id"].is_null(),
            "{asked:?}"
        );
        head
    }
}

fn is_again(v: &Value, ended: i64) -> bool {
    v["idem"]
        .as_str()
        .is_some_and(|i| i.ends_with(&format!("#again-{ended}")))
}

// ---- unavailable is asked again once -----------------------------------------------------------

#[test]
fn an_unavailable_request_is_asked_again_once_after_the_wait() {
    let c = Case::new("unavail");
    let head = c.unavailable(501);
    let first = c.newest_command();
    c.up();
    // Not before the wait.
    c.pass(&mut c.auto_merge());
    assert_eq!(c.asked(501).len(), 1, "asked again before the wait");
    let mut m = c.later();
    c.pass(&mut m);
    let asked = c.asked(501);
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(is_again(&asked[1], first), "{asked:?}");
    assert_eq!(
        asked[1]["args"]["head"],
        json!(head),
        "bound to the same head"
    );
    assert_eq!(asked[1]["args"]["method"], json!("squash"));
    assert_eq!(
        asked[1]["result"]["result"]["status"],
        json!("accepted"),
        "{asked:?}"
    );
    assert_eq!(c.events("merge_attempted"), 1);
    c.pass(&mut m);
    c.pass(&mut c.later());
    assert_eq!(c.asked(501).len(), 2, "once");
    assert_eq!(
        c.told("its merge request at that head ended unavailable"),
        1
    );
}

#[test]
fn the_secretarys_unavailable_request_is_asked_again_by_its_method() {
    let c = Case::new("method");
    let head = c.pr(502, &[]);
    c.ready(502, &head);
    // Before any pass of makibad, the secretary asks, by rebase, while GitHub is down.
    c.down();
    let v = c.merge_by(502, &head, "rebase");
    assert_eq!(v["status"], json!("unavailable"), "{v}");
    let ended = c.newest_command();
    assert_eq!(c.asked(502).len(), 0);
    c.up();
    c.pass(&mut c.later());
    let asked = c.asked(502);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(is_again(&asked[0], ended), "{asked:?}");
    assert_eq!(asked[0]["args"]["method"], json!("rebase"), "{asked:?}");
    assert_eq!(asked[0]["args"]["head"], json!(head));
}

// ---- not known with the pull request open -------------------------------------------------------

#[test]
fn a_merge_act_not_known_with_the_pull_request_open_is_asked_again_once() {
    let c = Case::new("unknown");
    let head = c.pr(503, &[]);
    c.ready(503, &head);
    let v = c.merge_by(503, &head, "squash");
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let ended = c.newest_command();
    c.pass(&mut c.later());
    assert_eq!(c.asked(503).len(), 0, "the act still runs");
    c.unknown("t503", c.attempt_of(ended), "open");
    c.pass(&mut c.auto_merge());
    assert_eq!(c.asked(503).len(), 0, "not before the wait");
    let mut m = c.later();
    c.pass(&mut m);
    c.pass(&mut m);
    let asked = c.asked(503);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(is_again(&asked[0], ended), "{asked:?}");
    assert_eq!(asked[0]["args"]["head"], json!(head));
    assert_eq!(c.told("its merge request at that head ended not known"), 1);
}

// ---- what is not asked again -------------------------------------------------------------------

#[test]
fn a_refusal_by_the_gate_is_not_asked_again() {
    let c = Case::new("refused");
    let head = c.pr(504, &[]);
    c.ready(504, &head);
    c.answer(
        &head,
        "check-runs",
        &[
            json!({"app": ACTIONS, "name": "test", "conclusion": "failure",
                 "completed_at": T1, "suite": 1}),
        ],
    );
    c.pass(&mut c.auto_merge());
    let asked = c.asked(504);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        asked[0]["result"]["result"]["status"],
        json!("refused"),
        "{asked:?}"
    );
    let mut m = c.later();
    c.pass(&mut m);
    c.pass(&mut m);
    assert_eq!(c.asked(504).len(), 1, "a refusal is not asked again");
    assert_eq!(c.events("merge_auto_again_spent"), 0);
}

#[test]
fn a_newer_refused_request_ends_the_asking_again() {
    let c = Case::new("newer");
    let head = c.unavailable(505);
    c.up();
    c.answer(
        &head,
        "check-runs",
        &[
            json!({"app": ACTIONS, "name": "test", "conclusion": "failure",
                 "completed_at": T1, "suite": 1}),
        ],
    );
    let v = c.merge_by(505, &head, "squash");
    assert_eq!(v["status"], json!("refused"), "{v}");
    c.pass(&mut c.later());
    assert_eq!(c.asked(505).len(), 1, "the newest request was refused");
}

#[test]
fn not_known_for_a_pull_request_that_could_not_be_read_is_not_asked_again() {
    let c = Case::new("unreadable");
    let head = c.pr(506, &[]);
    c.ready(506, &head);
    c.merge_by(506, &head, "squash");
    let ended = c.newest_command();
    c.unknown("t506", c.attempt_of(ended), "unreadable");
    c.pass(&mut c.later());
    assert_eq!(c.asked(506).len(), 0);
    assert_eq!(c.events("merge_auto_again_spent"), 0);
}

#[test]
fn a_merge_act_of_the_persons_approval_after_the_request_is_not_asked_again() {
    let c = Case::new("approve");
    let head = c.unavailable(507);
    c.up();
    // The person's `merge approve`: its command names the entry, its attempt the head.
    let w = StateWriter::open(&c.db).unwrap();
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json)
             VALUES ('person', 'merge', '{\"action\":\"approve\",\"id\":1}', 'failed', '{}')",
            [],
        )
        .unwrap();
    let approve = w.conn().last_insert_rowid();
    drop(w);
    c.event(
        "merge_attempted",
        Some("t507"),
        json!({"repo": c.repo, "pr": 507, "head": head, "method": "squash",
               "command": approve, "pending_id": 1, "task_id": "t507"}),
    );
    c.unknown("t507", c.attempt_of(approve), "open");
    c.pass(&mut c.later());
    assert_eq!(c.asked(507).len(), 1, "an approval's act is the person's");
    assert_eq!(c.events("merge_auto_again_spent"), 0);
}

#[test]
fn a_held_head_is_not_asked_again() {
    let c = Case::new("held");
    c.unavailable(508);
    c.up();
    c.door
        .handle(
            Some(&c.person),
            "merge",
            json!({"action": "hold", "task": "t508", "reason": "another one lands first"}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("hold: {e:?}"));
    c.pass(&mut c.later());
    assert_eq!(c.asked(508).len(), 1);
    assert_eq!(c.events("merge_auto_again_spent"), 0);
}

#[test]
fn a_head_never_told_ready_is_not_asked_again() {
    let c = Case::new("unready");
    let head = c.pr(509, &[]);
    c.down();
    let v = c.merge_by(509, &head, "squash");
    assert_eq!(v["status"], json!("unavailable"), "{v}");
    c.up();
    c.pass(&mut c.later());
    assert_eq!(c.asked(509).len(), 0);
    assert_eq!(c.events("merge_auto_again_spent"), 0);
}

// ---- the tries are bounded ---------------------------------------------------------------------

#[test]
fn the_tries_are_bounded_and_their_end_is_told_once() {
    let c = Case::new("bounded");
    c.unavailable(510);
    let mut m = c.later();
    // A pass runs until its requests ended, so the three tries may come in one.
    for _ in 0..3 {
        c.pass(&mut m);
    }
    let asked = c.asked(510);
    assert_eq!(
        asked.len(),
        4,
        "the first request and three more: {asked:?}"
    );
    for (n, a) in asked.iter().enumerate().skip(1) {
        assert_eq!(a["args"]["auto"]["again_try"], json!(n), "{asked:?}");
        assert_eq!(
            a["result"]["result"]["status"],
            json!("unavailable"),
            "{asked:?}"
        );
    }
    assert_eq!(c.events("merge_auto_again_spent"), 1);
    assert_eq!(c.told("it asks no more for that head"), 1);
    c.pass(&mut m);
    c.pass(&mut c.later());
    assert_eq!(c.asked(510).len(), 4);
    assert_eq!(c.events("merge_auto_again_spent"), 1, "told once");
    assert_eq!(c.told("it asks no more for that head"), 1);
}

// ---- status: a head makibad asks again for is not shown as stalled ------------------------------

#[test]
fn a_head_to_be_asked_again_is_not_shown_waiting_until_the_tries_are_used_up() {
    let c = Case::new("stalled");
    let head = c.unavailable(511);
    // CI as status reads it: the watch of the head ended, with a record of the run.
    c.conn()
        .execute("UPDATE pr_watches SET status = 'completed'", [])
        .unwrap();
    c.event(
        "ci_completed",
        Some("t511"),
        json!({"repo": c.repo, "pr": 511, "head_oid": head, "status": "passed",
               "fail_count": 0, "pending_count": 0, "total_checks": 1}),
    );
    let waiting = |c: &Case| {
        let s = makiba::status_local::read(&c.db).unwrap();
        s["pull_requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pr"] == json!(511))
            .unwrap_or_else(|| panic!("no pull request 511: {s}"))
            .get("waiting")
            .cloned()
    };
    assert_eq!(waiting(&c), None, "makibad asks again for it");
    let mut m = c.later();
    for _ in 0..4 {
        c.pass(&mut m);
    }
    assert_eq!(c.events("merge_auto_again_spent"), 1);
    let s = makiba::status_local::read(&c.db).unwrap();
    assert!(waiting(&c).is_some(), "nothing moves it any more: {s}");
}

// ---- the prompts ------------------------------------------------------------------------------

#[test]
fn the_pull_request_skill_says_makibad_asks_again() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    let text = std::fs::read_to_string(&p).unwrap();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for gone in ["Call merge again later", "Nothing is retried"] {
        assert!(!flat.contains(gone), "the skill still says {gone:?}");
    }
    for part in [
        "`makibad` asks again for that head itself, by the same method, at most 3 times",
        "Do not call merge for that head meanwhile",
        "an `unavailable` that names a pending entry, goes to the person",
        "any outcome of the person's `merge approve`",
        "not known for a pull request that could not be read",
    ] {
        assert!(flat.contains(part), "the skill lacks {part:?}");
    }
}
