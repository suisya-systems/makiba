//! Issue 1547: the merge approval mode is set per project. `config set merge_approval_mode
//! human|acceptance --project <slug>` is the person's; a project's setting decides, and a project
//! nobody set follows `makibad`'s `MAKIBA_MERGE_APPROVAL_MODE` as before.
//!
//! Every reader of the mode is held here with the project and the environment saying opposite
//! things: `status`, `range approve`, the merge gate and the merge request, a `gate` query of a
//! pull request no task follows, a setting made while the gate reads GitHub, a first push with no
//! declared test, the brief's paragraph about everyday tests, and the lines the person reads.
//!
//! The helpers are those of `tests/phase_setting_1535.rs`, `tests/push_first_without_test.rs` and
//! `tests/brief_early_everyday_1548.rs`, copied (those files keep their own).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const KEY: &str = "merge_approval_mode";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;
/// A hang watchdog.
const WAIT: Duration = Duration::from_secs(60);

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`. `pr view <n> --repo o/<name> ...` prints `view.<n>`, first waiting while
/// the file `hold` is there (and saying so with `reached`); `api --paginate <endpoint> --jq ...`
/// prints `<sha>.check-runs` or `<sha>.runs`; `issue view` fails.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  if [ -e "$dir/hold" ]; then
    : > "$dir/reached"
    n=0
    while [ -e "$dir/hold" ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done
  fi
  cat "$dir/view.$3"; exit 0
fi
[ "$1" = "api" ] || { echo "unexpected call: $*" >&2; exit 1; }
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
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

/// The folder the tests of one process share. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "docs", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", &root);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("MODE_TEST_CHILD").is_ok() {
        assert_eq!(std::env::var(gate::MODE_ENV).as_deref(), Ok(mode));
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("MODE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} in mode {mode}:\n{text}");
    assert!(text.contains("1 passed"), "{test} did not run:\n{text}");
    false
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
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn event(w: &StateWriter, kind: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        ..Default::default()
    })
    .unwrap()
}

/// The person's setting of `project` as `config set` records it.
fn stored(w: &StateWriter, project: &str, mode: &str) {
    event(
        w,
        "config_set",
        json!({"project": project, "key": KEY, "value": mode}),
    );
}

// ---- one pull request --------------------------------------------------------------------------

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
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
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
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
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", BUGGY),
                ("pyproject.toml", "[project]\nname = 'x'\n"),
                (".github/workflows/ci.yml", "on: push\n"),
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
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn event(&self, kind: &str, payload: &Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    }

    /// The test commit and the fix; PR 7 whose test commit failed CI and whose head passed, tied to
    /// the code task `t1`, its head reviewed clean: the gate passes it with no warning.
    fn pull_request(&self) -> String {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", TEST)],
        );
        let head = self.commit("fix", &[("calc.py", FIXED)]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            let conclusion = if ok { "success" } else { "failure" };
            let check = json!({"app": ACTIONS, "name": "test", "conclusion": conclusion,
                               "completed_at": T1, "suite": 1});
            let run = json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]});
            for (kind, line) in [("check-runs", check), ("runs", run)] {
                std::fs::write(self.gh.join(format!("{sha}.{kind}")), format!("{line}\n")).unwrap();
            }
            self.event(
                "ci_completed",
                &json!({"repo": self.repo, "pr": 7, "head_oid": sha,
                        "status": if ok { "passed" } else { "failed" },
                        "fail_count": 0, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            );
        }
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 't1-s1', 'code', 'fake',
                         'b', '/nonexistent', 'verified')",
                [],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                [self.repo.as_str(), head.as_str()],
            )
            .unwrap();
        let review = json!({"result": {"verdict": "passed", "kind": "diff", "reader": "codex",
            "round": 1, "allowed": 3, "head": head,
            "findings": {"blocker": 0, "major": 0, "minor": 0}}});
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                [makiba::spec::worker_agent_id("t1"), review.to_string()],
            )
            .unwrap();
        head
    }

    /// A command; the secretary's merge request alone comes as a tool call.
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, DoorError> {
        let tool = key == self.secretary && verb == "merge";
        self.door.handle(Some(key), verb, args, None, tool)
    }

    /// The person sets this project's mode.
    fn set(&self, mode: &str) {
        self.call(
            &self.person,
            "config",
            json!({"action": "set", "key": KEY, "value": mode, "project": self.name}),
        )
        .unwrap_or_else(|e| panic!("config set {KEY} {mode}: {e:?}"));
    }

    fn gate(&self, head: &str) -> Value {
        self.call(
            &self.person,
            "gate",
            json!({"repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("gate: {e:?}"))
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

    fn request(&self, head: &str) -> Value {
        self.told_ready(7, head);
        self.call(
            &self.secretary,
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
        )
        .unwrap_or_else(|e| panic!("merge request: {e:?}"))
    }

    /// The mode the newest `acceptance_gate` record was judged under.
    fn judged_under(&self) -> String {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT json_extract(payload_json, '$.mode') FROM events
                 WHERE kind = 'acceptance_gate' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The person's `makiba` on this state, its shell under `human`, its input closed, as if
    /// `makibad` ran under `makibads`; what it printed.
    fn cli(&self, makibads: &str, args: &[&str]) -> String {
        {
            let w = StateWriter::open(&self.db).unwrap();
            // A heartbeat that is fresh at any time the test runs.
            w.conn()
                .execute(
                    "INSERT OR REPLACE INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
                     VALUES (1, 4242, '2000-01-01T00:00:00.000Z', '9999-01-01T00:00:00.000Z', 1)",
                    [],
                )
                .unwrap();
            event(
                &w,
                "dispatcher_started",
                json!({"pid": 4242, "merge_approval_mode": makibads}),
            );
        }
        let state = self.db.parent().unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("HOME", state)
            .env("MAKIBA_STATE_DIR", state)
            .env("XDG_CONFIG_HOME", state.join("config"))
            .env("XDG_RUNTIME_DIR", state.join("run"))
            .env(gate::MODE_ENV, "human")
            .env_remove("MAKIBA_PERSON_KEY")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

// ---- the setting -------------------------------------------------------------------------------

#[test]
fn only_the_person_sets_a_projects_mode() {
    let c = Case::new("modewho");
    let config = |key: &str, args: Value| c.call(key, "config", args);
    let get = || {
        config(
            &c.person,
            json!({"action": "get", "key": KEY, "project": c.name}),
        )
        .unwrap_or_else(|e| panic!("config get: {e:?}"))["value"]
            .clone()
    };
    assert_eq!(get(), Value::Null);
    let set = |project: &str, value: &str| json!({"action": "set", "key": KEY, "value": value, "project": project});
    let e = config(&c.secretary, set(&c.name, "acceptance")).expect_err("an agent sets no mode");
    assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
    let e = config(&c.person, set(&c.name, "loose")).expect_err("a third mode");
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert_eq!(
        e.message,
        "merge_approval_mode is one of human, acceptance, not \"loose\""
    );
    for action in ["get", "set"] {
        let e = config(
            &c.person,
            json!({"action": action, "key": KEY, "value": "human"}),
        )
        .expect_err("no project named");
        assert_eq!(
            e.message,
            "merge_approval_mode is a project's: name it with --project"
        );
    }
    let e = config(&c.person, set("modewhoo", "human")).expect_err("a mistyped project");
    assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
    assert_eq!(e.message, "no active project \"modewhoo\"");
    assert_eq!(get(), Value::Null);
    for mode in ["acceptance", "human"] {
        c.set(mode);
        assert_eq!(get(), json!(mode));
    }
}

/// `status` and `range approve`, the environment saying `human` and project `p` set to
/// `acceptance`, project `q` unset.
#[test]
fn status_and_range_approve_follow_each_projects_mode() {
    if !in_mode(
        "human",
        "status_and_range_approve_follow_each_projects_mode",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let draft = |slug: &str| -> (i64, i64) {
        let project = w
            .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by)
                 VALUES (?1, '[7]', 1, 1, 'Do it.', 'secretary')",
                [project],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        let read = event(
            &w,
            "range_read",
            json!({"range_id": id, "complete": true, "through": 0}),
        );
        (id, read)
    };
    let (p, q) = (draft("p"), draft("q"));
    stored(&w, "p", "acceptance");
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let handle = |verb: &str, args: Value| door.handle(Some(&person), verb, args, None, true);

    let status = handle("status", json!({})).unwrap();
    assert_eq!(status["merge_approval_mode"], json!("human"), "{status}");
    let of = |list: &str, key: &str, v: Value| {
        status[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x[key] == v)
            .cloned()
            .unwrap_or_else(|| panic!("{v} not in {list}: {status}"))
    };
    for (slug, range, mode, set) in [
        ("p", p.0, "acceptance", json!("acceptance")),
        ("q", q.0, "human", Value::Null),
    ] {
        let project = of("projects", "slug", json!(slug));
        assert_eq!(project[KEY], json!(mode), "{project}");
        assert_eq!(project["merge_approval_mode_set"], set, "{project}");
        let range = of("ranges", "id", json!(range));
        assert_eq!(range["approves_under"], json!(mode), "{range}");
    }

    let approve = |(id, read): (i64, i64), mode: &str| {
        handle(
            "range",
            json!({"action": "approve", "id": id, "read": read, "approval_mode": mode}),
        )
    };
    let e = approve(p, "human").expect_err("p is acceptance");
    assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
    assert_eq!(
        e.message,
        format!(
            "range {} was shown under merge_approval_mode human and project p's mode now is acceptance",
            p.0
        )
    );
    let e = approve(q, "acceptance").expect_err("q follows the environment");
    assert!(e.message.contains("makibad's mode now is human"), "{e:?}");
    for (range, mode) in [(p, "acceptance"), (q, "human")] {
        let r = approve(range, mode).unwrap_or_else(|e| panic!("approve under {mode}: {e:?}"));
        assert_eq!(r["approval_mode"], json!(mode), "{r}");
    }
}

// ---- the merge gate ----------------------------------------------------------------------------

#[test]
fn a_project_set_to_acceptance_lands_without_the_person() {
    if !in_mode(
        "human",
        "a_project_set_to_acceptance_lands_without_the_person",
    ) {
        return;
    }
    let c = Case::new("modeacc");
    let head = c.pull_request();
    c.set("acceptance");
    let v = c.request(&head);
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(c.judged_under(), "acceptance");
}

#[test]
fn a_project_set_to_human_asks_under_an_acceptance_environment() {
    if !in_mode(
        "acceptance",
        "a_project_set_to_human_asks_under_an_acceptance_environment",
    ) {
        return;
    }
    let c = Case::new("modehuman");
    let head = c.pull_request();
    c.set("human");
    let v = c.request(&head);
    assert_eq!(v["status"], json!("pending"), "{v}");
    assert_eq!(c.judged_under(), "human");
}

#[test]
fn a_gate_query_with_no_task_reads_the_repositorys_project() {
    if !in_mode(
        "human",
        "a_gate_query_with_no_task_reads_the_repositorys_project",
    ) {
        return;
    }
    let c = Case::new("modenotask");
    let head = c.pull_request();
    Connection::open(&c.db)
        .unwrap()
        .execute("DELETE FROM pr_watches", [])
        .unwrap();
    c.set("acceptance");
    c.gate(&head);
    assert_eq!(c.judged_under(), "acceptance");
}

#[test]
fn a_mode_set_while_the_gate_reads_github_is_the_one_judged() {
    if !in_mode(
        "human",
        "a_mode_set_while_the_gate_reads_github_is_the_one_judged",
    ) {
        return;
    }
    let c = Case::new("modeduring");
    let head = c.pull_request();
    let (hold, reached) = (c.gh.join("hold"), c.gh.join("reached"));
    std::fs::write(&hold, "").unwrap();
    std::thread::scope(|s| {
        let gate = s.spawn(|| c.gate(&head));
        let end = Instant::now() + WAIT;
        while !reached.exists() {
            assert!(Instant::now() < end, "watchdog: the gate never read gh");
            std::thread::sleep(Duration::from_millis(20));
        }
        c.set("acceptance");
        std::fs::remove_file(&hold).unwrap();
        gate.join().unwrap();
    });
    assert_eq!(c.judged_under(), "acceptance");
}

#[test]
fn the_person_reads_whose_mode_it_is() {
    if !in_mode("human", "the_person_reads_whose_mode_it_is") {
        return;
    }
    let c = Case::new("modewords");
    let head = c.pull_request();
    let v = c.request(&head);
    let entry = v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"));
    let range = {
        let w = StateWriter::open(&c.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by)
                 VALUES ((SELECT id FROM projects WHERE slug = ?1), '[7]', 1, 1, 'h', 'secretary')",
                [&c.name],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        event(
            &w,
            "range_read",
            json!({"range_id": id, "complete": true, "through": 0}),
        );
        id.to_string()
    };
    let entry = entry.to_string();
    let row = "merge approval mode: acceptance (the project's setting)";
    for args in [["merge", "approve", &entry], ["range", "approve", &range]] {
        let out = c.cli("human", &args);
        assert!(
            out.contains("Merge approval mode: human (makibad's)"),
            "{args:?}: {out}"
        );
    }
    assert!(
        !c.cli("human", &["status"])
            .contains("the project's setting")
    );

    // The entry above was made before the setting: its preview shows the mode now.
    c.set("acceptance");
    let set = "Merge approval mode: acceptance (project modewords's setting)";
    for args in [["merge", "approve", &entry], ["range", "approve", &range]] {
        let out = c.cli("human", &args);
        assert!(out.contains(set), "{args:?}: {out}");
        assert!(!out.contains("this shell says"), "{args:?}: {out}");
    }
    let out = c.cli("human", &["status"]);
    assert!(out.contains(row), "{out}");
}

// ---- the first push ----------------------------------------------------------------------------

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn commit_in(dir: &Path, message: &str, files: &[(&str, &str)]) {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git_in(dir, &["add", path]);
    }
    git_in(dir, &["commit", "-q", "-m", message]);
}

/// How the push of a code-only branch that declares no test ends, for a `makibad` under `env` and
/// the project set to `set`.
fn first_push(env: &str, set: &str) -> String {
    const TASK: &str = "t";
    const BRANCH: &str = "makiba/t";
    let dir = common::exe::private_folder("mode-push");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["repos/p", "workers/p", "docs", "state", "key"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let gh = root.join("gh");
    common::exe::write(&gh, "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n");
    let clone = root.join("repos/p");
    git_in(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git_in(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            ("src/lib.rs", "pub fn f() {}\n"),
            (
                ".github/workflows/ci.yml",
                "name: ci\non: pull_request\njobs: {}\n",
            ),
        ],
    );
    let origin = root.join("origin.git").to_string_lossy().into_owned();
    git_in(&clone, &["remote", "add", "origin", &origin]);
    git_in(&clone, &["push", "-q", "origin", "main"]);
    let state = root.join("state");
    let worktree = root.join("workers/p").join(TASK);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), TASK),
        &worktree,
        BRANCH,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let state_db = state.join("state.db");
    let w = StateWriter::open(&state_db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(BRANCH),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    stored(&w, "p", set);
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let _makibad = Process(
        makibad::daemon(&root)
            .env("MAKIBA_STATE_DIR", &state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_GH", &gh)
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env(gate::MODE_ENV, env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let read = |sql: &str| -> Option<String> {
        Connection::open_with_flags(&state_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .optional()
            .unwrap_or(None)
    };
    let until = |what: &str, sql: &str| -> String {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(v) = read(sql) {
                return v;
            }
            assert!(Instant::now() < end, "{what}: not within {WAIT:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // `base_resynced` is written last, so the door's writes cannot race makibad's start.
    until(
        "makibad's first Resync",
        "SELECT 'y' FROM events WHERE kind = 'base_resynced' LIMIT 1",
    );
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    commit_in(
        &worktree,
        "f",
        &[("src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n")],
    );
    let r = door.handle(Some(&secretary), "push", json!({"task": TASK}), None, true);
    assert!(r.is_ok(), "push: {r:?}");
    until(
        "push",
        "SELECT status FROM commands WHERE verb = 'push' AND status != 'accepted'",
    )
}

#[test]
fn the_first_push_rule_follows_the_projects_mode() {
    assert_eq!(first_push("human", "acceptance"), "failed");
    assert_eq!(first_push("acceptance", "human"), "done");
}

// ---- the brief ---------------------------------------------------------------------------------

/// The brief of a one-off code task of the early project `slug`, set to `set`.
fn brief_of(slug: &str, set: &str) -> String {
    let clone = init().join("repos").join(slug);
    std::fs::create_dir_all(clone.join(".github")).unwrap();
    git_in(&clone, &["init", "-q"]);
    std::fs::write(clone.join(".github/trust-paths"), "tests/test_listed.py\n").unwrap();
    git_in(&clone, &["add", "."]);
    git_in(&clone, &["commit", "-q", "-m", "base"]);
    git_in(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
        .unwrap();
    event(
        &w,
        "config_set",
        json!({"project": slug, "key": "phase", "value": "early"}),
    );
    stored(&w, slug, set);
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let args = json!({"kind": "code", "task_id": "t1", "title": "fix", "project": slug,
                      "brief": "Secretary brief."});
    door.handle(Some(&secretary), "dispatch", args, None, true)
        .unwrap_or_else(|e| panic!("dispatch refused: {e:?}"));
    Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT brief FROM run_launch ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

const OPENING: &str = "This project is in phase early:";

#[test]
fn a_brief_of_a_project_set_to_acceptance_tells_about_everyday_tests() {
    if !in_mode(
        "human",
        "a_brief_of_a_project_set_to_acceptance_tells_about_everyday_tests",
    ) {
        return;
    }
    let brief = brief_of("modebrief", "acceptance");
    assert!(brief.contains(OPENING), "{brief}");
}

#[test]
fn a_brief_of_a_project_set_to_human_tells_nothing() {
    if !in_mode(
        "acceptance",
        "a_brief_of_a_project_set_to_human_tells_nothing",
    ) {
        return;
    }
    let brief = brief_of("modebriefhuman", "human");
    assert!(!brief.contains(OPENING), "{brief}");
}
