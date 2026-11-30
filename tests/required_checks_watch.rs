//! Issue 621: makibad notices when the default branch's required checks differ from the set the
//! project expects, and its merge gate refuses while a check of that set is not required.
//!
//! On 2026-11-28 main's required checks were found to be `tests`, `lint` and `real-base` only:
//! `acceptance` was missing, and nothing in makiba noticed. Here the person sets the project's
//! expected set (`config set required_checks`), and a `gh` stand-in answers the branch
//! protection's required checks and the rules that apply to the branch (rulesets, read page by
//! page). The pass `RequiredChecks::pass` is called by the test, the door in process, as in
//! `tests/auto_merge.rs`, whose pull request fixture this file carries: a local origin publishes
//! `refs/pull/7/head`, the project's clone sits in the repositories folder, and the gate allows the
//! head under `acceptance` (this binary's environment).
//!
//! The case: three checks read -> one notice naming `acceptance`, and the merge request refused
//! with that reason; the same answer read again -> no second notice; a failed read -> no notice,
//! the last good read still in force; the answer back to four (the fourth on the rules' second
//! page) -> one "whole again" notice, and the merge request allowed.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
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

/// The stand-in for `gh`: `tests/auto_merge.rs`'s, with the two reads of the required checks.
/// While the case's folder holds `protection.fail`, the protection read fails as GitHub's server
/// error does (exit 1, a body that is no 404).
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
  *protection/required_status_checks*)
    if [ -e "$dir/protection.fail" ]; then
      echo '{"message":"Server Error","status":"500"}'; echo "gh: Server Error (HTTP 500)" >&2; exit 1
    fi
    cat "$dir/protection.json"; exit 0 ;;
  *rules/branches/*) cat "$dir/rules.json"; exit 0 ;;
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
            // Every pass after a read starts the next one while a pull request is followed.
            std::env::set_var("MAKIBA_REQUIRED_CHECKS_INTERVAL_MS", "0");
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
    /// The pull request's head, judged.
    head: String,
}

impl Case {
    /// PR 7 of task `t1` at head H: the test commit failed CI, H passed it, the worker's last diff
    /// review passed at H, and the run is open, so the gate allows H under `acceptance`.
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
            _tmp: tmp,
            name: name.to_string(),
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

    /// An event written as makibad writes it, outside the door.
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

    /// A `ci_completed` row.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        self.append(
            "ci_completed",
            json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                   "probe_attempts": 1}),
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

    /// The PR watch's `queue_readiness` `ready` of `head`.
    fn ready(&self, head: &str) -> i64 {
        self.append(
            "queue_readiness",
            json!({"repo": self.repo, "pr": 7, "head_oid": head, "task_id": "t1",
                   "base": "main", "base_tip": self.base, "ci_base": self.base,
                   "merge_state": "clean", "verdict": "ready", "reason": Value::Null,
                   "own_checks": [], "landings": [], "watched": false, "command": Value::Null}),
        )
    }

    /// What GitHub answers for main: the branch protection's required checks (as `contexts` and
    /// as `checks`), and the rules that apply to the branch, one JSON array per page.
    fn github(&self, protection: &[&str], pages: &[Value]) {
        let checks: Vec<Value> = protection
            .iter()
            .map(|c| json!({"context": c, "app_id": ACTIONS}))
            .collect();
        let p = json!({"strict": false, "contexts": protection, "checks": checks});
        std::fs::write(self.gh.join("protection.json"), p.to_string()).unwrap();
        let text: String = pages.iter().map(|p| format!("{p}\n")).collect();
        std::fs::write(self.gh.join("rules.json"), text).unwrap();
    }

    /// The protection read fails (`on`) or answers again.
    fn failing(&self, on: bool) {
        let f = self.gh.join("protection.fail");
        if on {
            std::fs::write(&f, "").unwrap();
        } else {
            let _ = std::fs::remove_file(&f);
        }
    }

    /// The door's answer to the tool `name` with `args`, called with `key`.
    fn tool_as(&self, key: &str, name: &str, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), name, args, None, true)
    }

    /// The person's `config set required_checks` of the project, as `makiba config` sends it.
    fn expect(&self, value: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "config",
                json!({"action": "set", "key": "required_checks", "project": self.name,
                       "value": value}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("config set: {e:?}"))
    }

    /// The secretary's `merge` request for PR 7 at its head.
    fn request(&self) -> Result<Value, DoorError> {
        self.tool_as(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": self.head}),
        )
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

    /// makibad's notices to the secretary about the required checks.
    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' AND body LIKE '%required checks%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Passes of `rc` until there are `n` reads recorded (at most 30 s), then the newest.
    fn read_until(&self, rc: &mut RequiredChecks, n: usize) -> Value {
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            rc.pass(&w).unwrap();
            let reads = self.events("required_checks_read");
            if reads.len() >= n {
                return reads[n - 1].clone();
            }
            assert!(Instant::now() < deadline, "no read {n} within 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The first read that surely began after the answer changed: a read may be in flight when it
    /// changes (every pass starts the next one), so the one after it.
    fn read_after_change(&self, rc: &mut RequiredChecks) -> Value {
        let k = self.events("required_checks_read").len();
        self.read_until(rc, k + 2)
    }

    /// The project's entry of the read surface (`makiba status --json`).
    fn surface(&self) -> Value {
        let v = makiba::status_local::read(&self.db).unwrap();
        v["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["slug"] == json!(self.name))
            .unwrap_or_else(|| panic!("no project {} in {v}", self.name))
            .clone()
    }
}

#[test]
fn a_missing_required_check_is_told_once_and_refuses_the_merge_until_whole_again() {
    let c = Case::new("rc621");
    let set = c.expect("tests, lint, real-base, acceptance");
    assert_eq!(
        set["value"],
        json!("tests,lint,real-base,acceptance"),
        "{set}"
    );

    // 1. Three checks required: one notice naming acceptance; the merge is refused for it.
    c.github(&["tests", "lint", "real-base"], &[json!([])]);
    let mut rc = RequiredChecks::from_env();
    let first = c.read_until(&mut rc, 1);
    assert_eq!(first["ok"], json!(true), "{first}");
    assert_eq!(first["branch"], json!("main"), "{first}");
    assert_eq!(first["missing"], json!(["acceptance"]), "{first}");
    assert_eq!(first["extra"], json!([]), "{first}");
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("acceptance") && notices[0].contains(&c.repo),
        "{}",
        notices[0]
    );
    let entry = c.surface();
    let shown = &entry["required_checks"];
    assert_eq!(
        shown["read"],
        json!(["lint", "real-base", "tests"]),
        "{entry}"
    );
    assert_eq!(
        shown["expected"],
        json!(["acceptance", "lint", "real-base", "tests"]),
        "{entry}"
    );
    assert_eq!(shown["missing"], json!(["acceptance"]), "{entry}");
    assert!(shown["read_at"].is_string(), "{entry}");

    let refused = c.request().unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(refused["status"], json!("refused"), "{refused}");
    assert_eq!(
        refused["verdict"],
        json!("required_checks_missing"),
        "{refused}"
    );
    assert!(
        refused["reason"].as_str().unwrap().contains("acceptance"),
        "{refused}"
    );
    assert!(c.events("merge_attempted").is_empty());

    // 2. The same answer read again: no second notice.
    let second = c.read_until(&mut rc, 2);
    assert_eq!(second["missing"], json!(["acceptance"]), "{second}");
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());

    // 3. A read that fails: no notice, and the last good read still refuses the merge.
    c.failing(true);
    let failed = c.read_after_change(&mut rc);
    assert_eq!(failed["ok"], json!(false), "{failed}");
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
    let entry = c.surface();
    assert_eq!(
        entry["required_checks"]["missing"],
        json!(["acceptance"]),
        "{entry}"
    );
    assert!(entry["required_checks"]["failed_at"].is_string(), "{entry}");
    let refused = c.request().unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(
        refused["verdict"],
        json!("required_checks_missing"),
        "{refused}"
    );
    assert!(c.events("merge_attempted").is_empty());

    // 4. Back to four, the fourth from a ruleset on the rules' second page: one "whole again"
    //    notice, and the merge is allowed.
    c.failing(false);
    c.github(
        &["tests", "lint", "real-base"],
        &[
            json!([{"type": "merge_queue", "parameters": {"merge_method": "SQUASH"}}]),
            json!([{"type": "required_status_checks", "parameters": {
                "strict_required_status_checks_policy": false,
                "required_status_checks": [{"context": "acceptance"}]}}]),
        ],
    );
    let whole = c.read_after_change(&mut rc);
    assert_eq!(whole["ok"], json!(true), "{whole}");
    assert_eq!(whole["missing"], json!([]), "{whole}");
    let notices = c.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[1].contains("whole again"), "{}", notices[1]);
    let entry = c.surface();
    assert_eq!(
        entry["required_checks"]["read"],
        json!(["acceptance", "lint", "real-base", "tests"]),
        "{entry}"
    );
    assert_eq!(entry["required_checks"]["missing"], json!([]), "{entry}");

    let allowed = c.request().unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(allowed["status"], json!("accepted"), "{allowed}");
    assert_eq!(c.events("merge_attempted").len(), 1);
}
