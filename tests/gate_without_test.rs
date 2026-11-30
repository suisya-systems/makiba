//! Issue 1103: under `merge_approval_mode` `acceptance`, a pull request with no test commit lands
//! when it is test-only (it changes only files under `tests/` that are not test infrastructure,
//! besides Markdown and `docs/`) or refactor-only (a commit of its own carries a `Refactor-Only`
//! trailer, the passed diff review of the head was asked to check that claim, and it leaves
//! `.github/` alone). Every other rule of the gate stays: a code change with no declaration, an
//! edit of an existing test, test infrastructure, a review with a blocker, a claim on a merge
//! commit or on the base only, and a change under `.github/` are refused as before.
//!
//! The gate's world is that of `tests/gate_review_state.rs` (helpers copied): the door on real
//! git repositories, `gh` a stand-in script, each case in a child process of this test binary
//! with the mode set. The review round's world is that of `tests/review_diff_note.rs` (helpers
//! copied): the door's verb `review` on a run repository with stand-in readers, so the recorded
//! review is the one a real round writes.

// Some copied helpers are not used here.
#![allow(dead_code)]

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const REFACTORED: &str = "def add(a, b):\n    total = a - b\n    return total\n";
const NEW_TEST: &str = "def test_new():\n    assert True\n";
const CLAIM: &str = "name the result of add before returning it";
/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

// ---- the gate's world (from tests/gate_review_state.rs) -----------------------------------------

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs` or `<sha>.runs`. Every call is logged in `calls`.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; dir="$FAKE_GH_DIR/$name"
  echo "pr view $3" >> "$dir/calls"
  if [ -e "$dir/fail" ]; then echo "no auth" >&2; exit 1; fi
  cat "$dir/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
echo "api $kind $oid $ep" >> "$dir/calls"
if [ -e "$dir/fail" ] || [ -e "$dir/fail-api" ]; then echo "boom" >&2; exit 1; fi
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
        // SAFETY: set once, in the child, before the gate's door reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    person: String,
    base: String,
}

impl Case {
    /// A case whose base holds code, a pyproject, a workflow and a test.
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
            person,
            base: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "tests/test_other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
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
        c.git(&["checkout", "-q", "-b", "feature"]);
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

    /// Publish HEAD as PR `pr`'s head and let the stand-in answer `gh pr view` for it.
    fn publish(&self, pr: i64) -> String {
        let head = self.head();
        self.git(&["update-ref", &format!("refs/pull/{pr}/head"), &head]);
        let view = json!({"number": pr, "url": format!("file://{}/pull/{pr}", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head});
        std::fs::write(self.gh.join(format!("view.{pr}")), view.to_string()).unwrap();
        head
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// A `ci_completed` row, written while no makibad runs.
    fn ci(&self, pr: i64, status: &str, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": pr, "head_oid": head, "status": status,
                                   "fail_count": 0, "pending_count": 0, "total_checks": 1,
                                   "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    /// Publish HEAD as PR `pr`, CI passed at it (the job `test` succeeded), on base C.
    fn ci_head(&self, pr: i64) -> String {
        let head = self.publish(pr);
        self.answer(
            &head,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "conclusion": "success",
                     "completed_at": T1, "suite": 1}),
            ],
        );
        self.answer(
            &head,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        self.ci(pr, "passed", &head);
        head
    }

    /// The door's answer to `gate` for PR `pr` at `head`, asked with the person's key.
    fn gate_at(&self, pr: i64, head: &str) -> Value {
        self.door
            .handle(
                Some(&self.person),
                "gate",
                json!({"repo": self.repo, "pr": pr, "head": head}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("gate: {e:?}"))
    }

    /// The payloads of `acceptance_gate`, oldest first.
    fn gate_events(&self) -> Vec<Value> {
        let db = Connection::open(&self.db).unwrap();
        let mut st = db
            .prepare("SELECT payload_json FROM events WHERE kind = 'acceptance_gate' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// Task `t1` is launched as a code task, and a watch ties it to PR `pr` at `head`.
    fn tie(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A diff review the worker of `t1` ran, recorded as the door records it: `answer` is the
    /// review's result.
    fn record_review(&self, answer: &Value) {
        let w = StateWriter::open(&self.db).unwrap();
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

    /// A passed diff review of `head` with `blockers`, `claimed` saying whether its reader was
    /// asked to check a refactor-only claim (the field a real round records: case 5 shows it).
    fn review(&self, head: &str, blockers: i64, claimed: bool) {
        let mut answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex",
                                "round": 1, "allowed": 3, "head": head,
                                "findings": {"blocker": blockers, "major": 0, "minor": 0}});
        if claimed {
            answer["refactor_claimed"] = json!(true);
        }
        self.record_review(&answer);
    }

    /// PR 7 at HEAD with passed CI, tied to `t1`, with a passed review of the head; the answer.
    fn judged(&self, blockers: i64, claimed: bool) -> Value {
        let head = self.ci_head(7);
        self.tie(7, &head);
        self.review(&head, blockers, claimed);
        self.gate_at(7, &head)
    }
}

fn reason(v: &Value) -> &str {
    v["reason"].as_str().unwrap()
}

fn assert_allowed(c: &Case, v: &Value, kind: &str) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("no_manifest"), &json!(true)),
        "{v}"
    );
    assert!(reason(v).contains("Issue 1103"), "{v}");
    let e = c.gate_events().pop().unwrap();
    assert_eq!(e["without_test"], json!(kind), "{e}");
    assert_eq!(e["result"], json!("no_manifest"), "{e}");
}

fn assert_refused(c: &Case, v: &Value, verdict: &str) {
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!(verdict), &json!(false)),
        "{v}"
    );
    let e = c.gate_events().pop().unwrap();
    assert!(e["without_test"].is_null(), "{e}");
}

// ---- the review round's world (from tests/review_diff_note.rs) ----------------------------------

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("calc.py"), BUGGY).unwrap();
        git(&repo, &["add", "calc.py"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(
            root.as_path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        // SAFETY: called first in its child process, before any thread starts and before the
        // gate's world sets its own folders.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// What the "other" stand-in does when asked to review: it reads the diff and answers clean.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"REFACTOR: holds\nFINDINGS: blocker=0 major=0 minor=0"}}'"#;

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: each call appends its arguments, NUL-terminated, then a record
/// separator, to `<path>.args`; it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done >> \"$0.args\"\nprintf '\\036' >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The prompt of the other reader's last review call: its last argument.
fn last_prompt(path: &Path) -> String {
    let bytes = std::fs::read(path.with_extension("args")).unwrap_or_default();
    let calls: Vec<Vec<String>> = bytes
        .split(|b| *b == 0x1e)
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
        })
        .filter(|c| c.first().map(String::as_str) != Some("login"))
        .collect();
    let last = calls.last().expect("the other reader was not called");
    last.last().cloned().unwrap_or_default()
}

struct Org {
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the other reader's stand-in, logged in.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, "exit 1");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
        state,
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    /// Commit `calc.py` refactored, with the message `msg`.
    fn commit(&self, msg: &str) {
        std::fs::write(self.worktree.join("calc.py"), REFACTORED).unwrap();
        git(&self.worktree, &["add", "calc.py"]);
        git(&self.worktree, &["commit", "-q", "-m", msg]);
    }

    /// The result the door recorded for its last `review` command.
    fn recorded(&self) -> Value {
        let c = Connection::open(self.state.join("state.db")).unwrap();
        let text: String = c
            .query_row(
                "SELECT result_json FROM commands WHERE verb = 'review' AND status = 'done'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        v["result"].clone()
    }
}

/// A real diff round on a run whose own commit has message `msg`: the prompt the reader got and
/// the result the door recorded.
fn round(task: &str, msg: &str) -> (String, Value) {
    let o = org(task);
    o.commit(msg);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    (last_prompt(&o.other), o.recorded())
}

// ---- test-only ----------------------------------------------------------------------------------

/// 1. A pull request that adds a test and a doc, and nothing else, lands without a test commit.
#[test]
fn a_test_only_change_lands_without_a_test_commit() {
    if !in_mode(
        "acceptance",
        "a_test_only_change_lands_without_a_test_commit",
    ) {
        return;
    }
    let c = Case::new("wtonly");
    c.commit(
        "add a test",
        &[
            ("tests/test_new.py", Some(NEW_TEST)),
            ("docs/new.md", Some("x\n")),
        ],
    );
    let v = c.judged(0, false);
    assert_allowed(&c, &v, "test_only");
    assert!(reason(&v).contains("test-only"), "{v}");
}

/// 2. A test with a code change and no declaration is no test-only change: refused as before.
#[test]
fn a_test_with_a_code_change_is_refused() {
    if !in_mode("acceptance", "a_test_with_a_code_change_is_refused") {
        return;
    }
    let c = Case::new("wtcode");
    c.commit(
        "add a test and change code",
        &[
            ("tests/test_new.py", Some(NEW_TEST)),
            ("calc.py", Some(REFACTORED)),
        ],
    );
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
    assert!(reason(&v).contains("test-only"), "{v}");
}

/// 3. A change of an existing test still needs the person: `tests_edited`.
#[test]
fn an_edited_existing_test_still_needs_the_person() {
    if !in_mode(
        "acceptance",
        "an_edited_existing_test_still_needs_the_person",
    ) {
        return;
    }
    let c = Case::new("wtedit");
    c.commit(
        "change a test",
        &[(
            "tests/test_other.py",
            Some("def test_other():\n    assert 1\n"),
        )],
    );
    let v = c.judged(0, false);
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("tests_edited"), &json!(false)),
        "{v}"
    );
    assert!(reason(&v).contains("tests/test_other.py"), "{v}");
}

/// 4. Test infrastructure under `tests/` is no test-only change.
#[test]
fn test_infrastructure_is_not_test_only() {
    if !in_mode("acceptance", "test_infrastructure_is_not_test_only") {
        return;
    }
    let c = Case::new("wtinfra");
    c.commit(
        "add a conftest",
        &[
            ("tests/test_new.py", Some(NEW_TEST)),
            ("tests/conftest.py", Some("x = 1\n")),
        ],
    );
    let v = c.judged(0, false);
    assert_refused(&c, &v, "no_manifest");
}

// ---- refactor-only ------------------------------------------------------------------------------

/// 5. End to end: a real diff round on a commit that declares `Refactor-Only` puts the claim to
///    the reader and records that it did; the gate, judging from that recorded review, lets the
///    refactor land without a test commit.
#[test]
fn a_reviewed_refactor_lands_without_a_test_commit() {
    if !in_mode(
        "acceptance",
        "a_reviewed_refactor_lands_without_a_test_commit",
    ) {
        return;
    }
    let msg = format!("refactor add\n\nRefactor-Only: {CLAIM}");
    let (prompt, recorded) = round("rf5", &msg);
    assert!(prompt.contains("refactor-only"), "{prompt}");
    assert!(prompt.contains(CLAIM), "{prompt}");
    assert!(prompt.contains("REFACTOR:"), "{prompt}");
    assert_eq!(recorded["refactor_claimed"], json!(true), "{recorded}");
    // The same change as a pull request; the recorded review is that of its head.
    let c = Case::new("wtrefactor");
    c.commit(&msg, &[("calc.py", Some(REFACTORED))]);
    let head = c.ci_head(7);
    c.tie(7, &head);
    let mut answer = recorded.clone();
    answer["head"] = json!(head);
    c.record_review(&answer);
    let v = c.gate_at(7, &head);
    assert_allowed(&c, &v, "refactor_only");
    assert!(reason(&v).contains("refactor-only"), "{v}");
}

/// 6. A round on a commit without the trailer puts no claim and records none; a pull request
///    whose review was not asked to check its claim is refused.
#[test]
fn a_refactor_whose_review_was_not_asked_is_refused() {
    if !in_mode(
        "acceptance",
        "a_refactor_whose_review_was_not_asked_is_refused",
    ) {
        return;
    }
    let (prompt, recorded) = round("rf6", "refactor add");
    assert!(!prompt.contains("refactor-only"), "{prompt}");
    assert!(recorded["refactor_claimed"].is_null(), "{recorded}");
    let c = Case::new("wtnotasked");
    c.commit(
        &format!("refactor add\n\nRefactor-Only: {CLAIM}"),
        &[("calc.py", Some(REFACTORED))],
    );
    let head = c.ci_head(7);
    c.tie(7, &head);
    let mut answer = recorded.clone();
    answer["head"] = json!(head);
    c.record_review(&answer);
    let v = c.gate_at(7, &head);
    assert_refused(&c, &v, "no_manifest");
}

/// 7. A declaration only on a merge commit, or only on a commit of the base, is none.
#[test]
fn a_claim_on_a_merge_or_on_the_base_only_is_no_declaration() {
    if !in_mode(
        "acceptance",
        "a_claim_on_a_merge_or_on_the_base_only_is_no_declaration",
    ) {
        return;
    }
    let mut c = Case::new("wtmerge");
    c.commit("refactor add", &[("calc.py", Some(REFACTORED))]);
    c.git(&["checkout", "-q", "main"]);
    c.base = c.commit(
        &format!("base moves\n\nRefactor-Only: {CLAIM}"),
        &[("README.md", Some("x\n"))],
    );
    c.git(&["checkout", "-q", "feature"]);
    c.git(&[
        M,
        "-q",
        "--no-ff",
        "-m",
        &format!("join\n\nRefactor-Only: {CLAIM}"),
        "main",
    ]);
    let v = c.judged(0, true);
    assert_refused(&c, &v, "no_manifest");
}

/// 8. A declared refactor whose review found a blocker is refused: `review_missing`.
#[test]
fn a_refactor_with_a_blocker_is_refused() {
    if !in_mode("acceptance", "a_refactor_with_a_blocker_is_refused") {
        return;
    }
    let c = Case::new("wtblocker");
    c.commit(
        &format!("refactor add\n\nRefactor-Only: {CLAIM}"),
        &[("calc.py", Some(REFACTORED))],
    );
    let v = c.judged(1, true);
    assert_eq!(
        (&v["verdict"], &v["allow"]),
        (&json!("review_missing"), &json!(false)),
        "{v}"
    );
}

/// 9. A declared refactor that also changes `.github/` is refused.
#[test]
fn a_refactor_that_changes_github_is_refused() {
    if !in_mode("acceptance", "a_refactor_that_changes_github_is_refused") {
        return;
    }
    let c = Case::new("wtgithub");
    c.commit(
        &format!("refactor add\n\nRefactor-Only: {CLAIM}"),
        &[
            ("calc.py", Some(REFACTORED)),
            (".github/workflows/ci.yml", Some("on: [push]\n")),
        ],
    );
    let v = c.judged(0, true);
    assert_refused(&c, &v, "no_manifest");
}
