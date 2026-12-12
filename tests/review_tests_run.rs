//! Issue 1427: a passed diff review says whether its reader ran the tests, and why not.
//!
//! A reader reads a fresh copy of the committed head, so it cannot run the tests of a project whose
//! tests need an install step; its verdict must not read as covering them. The reader is asked for
//! a line `TESTS: run <command>` or `TESTS: not run - <why>`; a run counts only when that command
//! alone is among the commands the reader recorded and last exited 0. The word is the answer's
//! `tests`, and ends the review's line under the worker's done report and in the gate's reason.
//!
//! Built like `tests/review_answer_turn.rs` (the door in this process, stand-in readers, a
//! stand-in boundary that runs what follows `--`); the gate's case like
//! `tests/gate_review_state.rs`, in a child process of its own.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";
/// The project's tests: they need the folder `deps/` (ignored by git), which the install step makes.
const SCRIPT: &str = "[ -f deps/tool ] || { echo 'tool: not found' >&2; exit 127; }\n";
const INSTALL: &str = "mkdir deps && : > deps/tool\n";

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
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (name, text) in [
            (".gitignore", "deps/\n"),
            ("run-tests.sh", SCRIPT),
            ("install.sh", INSTALL),
            ("plain-tests.sh", "exit 0\n"),
        ] {
            std::fs::write(repo.join(name), text).unwrap();
            git(&repo, &["add", name]);
        }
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
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
        }
        root
    })
}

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

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-ins: the other reader logged in, the same model answering.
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
    stand_in(&other, 0, "exit 1");
    stand_in(&same, 1, "exit 1");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
        same,
    }
}

/// A codex line of a command that ended with `code`.
fn ran(command: &str, code: i64) -> Value {
    json!({"type": "item.completed", "item": {"type": "command_execution", "command": command,
           "exit_code": code, "status": "completed"}})
}

/// A codex line of a message.
fn says(text: &str) -> Value {
    json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
}

impl Org {
    /// The codex stand-in reads the file under review, prints `lines`, and ends with the findings
    /// line after `tests` (its TESTS line, when it has one).
    fn other_prints(&self, read: &str, lines: &[Value], tests: &str) {
        let mut out = format!("{}\n", ran(&format!("cat {read}"), 0));
        for l in lines {
            out.push_str(&format!("{l}\n"));
        }
        out.push_str(&format!("{}\n", says(&format!("{tests}\n{FINDINGS}"))));
        let file = self.state.join("stream");
        std::fs::write(&file, out).unwrap();
        stand_in(&self.other, 0, &format!("cat '{}'", file.display()));
    }

    fn call(&self, verb: &str, args: Value) -> Response {
        self.door.handle(Some(&self.worker), verb, args, None, true)
    }

    /// A diff round, which passes; its answer.
    fn diff(&self) -> Value {
        let v = self.call("review", json!({"kind": "diff"})).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(
            v["findings"],
            json!({"blocker": 0, "major": 0, "minor": 0}),
            "{v}"
        );
        v
    }

    /// A commit of a file, which no earlier round read.
    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    /// The exit code of `script` in the worker's worktree.
    fn run(&self, script: &str) -> Option<i32> {
        Command::new("sh")
            .arg(script)
            .current_dir(&self.worktree)
            .output()
            .unwrap()
            .status
            .code()
    }

    /// The body of the last done report the secretary got.
    fn told(&self) -> String {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(
            "SELECT body FROM messages WHERE kind = 'report_done' AND recipient = 'secretary'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn prompts(&self) -> String {
        let p = format!("{}.args", self.other.display());
        String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned()
    }
}

/// 1. The tests pass in the worker's worktree after the install step; the reader really runs them
///    in the tree it reads, where nothing is installed. The round passes, and both its answer and
///    the line under the done report say that the tests were not run to a pass.
#[test]
fn a_reader_without_the_install_step_does_not_pass_for_having_run_the_tests() {
    let o = org("tr1");
    o.commit("a.txt");
    assert_eq!(o.run("install.sh"), Some(0));
    assert_eq!(o.run("run-tests.sh"), Some(0));
    let message = says(&format!("TESTS: run sh run-tests.sh\n{FINDINGS}")).to_string();
    let read = ran("cat MAKIBA_REVIEW.diff", 0).to_string();
    stand_in(
        &o.other,
        0,
        &format!(
            r#"printf '%s\n' '{read}'
sh run-tests.sh > /dev/null 2>&1
code=$?
printf '%s\n' "{{\"type\":\"item.completed\",\"item\":{{\"type\":\"command_execution\",\"command\":\"/bin/bash -lc 'sh run-tests.sh'\",\"exit_code\":$code}}}}"
printf '%s\n' '{message}'"#
        ),
    );
    let v = o.diff();
    let want = "tests not run to a pass by the reader: sh run-tests.sh exited 127";
    assert_eq!(v["tests"], want, "{v}");
    o.call(
        "report",
        json!({"state": "done", "task": o.task, "text": "all done",
               "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    let told = o.told();
    assert!(told.contains("passed by codex"), "{told}");
    assert!(told.contains(want), "{told}");
}

/// 2. The reader's own reason is carried, on one line and cut at 200 characters.
#[test]
fn the_readers_reason_is_carried() {
    let o = org("tr2");
    o.commit("a.txt");
    o.other_prints(
        "MAKIBA_REVIEW.diff",
        &[],
        "TESTS: not run - node_modules is missing",
    );
    assert_eq!(
        o.diff()["tests"],
        "tests not run by the reader: node_modules is missing"
    );
    o.other_prints(
        "MAKIBA_REVIEW.diff",
        &[],
        &format!("TESTS: not run - {}", "x".repeat(300)),
    );
    assert_eq!(
        o.diff()["tests"],
        format!("tests not run by the reader: {}", "x".repeat(200))
    );
}

/// 3. A claim of a run the reader did not make is not believed.
#[test]
fn a_run_the_reader_did_not_make_does_not_count() {
    let o = org("tr3");
    o.commit("a.txt");
    o.other_prints(
        "MAKIBA_REVIEW.diff",
        &[ran("sh other.sh", 0)],
        "TESTS: run sh plain-tests.sh",
    );
    assert_eq!(
        o.diff()["tests"],
        "tests not run by the reader: it named sh plain-tests.sh, which it did not run"
    );
}

/// 4. A reader that says nothing of the tests did not run them; nor did the fresh session, which
///    runs no command, whatever it says.
#[test]
fn silence_and_the_fresh_session_are_not_a_run() {
    let o = org("tr4");
    o.commit("a.txt");
    o.other_prints(
        "MAKIBA_REVIEW.diff",
        &[ran("sh plain-tests.sh", 0)],
        "nothing to say",
    );
    assert_eq!(
        o.diff()["tests"],
        "tests not run by the reader: it did not say why"
    );
    stand_in(&o.other, 1, "exit 1");
    let lines = [
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1",
               "name": "Read", "input": {"file_path": "MAKIBA_REVIEW.diff"}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result",
               "tool_use_id": "u1", "content": "the diff"}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false,
               "result": format!("TESTS: run sh plain-tests.sh\n{FINDINGS}")}),
    ];
    let file = o.state.join("same-stream");
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&file, text).unwrap();
    stand_in(
        &o.same,
        0,
        &format!("cat > /dev/null\ncat '{}'", file.display()),
    );
    let v = o.diff();
    assert_eq!(v["reader"], "fresh-session", "{v}");
    assert_eq!(
        v["tests"],
        "tests not run by the reader: it named sh plain-tests.sh, which it did not run"
    );
}

/// 5. A run counts only when the named command ran alone and last exited 0.
#[test]
fn only_a_command_run_alone_counts_as_a_run() {
    let o = org("tr5");
    // One head per case, more than the five rounds a task gets without the person's yes (Issue
    // 1394): the person's own call opens the allowance.
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    drop(w);
    let allow = json!({"task": o.task, "allowed": "unlimited", "reason": "a round per case"});
    o.door
        .handle(Some(&person), "review", allow, None, false)
        .unwrap();
    let script = "sh plain-tests.sh";
    let wrapped = "/bin/bash -lc 'sh plain-tests.sh'";
    let run = "tests run by the reader: sh plain-tests.sh";
    let silent = "tests not run by the reader: it did not say why";
    // The claim, the commands recorded and the word.
    let cases: Vec<(&str, Vec<Value>, &str)> = vec![
        (script, vec![ran(script, 0)], run),
        (script, vec![ran(wrapped, 0)], run),
        (script, vec![ran(wrapped, 1), ran(wrapped, 0)], run),
        (
            script,
            vec![ran(wrapped, 0), ran(wrapped, 1)],
            "tests not run to a pass by the reader: sh plain-tests.sh exited 1",
        ),
        (
            script,
            vec![ran("bash -lc 'sh plain-tests.sh | tail'", 0)],
            "tests not run by the reader: it named sh plain-tests.sh, which it did not run",
        ),
        (
            "sh run-tests.sh | tail",
            vec![ran("bash -lc 'sh run-tests.sh | tail'", 0)],
            silent,
        ),
        (
            "sh -c \"false | true\"",
            vec![ran("bash -lc 'sh -c \"false | true\"'", 0)],
            silent,
        ),
        ("sh -c true", vec![ran("bash -lc 'sh -c true'", 0)], silent),
        (
            "sh run-tests.sh 2>/dev/null",
            vec![ran("bash -lc 'sh run-tests.sh 2>/dev/null'", 0)],
            silent,
        ),
        (
            "sh run-tests.sh;",
            vec![ran("bash -lc 'sh run-tests.sh;'", 0)],
            silent,
        ),
        ("cat a.txt", vec![ran("cat a.txt", 0)], silent),
    ];
    for (i, (claim, lines, want)) in cases.into_iter().enumerate() {
        // Each case reads a head of its own.
        o.commit(&format!("f{i}.txt"));
        o.other_prints("MAKIBA_REVIEW.diff", &lines, &format!("TESTS: run {claim}"));
        assert_eq!(o.diff()["tests"], want, "{claim}: {lines:?}");
    }
}

/// 6. Only a diff round is asked for the line and carries the word.
#[test]
fn a_design_round_says_nothing_of_the_tests() {
    let o = org("tr6");
    o.commit("a.txt");
    o.other_prints("MAKIBA_DESIGN.md", &[], "TESTS: not run - no need");
    let note = "A design whose whole text is this note. ".repeat(8);
    let v = o
        .call("review", json!({"kind": "design", "note": note}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert!(v.get("tests").is_none(), "{v}");
    assert!(!o.prompts().contains("TESTS:"), "{}", o.prompts());
    o.other_prints("MAKIBA_REVIEW.diff", &[], "TESTS: not run - no need");
    o.diff();
    for form in ["`TESTS: run <command>`", "`TESTS: not run - <why>`"] {
        assert!(o.prompts().contains(form), "{}", o.prompts());
    }
}

// ---- the merge gate ----------------------------------------------------------------------------

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

const BUGGY: &str = "def add(a, b):\n    return a - b\n";
const FIXED: &str = "def add(a, b):\n    return a + b\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";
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

/// The gh stand-in's folder. Called once, in the child process of the gate's case.
fn init() -> PathBuf {
    let home = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let script = home.join("gh");
    common::exe::write(&script, STAND_IN);
    std::fs::create_dir_all(home.join("repos")).unwrap();
    // SAFETY: the child process runs one test, and this is its first act.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", &home);
        std::env::set_var("MAKIBA_REPOS_DIR", home.join("repos"));
    }
    home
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
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    /// The person's key: the gate is the person's verb (Issue 433 retired the gate key).
    person: String,
    base: String,
}

impl Case {
    /// A case whose base holds the bug, a pyproject, a workflow and another test.
    fn new(name: &str) -> Case {
        Case::with_base(
            name,
            &[
                ("calc.py", Some(BUGGY)),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
                (
                    "tests/other.py",
                    Some("def test_other():\n    assert True\n"),
                ),
            ],
        )
    }

    fn with_base(name: &str, files: &[(&str, Option<&str>)]) -> Case {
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
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            person,
            base: String::new(),
        };
        c.base = c.commit("base", files);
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

    /// The test commit and the fix.
    fn land(&self) {
        self.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        self.commit("fix", &[("calc.py", Some(FIXED))]);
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

    /// The stand-in's answer of one `gh api` call at `sha`: the lines `--jq` would print.
    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// The check runs at `sha`, each `(app, name, conclusion, suite)`, completed at T1.
    fn checks(&self, sha: &str, runs: &[(i64, &str, &str, i64)]) {
        let lines: Vec<Value> = runs
            .iter()
            .map(|(app, name, c, suite)| {
                json!({"app": app, "name": name, "conclusion": c, "completed_at": T1, "suite": suite})
            })
            .collect();
        self.answer(sha, "check-runs", &lines);
    }

    /// The workflow run at `sha`: workflow 1, suite 1, made against `bases`.
    fn bases(&self, sha: &str, bases: &[&str]) {
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": bases})],
        );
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

    /// CI as the secretary's procedure leaves it: every commit of the PR but its head was pushed
    /// and failed (the job `test` failed there), the head passed; all on base C.
    fn ci_all(&self, pr: i64) -> String {
        let head = self.publish(pr);
        let range = format!("{}..{head}", self.base);
        for sha in self.git(&["rev-list", "--reverse", &range]).lines() {
            let ok = sha == head;
            self.checks(
                sha,
                &[(ACTIONS, "test", if ok { "success" } else { "failure" }, 1)],
            );
            self.bases(sha, &[C]);
            if !ok {
                self.ci(pr, "failed", sha);
            }
        }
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

    /// Task `t1` is launched as `kind`, and a watch ties it to PR `pr` at `head`.
    fn tie(&self, pr: i64, head: &str, kind: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', ?2, 'fake', 'b', '/nonexistent', 'verified')",
                rusqlite::params![run, kind],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![self.repo, pr, head, run],
            )
            .unwrap();
    }

    /// A passed diff review of `head` the worker of `t1` ran, recorded as the door records it.
    fn review(&self, head: &str, tests: Option<&str>) {
        let mut answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                                "allowed": 3, "head": head,
                                "findings": {"blocker": 0, "major": 0, "minor": 0}});
        if let Some(t) = tests {
            answer["tests"] = json!(t);
        }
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
}

/// 7. The gate's reason says it too, and the gate decides as it does without it.
#[test]
fn the_gates_reason_says_whether_the_tests_were_run() {
    if !in_mode(
        "acceptance",
        "the_gates_reason_says_whether_the_tests_were_run",
    ) {
        return;
    }
    let c = Case::new("trgate");
    c.land();
    let head = c.ci_all(7);
    c.tie(7, &head, "code");
    let word = "tests not run by the reader: node_modules is missing";
    for tests in [None, Some(word)] {
        c.review(&head, tests);
        let v = c.gate_at(7, &head);
        assert_eq!(
            (&v["verdict"], &v["allow"]),
            (&json!("passed"), &json!(true)),
            "{v}"
        );
        let reason = v["reason"].as_str().unwrap();
        assert!(reason.contains("passed by codex"), "{v}");
        assert_eq!(reason.contains("tests not run"), tests.is_some(), "{v}");
        assert_eq!(reason.contains(word), tests.is_some(), "{v}");
    }
}
