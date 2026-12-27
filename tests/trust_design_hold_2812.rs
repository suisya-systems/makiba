//! Issue 2812 (line L-K13): makibad itself holds a task whose real changes touch the project's hold
//! list until a design of it is approved, whoever started the task.
//!
//! - The hold list is `.github/design-hold` and `.makiba/design-hold` at the base (their union);
//!   without either, the trust list stands in; without that, only the built-in places are held.
//! - `keep` reads the whole worktree and answers the held paths in `held`; the test commit is then
//!   refused by the commit hook and at the push until a design entry of the task is answered yes by
//!   the person, the operator or makibad.
//! - A push and an update judge every commit that would go to origin, also of a task that never
//!   called `keep`, and also a change a later commit puts back.
//! - A change of the lists alone (`trust-paths`, `design-hold`) holds nothing while each list is
//!   still in the net change; a list that cannot be read holds everything else, and then the
//!   person's yes alone opens the hold.
//!
//! Each test has a project of its own: a git repository whose `main` is pushed to a local bare
//! origin, no network, with a `state.db`, a door and the keys of its own. A design round is the
//! `commands` row the review verb writes, written by SQL (no reader runs here), as
//! `tests/design_auto_approval.rs` does. `makibad` runs in this process on the stand-in base. The
//! lane's tasks are dispatched by the belt's own pass, with `gh` a stand-in answering from files.
//! The commit hook's test starts `makibad` as a process, which opens a port of the system's choice,
//! so that the worktrees carry the hooks it writes. A wait is for a record or a file; its time cap
//! is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::run_repo;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// The hold list of most tests; `src/trusted.rs` is on the trust list too.
const HOLD: (&str, &str) = (
    ".github/design-hold",
    "# the core\nsrc/held.rs\nsrc/trusted.rs\n",
);
const TRUST: (&str, &str) = (".github/trust-paths", "src/trusted.rs\n");
/// A list with a line that is no plain path, so that it cannot be read.
const BROKEN: &str = "src/held.rs and more\n";
/// The files that decide what is held and who approves it.
const LISTS: [&str; 4] = [
    ".github/trust-paths",
    ".makiba/trust-paths",
    ".github/design-hold",
    ".makiba/design-hold",
];
/// The message of a test commit that declares `tests/x.rs`.
const TEST_COMMIT: &str = "test\n\nAcceptance-Test: tests/x.rs";
/// What a hold's refusal says of who approves.
const MAKIBAD_MAY: &str = "makibad approves it where it may";

const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n";

/// `gh issue|pr list|view` answered from the files of the repository's folder, as in
/// `tests/triage_lane.rs`; anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

// ---- git ------------------------------------------------------------------------------------------

/// git in `dir`; `hooks`: with the hooks the repository names, else with none.
fn git_out(dir: &Path, hooks: bool, args: &[&str]) -> Output {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args([
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "-c",
        "commit.gpgsign=false",
    ]);
    if !hooks {
        c.args(["-c", "core.hooksPath=/dev/null"]);
    }
    c.args(args).stdin(Stdio::null()).output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, false, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` in `dir`; `None` removes one.
fn write(dir: &Path, files: &[(&str, Option<&str>)]) {
    for (name, text) in files {
        let path = dir.join(name);
        match text {
            Some(t) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, t).unwrap();
            }
            None => std::fs::remove_file(&path).unwrap(),
        }
    }
}

/// Write `files` in `dir` and commit them alone with `message`; the commit's id.
fn commit_in(dir: &Path, message: &str, files: &[(&str, Option<&str>)]) -> String {
    write(dir, files);
    for (name, _) in files {
        git(dir, &["add", "-A", "-f", "--", name]);
    }
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

// ---- the world ------------------------------------------------------------------------------------

/// The root of the folders, made once per process, and the environment every test shares.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["answers", "goals/o", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(
            &gh,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
        root
    })
}

/// Wait until `done` gives a value; the time cap is a hang watchdog.
fn wait<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + WAIT;
    loop {
        if let Some(v) = done() {
            return v;
        }
        assert!(Instant::now() < until, "watchdog: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A project of its own with its organization's state, door and keys.
struct World {
    name: String,
    clone: PathBuf,
    origin: PathBuf,
    state: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.state.join("makibad.hold-at"));
        let _ = std::fs::remove_file(self.state.join("makibad.held"));
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// One task at work: its branch and worktree, and its worker's key.
struct Task {
    task: String,
    branch: String,
    worktree: PathBuf,
    worker: String,
}

/// Project `name` whose `main` holds a few sources, a test, a document and `files`.
fn world(name: &str, files: &[(&str, &str)]) -> World {
    let root = root();
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut all = vec![
        ("src/plain.rs", Some("// plain\n")),
        ("src/held.rs", Some("// held\n")),
        ("src/trusted.rs", Some("// trusted\n")),
        ("tests/old.rs", Some("#[test]\nfn old() {}\n")),
        ("docs/a.md", Some("a\n")),
    ];
    all.extend(files.iter().map(|(p, t)| (*p, Some(*t))));
    commit_in(&clone, "first", &all);
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    World {
        name: name.into(),
        clone,
        origin,
        state,
        door,
        secretary,
        person,
        daemon: None,
    }
}

/// `world` with the hold list `HOLD` and the trust list `TRUST`.
fn listed(name: &str) -> World {
    world(name, &[HOLD, TRUST])
}

impl World {
    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn conn(&self) -> Connection {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    fn person(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    fn base(&self) -> String {
        git(&self.clone, &["rev-parse", "main"])
    }

    /// `main` moves on by a commit of `files`, at origin too; its id.
    fn main_moves(&self, files: &[(&str, Option<&str>)]) -> String {
        let id = commit_in(&self.clone, "main moves on", files);
        git(&self.clone, &["push", "-q", "origin", "main"]);
        git(&self.clone, &["fetch", "-q", "origin"]);
        id
    }

    /// Dispatches the code task `<project>-<n>` as the secretary.
    fn dispatch(&self, n: &str, design_first: bool) -> String {
        let task = format!("{}-{n}", self.name);
        let mut args = json!({
            "kind": "code", "task_id": task, "title": format!("the task {task}"),
            "brief": "do it", "project": self.name, "branch": format!("makiba/{task}"),
        });
        if design_first {
            args["design_first"] = json!(true);
        }
        let r = self.secretary("dispatch", args);
        assert!(r.is_ok(), "dispatch: {r:?}");
        task
    }

    /// The dispatched `task` made to be at work: its worktree made from `main`, its launch
    /// verified. Before `start`, so that makibad does not launch it.
    fn at_work(&self, task: &str) -> Task {
        let w = self.writer();
        let (worktree, branch): (String, Option<String>) = w
            .conn()
            .query_row(
                "SELECT l.worktree, r.branch FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let branch = branch.unwrap_or_else(|| format!("makiba/{task}"));
        let worktree = PathBuf::from(worktree);
        run_repo::create_for_worker(
            &self.clone,
            &run_repo::dir(&self.state.join("settings"), task),
            &worktree,
            &branch,
            "main",
            &self.state.join("git-hooks"),
        )
        .unwrap();
        self.verified(task, &branch, worktree)
    }

    /// The run of `task` in use with its launch verified, and its worker's key.
    fn verified(&self, task: &str, branch: &str, worktree: PathBuf) -> Task {
        let w = self.writer();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: &self.name,
                status: Some("in_use"),
                branch: Some(branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE run_launch SET stage = 'verified' WHERE run_id = ?1",
                [run],
            )
            .unwrap();
        let worker = issue_key(&w, Role::Worker, &worker_agent_id(task), Some(run), None).unwrap();
        Task {
            task: task.into(),
            branch: branch.into(),
            worktree,
            worker,
        }
    }

    /// An everyday code task at work.
    fn task(&self, n: &str) -> Task {
        self.at_work(&self.dispatch(n, false))
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        // The first `Resync` handled, so the door's writes cannot race makibad's start writes.
        wait("makibad's first Resync", || {
            let n: i64 = self
                .conn()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            (n > 0).then_some(())
        });
        // The stand-in base has no terminal of these runs, so makibad takes each for lost, once.
        wait("makibad to take the runs for lost", || {
            let n: i64 = self
                .conn()
                .query_row(
                    "SELECT count(*) FROM runs WHERE status = 'in_use'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (n == 0).then_some(())
        });
        self.writer()
            .conn()
            .execute(
                "UPDATE runs SET status = 'in_use', outcome_note = NULL, completed_at = NULL
                 WHERE status = 'failed'",
                [],
            )
            .unwrap();
    }

    /// `keep` of `paths` by the worker of `t`.
    fn try_keep(&self, t: &Task, paths: &[&str]) -> Response {
        self.door.handle(
            Some(&t.worker),
            "keep",
            json!({"task": t.task, "paths": paths}),
            None,
            true,
        )
    }

    /// `files` written and marked in the worktree of `t` and kept: the held paths `keep` answers,
    /// which `change_kept` records too.
    fn keep(&self, t: &Task, files: &[(&str, Option<&str>)]) -> Vec<String> {
        write(&t.worktree, files);
        let paths: Vec<&str> = files.iter().map(|(p, _)| *p).collect();
        for (p, text) in files {
            if text.is_some() {
                git(&t.worktree, &["add", "-N", "-f", "--", p]);
            }
        }
        self.kept(t, &paths)
    }

    /// `keep` of `paths` as the worktree of `t` stands: the held paths it answers and records.
    fn kept(&self, t: &Task, paths: &[&str]) -> Vec<String> {
        let r = self
            .try_keep(t, paths)
            .unwrap_or_else(|e| panic!("keep {paths:?}: {e:?}"));
        let recorded: String = self
            .conn()
            .query_row(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'change_kept' AND r.task_id = ?1 ORDER BY e.id DESC LIMIT 1",
                [&t.task],
                |r| r.get(0),
            )
            .unwrap();
        let recorded: Value = serde_json::from_str(&recorded).unwrap();
        assert_eq!(r["held"], recorded["held"], "the answer and the record");
        let held = r["held"].as_array().cloned().unwrap_or_default();
        held.iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect()
    }

    /// `push` or `update` of `t` by the secretary; how makibad finished it.
    fn send(&self, verb: &str, t: &Task) -> String {
        self.ask(verb, t);
        self.finished(verb, t)
    }

    fn ask(&self, verb: &str, t: &Task) {
        let mut args = json!({"task": t.task});
        if verb == "update" {
            args["base"] = json!("main");
        }
        let r = self.secretary(verb, args);
        assert!(r.is_ok(), "{verb}: {r:?}");
    }

    fn finished(&self, verb: &str, t: &Task) -> String {
        wait(&format!("the {verb} of {} to end", t.task), || {
            self.conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = ?1
                       AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1",
                    [verb, &t.task],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .filter(|s| s != "accepted")
        })
    }

    fn at_origin(&self, t: &Task) -> Option<String> {
        let rev = format!("refs/heads/{}", t.branch);
        let out = git_out(&self.origin, false, &["rev-parse", "--verify", "-q", &rev]);
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The newest notice makibad sent the secretary about `t`.
    fn notice(&self, t: &Task) -> String {
        self.conn()
            .query_row(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id DESC LIMIT 1",
                [&t.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// `push` of `t` goes: origin holds its head.
    fn goes(&self, case: &str, t: &Task) {
        let end = self.send("push", t);
        assert_eq!(end, "done", "{case}: {}", self.notice(t));
        let head = git(&t.worktree, &["rev-parse", "HEAD"]);
        assert_eq!(self.at_origin(t), Some(head), "{case}");
    }

    /// `verb` of `t` is refused as line L-K13's hold, naming each of `words`; origin's branch is as
    /// it was.
    fn held_back(&self, case: &str, verb: &str, t: &Task, words: &[&str]) -> String {
        let before = self.at_origin(t);
        let end = self.send(verb, t);
        assert_eq!(
            self.at_origin(t),
            before,
            "{case}: something reached origin"
        );
        assert_eq!(end, "failed", "{case}: the {verb} was not refused");
        let why = self.notice(t);
        for w in words
            .iter()
            .chain(&["L-K13", "nothing was pushed", MAKIBAD_MAY])
        {
            assert!(why.contains(w), "{case}: {w:?} is not in: {why}");
        }
        why
    }

    /// A design round of `t` that passed, listing `files`, as the review verb records it.
    fn round(&self, t: &Task, files: &[&str]) {
        let mut note = String::from("The design: what it changes and why.\n\nFiles:\n");
        for f in files {
            note.push_str(&format!("- {f}\n"));
        }
        note.push_str("\nThe end of the design.\n");
        let base = self.base();
        let result = json!({
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 1,
            "base": base, "head": base, "text": "the answer",
            "findings": {"blocker": 0, "major": 0, "minor": 0},
        });
        self.writer()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES (?1, 'review', ?2, 'done', ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    worker_agent_id(&t.task),
                    json!({"kind": "design", "note": note}).to_string(),
                    json!({"ok": true, "result": result}).to_string()
                ],
            )
            .unwrap();
    }

    /// A design question of `t`, added with `extra` and escalated; its id and its status then.
    fn escalate(&self, t: &Task, question: &str, extra: Value) -> (i64, String) {
        let mut args = json!({
            "action": "add", "task": t.task, "question": question,
            "background": "the design is written and reviewed",
            "if_yes": "the worker goes on", "if_no": "the worker changes the design",
            "recommend": "yes", "why": "the review found nothing left",
            "stop_kind": "design", "recommend_answer": "yes",
        });
        if let (Value::Object(a), Value::Object(e)) = (&mut args, extra) {
            a.extend(e);
        }
        let id = self.secretary("pending", args).unwrap()["id"]
            .as_i64()
            .unwrap();
        let r = self
            .secretary("pending", json!({"action": "escalate", "id": id}))
            .unwrap_or_else(|e| panic!("escalate {id}: {e:?}"));
        (id, r["status"].as_str().unwrap().to_string())
    }

    /// makibad approves the design of `t` that lists `files`.
    fn makibad_approves(&self, t: &Task, files: &[&str]) {
        self.round(t, files);
        let (_, status) = self.escalate(t, "Approve the design?", json!({}));
        assert_eq!(status, "answered", "makibad did not approve {files:?}");
    }

    /// makibad does not approve the design of `t`, whatever its round says: the question waits for
    /// the person. Its id.
    fn person_is_asked(&self, t: &Task, question: &str, extra: Value) -> i64 {
        let (id, status) = self.escalate(t, question, extra);
        assert_eq!(status, "escalated", "{question}");
        id
    }

    fn person_says_yes(&self, id: i64) {
        let r = self.person("answer", json!({"id": id, "answer": "yes"}));
        assert!(r.is_ok(), "the person's answer: {r:?}");
    }
}

impl Task {
    fn commit(&self, message: &str, files: &[(&str, Option<&str>)]) -> String {
        commit_in(&self.worktree, message, files)
    }

    /// Everything uncommitted taken out of the worktree, the new files too.
    fn take_out(&self) {
        git(&self.worktree, &["reset", "-q", "--hard"]);
        git(&self.worktree, &["clean", "-fdq"]);
    }

    /// The test commit: `tests/x.rs`, declared.
    fn test_commit(&self) -> String {
        self.commit(TEST_COMMIT, &[("tests/x.rs", Some("#[test]\nfn x() {}\n"))])
    }

    /// `path` as `main` has it, committed.
    fn put_back(&self, path: &str) -> String {
        let text = git_out(
            &self.worktree,
            false,
            &["show", &format!("refs/remotes/origin/main:{path}")],
        );
        let text = text
            .status
            .success()
            .then(|| String::from_utf8(text.stdout).unwrap());
        self.commit("put back", &[(path, text.as_deref())])
    }
}

const CHANGED: Option<&str> = Some("// changed\n");
const A_TEST: (&str, Option<&str>) = ("tests/new.rs", Some("#[test]\nfn new() {}\n"));

// ---- a lane's task --------------------------------------------------------------------------------

/// Project `name` with a triage lane the person approved, and the one task the belt dispatched in
/// it for Issue 5.
fn lane(name: &str) -> (World, String) {
    let o = listed(name);
    let url = format!("https://github.com/o/{name}");
    let root = root();
    std::fs::write(root.join(format!("goals/o/{name}.md")), LEDGER).unwrap();
    let answers = root.join(format!("answers/o_{name}"));
    std::fs::create_dir_all(&answers).unwrap();
    let five = json!([{"number": 5, "title": "Five", "labels": [], "milestone": null,
        "body": "Do five.\n\n## Goal clause\n\n- G1 the clause it serves\n",
        "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
        "comments": []}]);
    std::fs::write(answers.join("issue-open.json"), five.to_string()).unwrap();
    let w = o.writer();
    w.ensure_project(name, None, Some(&url)).unwrap();
    let id = o
        .door
        .handle(
            Some(&o.person),
            "range",
            json!({"action": "propose", "project": name, "issues": [5], "at_once": 1,
                   "budget_tasks": 1, "brief_head": "The brief head.", "lane": "triage"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let mut pass = || w.transaction(|w| belt.pass(w)).unwrap();
    let read = wait("the lane's read", || {
        pass();
        o.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.range_id') = ?1
                   AND json_extract(payload_json, '$.complete') = 1",
                [id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .unwrap()
    });
    let r = o.door.handle(
        Some(&o.person),
        "range",
        json!({"action": "approve", "id": id, "read": read,
               "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        None,
        true,
    );
    assert!(r.is_ok(), "approve: {r:?}");
    let task = format!("r{id}-5");
    wait("the lane's task", || {
        pass();
        o.conn()
            .query_row("SELECT 1 FROM runs WHERE task_id = ?1", [&task], |_| Ok(()))
            .optional()
            .unwrap()
    });
    // The rest of the test is of a project with a local origin only, and the lane is over.
    w.conn()
        .execute(
            "UPDATE ranges SET status = 'ended', ended_reason = 'person' WHERE id = ?1",
            [id],
        )
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = NULL WHERE slug = ?1",
            [name],
        )
        .unwrap();
    (o, task)
}

/// Case 1: a lane's task keeps a held path: its test commit does not go before the person's yes.
#[test]
fn a_kept_change_of_the_hold_list_waits_for_the_persons_yes() {
    let (mut o, task) = lane("lheld");
    let t = o.at_work(&task);
    o.start();
    let held = o.keep(
        &t,
        &[("src/trusted.rs", CHANGED), ("src/plain.rs", CHANGED)],
    );
    assert_eq!(held, ["src/trusted.rs"]);
    t.take_out();
    let test = t.test_commit();
    let why = o.held_back(
        "before the yes",
        "push",
        &t,
        &["src/trusted.rs", "tests/x.rs"],
    );
    assert!(!why.contains("and the person answers yes"), "{why}");
    o.round(&t, &["src/trusted.rs"]);
    let id = o.person_is_asked(&t, "Approve the design?", json!({}));
    o.held_back("asked, not answered", "push", &t, &["src/trusted.rs"]);
    o.person_says_yes(id);
    o.goes("after the yes", &t);
    assert_eq!(o.at_origin(&t), Some(test));
}

/// Case 4: an everyday task of a lane is not held.
#[test]
fn an_everyday_task_of_a_lane_goes() {
    let (mut o, task) = lane("lplain");
    let t = o.at_work(&task);
    o.start();
    let none: [&str; 0] = [];
    assert_eq!(o.keep(&t, &[("src/plain.rs", CHANGED)]), none);
    t.take_out();
    t.test_commit();
    o.goes("the test commit", &t);
}

// ---- who opens it ---------------------------------------------------------------------------------

/// Cases 2 and 3: makibad's own approval opens the hold for the files its design lists; an answer
/// the secretary carries does not.
#[test]
fn makibads_yes_opens_the_hold_and_the_secretarys_does_not() {
    let mut o = listed("who");
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    assert_eq!(o.keep(&a, &[("src/held.rs", CHANGED)]), ["src/held.rs"]);
    a.take_out();
    a.test_commit();
    o.held_back("no design", "push", &a, &["src/held.rs"]);
    o.makibad_approves(&a, &["src/held.rs", "tests/x.rs"]);
    o.goes("makibad approved it", &a);

    b.commit("the change", &[("src/held.rs", CHANGED)]);
    let id = o.person_is_asked(&b, "Approve the design of b?", json!({}));
    let r = o.secretary("answer", json!({"id": id, "answer": "yes"}));
    assert!(r.is_ok(), "the secretary's answer: {r:?}");
    o.held_back("the secretary's yes", "push", &b, &["src/held.rs"]);
    o.makibad_approves(&b, &["src/held.rs"]);
    o.goes("the change makibad approved", &b);
}

/// Case 13: a held file kept and then dropped: the task still waits, until makibad approves a
/// design without the file, or the person says yes where makibad may not.
#[test]
fn a_dropped_held_file_still_waits_for_a_design() {
    let mut o = listed("dropped");
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    for t in [&a, &b] {
        assert_eq!(
            o.keep(t, &[("src/trusted.rs", CHANGED)]),
            ["src/trusted.rs"]
        );
        t.take_out();
        o.keep(t, &[("src/plain.rs", CHANGED)]);
        t.take_out();
        t.test_commit();
        o.held_back("dropped", "push", t, &["src/trusted.rs"]);
    }
    o.makibad_approves(&a, &["src/plain.rs"]);
    o.goes("a design without it", &a);
    o.round(&b, &["src/plain.rs"]);
    let id = o.person_is_asked(&b, "Approve the design of b?", json!({"owner": true}));
    o.held_back("the person's to answer", "push", &b, &["src/trusted.rs"]);
    o.person_says_yes(id);
    o.goes("the person's yes", &b);
}

/// Case 14: a yes of makibad's does not open a `design_first` task that keeps a held path; its
/// refusal asks for the person's yes, as before.
#[test]
fn a_design_first_task_still_waits_for_the_person() {
    let mut o = listed("first");
    let t = o.at_work(&o.dispatch("a", true));
    o.start();
    assert_eq!(o.keep(&t, &[("src/held.rs", CHANGED)]), ["src/held.rs"]);
    t.take_out();
    t.test_commit();
    o.round(&t, &["src/held.rs"]);
    let id = o.person_is_asked(&t, "Approve the design?", json!({}));
    // No path of makibad's answers it; were there such an answer, it would not count.
    o.writer()
        .conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes', answered_by = 'makibad'
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(o.send("push", &t), "failed");
    assert_eq!(o.at_origin(&t), None);
    let why = o.notice(&t);
    assert!(why.contains("and the person answers yes"), "{why}");
    assert!(!why.contains(MAKIBAD_MAY), "{why}");
    let id = o.person_is_asked(&t, "Approve the design, again?", json!({}));
    o.person_says_yes(id);
    o.goes("the person's yes", &t);
}

// ---- what is held ---------------------------------------------------------------------------------

/// Cases 5, 7, 10, 15 and 19: `keep` reads the whole worktree against the clone's base; a new
/// source on no list, a listed test and the sandbox's empty files hold nothing.
#[test]
fn keep_reads_the_whole_worktree() {
    let hold = (
        ".github/design-hold",
        "src/held.rs\nsrc/guards/\ntests/listed.rs\n",
    );
    let mut o = world(
        "whole",
        &[hold, TRUST, ("tests/listed.rs", "#[test]\nfn l() {}\n")],
    );
    let ts = ["a", "b", "c", "d", "e"].map(|n| o.task(n));
    let [a, b, c, d, e] = &ts;
    o.start();
    // 5: a changed file and a new one, neither named to `keep`, the new one not marked.
    write(
        &a.worktree,
        &[
            ("src/plain.rs", CHANGED),
            ("src/held.rs", CHANGED),
            ("src/guards/new.rs", CHANGED),
        ],
    );
    assert_eq!(
        o.kept(a, &["src/plain.rs"]),
        ["src/guards/new.rs", "src/held.rs"]
    );
    // 7: a new source file on no list goes.
    let none: [&str; 0] = [];
    assert_eq!(o.keep(b, &[("src/new.rs", CHANGED)]), none);
    b.take_out();
    b.commit("a new file", &[("src/new.rs", CHANGED)]);
    o.goes("a new source", b);
    // 10: a listed test alone.
    let listed_test = (
        "tests/listed.rs",
        Some("#[test]\nfn l() { assert!(true) }\n"),
    );
    assert_eq!(o.keep(c, &[listed_test]), none);
    c.take_out();
    c.commit("a test", &[listed_test]);
    o.goes("a listed test", c);
    // 15: the empty files the sandbox leaves in a worktree.
    write(
        &d.worktree,
        &[
            (".mcp.json", Some("")),
            (".claude/settings.json", Some("")),
            ("src/plain.rs", CHANGED),
        ],
    );
    assert_eq!(o.kept(d, &["src/plain.rs"]), none);
    // 19: the run's own `origin/main` is the worker's to move.
    let moved = e.commit("the change", &[("src/held.rs", CHANGED)]);
    git(
        &e.worktree,
        &["update-ref", "refs/remotes/origin/main", &moved],
    );
    assert_eq!(o.keep(e, &[("src/plain.rs", CHANGED)]), ["src/held.rs"]);
}

/// Case 8: with no hold file the trust list holds; with no list at all, the built-in places alone;
/// a list that cannot be read holds every change and is named.
#[test]
fn without_a_hold_list_the_trust_list_holds() {
    let none: [&str; 0] = [];
    let mut o = world("trusts", &[TRUST]);
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    assert_eq!(
        o.keep(&a, &[("src/trusted.rs", CHANGED), ("src/held.rs", CHANGED)]),
        ["src/trusted.rs"]
    );
    b.commit("the change", &[("src/trusted.rs", CHANGED)]);
    o.held_back("the trust list", "push", &b, &["src/trusted.rs"]);

    let mut o = world("bare", &[]);
    let (a, b, c) = (o.task("a"), o.task("b"), o.task("c"));
    o.start();
    assert_eq!(o.keep(&a, &[("src/held.rs", CHANGED)]), none);
    assert_eq!(
        o.keep(
            &b,
            &[
                (".github/workflows/x.yml", CHANGED),
                (".claude/rules/x.md", CHANGED),
                ("src/held.rs", CHANGED),
            ]
        ),
        [".claude/rules/x.md", ".github/workflows/x.yml"]
    );
    c.commit("a workflow", &[(".github/workflows/x.yml", CHANGED)]);
    o.held_back("built in", "push", &c, &[".github/workflows/x.yml"]);

    let mut o = world("broken", &[(".makiba/design-hold", BROKEN), TRUST]);
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    write(&a.worktree, &[("src/plain.rs", CHANGED)]);
    let r = o.try_keep(&a, &["src/plain.rs"]).unwrap();
    assert_eq!(r["held"], json!(["src/plain.rs"]), "{r}");
    let next = r["next"].as_str().unwrap();
    assert!(next.contains(".makiba/design-hold"), "{next}");
    b.commit("the change", &[("src/plain.rs", CHANGED)]);
    o.held_back(
        "unreadable",
        "push",
        &b,
        &["src/plain.rs", ".makiba/design-hold", "cannot be read"],
    );
}

/// Case 9: a run dispatched before this change carries no mark and is not judged.
#[test]
fn a_task_without_the_mark_is_not_stopped() {
    let mut o = listed("unmarked");
    let w = o.writer();
    let task = "unmarked-a";
    let worktree = root().join("workers/unmarked").join(task);
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "unmarked",
            status: Some("in_use"),
            branch: Some("makiba/unmarked-a"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'unmarked-s', 'code', 'fake', 'the brief', ?2, 'verified')",
            params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    drop(w);
    let t = o.at_work(task);
    o.start();
    let none: [&str; 0] = [];
    assert_eq!(o.keep(&t, &[("src/held.rs", CHANGED)]), none);
    t.take_out();
    t.commit("the change", &[("src/held.rs", CHANGED)]);
    o.goes("no mark", &t);
}

/// Case 18: a trust list set at the door alone holds; one set there and one in the file hold
/// together.
#[test]
fn a_trust_list_set_at_the_door_holds() {
    for (name, files, held) in [
        ("door", &[][..], &["src/held.rs"][..]),
        ("both", &[TRUST][..], &["src/held.rs", "src/trusted.rs"][..]),
    ] {
        let mut o = world(name, files);
        let (a, b) = (o.task("a"), o.task("b"));
        let r = o.person(
            "config",
            json!({"action": "set", "key": "trust-paths", "value": "src/held.rs",
                   "project": name}),
        );
        assert!(r.is_ok(), "config: {r:?}");
        o.start();
        let change = [("src/held.rs", CHANGED), ("src/trusted.rs", CHANGED)];
        assert_eq!(o.keep(&a, &change), held, "{name}");
        b.commit("the change", &change);
        o.held_back(name, "push", &b, held);
    }
}

/// Case 22: a lane's change of a module's root and of a file beside it, the case that began the
/// Issue: held with the list's line for `src/bot/mod.rs`, not without it.
#[test]
fn a_listed_module_root_is_held_and_not_without_its_line() {
    let bot = [
        ("src/bot/mod.rs", "// the bot\n"),
        ("src/bot/history.rs", "// history\n"),
        TRUST,
    ];
    let change = [("src/bot/mod.rs", CHANGED), ("src/bot/history.rs", CHANGED)];
    for (name, list, held) in [
        (
            "bot",
            "src/held.rs\nsrc/bot/mod.rs\n",
            &["src/bot/mod.rs"][..],
        ),
        ("botless", "src/held.rs\n", &[][..]),
    ] {
        let mut files = bot.to_vec();
        files.push((".github/design-hold", list));
        let mut o = world(name, &files);
        let t = o.task("a");
        o.start();
        assert_eq!(o.keep(&t, &change), held, "{name}");
    }
}

// ---- the push -------------------------------------------------------------------------------------

/// Case 6: a held change that was never kept is refused at the push, with no design and with one
/// that names no held file, and at an update.
#[test]
fn a_change_never_kept_is_refused_at_the_push_and_the_update() {
    let mut o = listed("never");
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    a.commit("the change", &[("src/held.rs", CHANGED)]);
    o.held_back("no design", "push", &a, &["src/held.rs"]);
    o.makibad_approves(&a, &["src/plain.rs"]);
    o.held_back("a design without it", "push", &a, &["src/held.rs"]);

    b.commit("plain", &[("src/plain.rs", CHANGED)]);
    o.goes("the plain part", &b);
    b.commit("the change", &[("src/held.rs", CHANGED)]);
    o.held_back("the update", "update", &b, &["src/held.rs"]);
}

/// Case 12: a held file one commit changes and the next puts back is refused, by its name whatever
/// letters it has; a commit message that only names a held path holds nothing.
#[test]
fn a_held_file_changed_and_put_back_is_refused() {
    let accented = "src/gardé.rs";
    let hold = (
        ".github/design-hold",
        "src/held.rs\nsrc/trusted.rs\nsrc/gardé.rs\n",
    );
    let mut o = world("restored", &[hold, TRUST, (accented, "// é\n")]);
    let (a, b, c) = (o.task("a"), o.task("b"), o.task("c"));
    o.start();
    for (t, path) in [(&a, "src/held.rs"), (&b, accented)] {
        t.commit("plain", &[("src/plain.rs", CHANGED)]);
        t.commit("the change", &[(path, CHANGED)]);
        t.put_back(path);
        o.held_back("put back", "push", t, &[path]);
    }
    o.makibad_approves(&a, &["src/plain.rs"]);
    o.held_back("not in the design", "push", &a, &["src/held.rs"]);

    c.commit(
        "says src/held.rs\n\nsrc/held.rs\n",
        &[("src/plain.rs", CHANGED)],
    );
    o.goes("only named in the message", &c);
}

/// Case 16: `keep` is refused while a push of the task is under way, and records the held path once
/// it has ended.
#[test]
fn keep_waits_for_a_push_under_way() {
    let mut o = listed("busy");
    let t = o.task("a");
    std::fs::write(o.state.join("makibad.hold-at"), "push_sending").unwrap();
    o.start();
    t.commit("plain", &[("src/plain.rs", CHANGED)]);
    o.ask("push", &t);
    let mark = o.state.join("makibad.held");
    wait("the push held before it sends", || {
        mark.exists().then_some(())
    });
    write(&t.worktree, &[("src/held.rs", CHANGED)]);
    let r = o.try_keep(&t, &["src/held.rs"]);
    std::fs::remove_file(o.state.join("makibad.hold-at")).unwrap();
    std::fs::remove_file(&mark).unwrap();
    let e = r.expect_err("keep is refused while the push is under way");
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("under way"), "{e:?}");
    assert_eq!(o.finished("push", &t), "done");
    assert_eq!(o.kept(&t, &["src/held.rs"]), ["src/held.rs"]);
}

/// Case 17: a path that came onto the trust list after makibad's approval is the person's to
/// approve, also when a later commit puts it back.
#[test]
fn a_path_trusted_since_the_approval_goes_to_the_person() {
    let mut o = listed("since");
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    for t in [&a, &b] {
        o.makibad_approves(t, &["src/held.rs"]);
        t.commit("the change", &[("src/held.rs", CHANGED)]);
    }
    o.goes("before the list moved", &a);
    o.main_moves(&[(TRUST.0, Some("src/trusted.rs\nsrc/held.rs\n"))]);
    // `git` in a run reads the clone's objects; its own `origin/main` is as it was.
    b.put_back("src/held.rs");
    o.held_back("trusted since", "push", &b, &["src/held.rs"]);
}

/// Case 26: a merge that takes the older version of a held file, and a second one that puts the
/// present one back, is refused; a clean merge of a base that changed a held file is not counted.
#[test]
fn a_merge_is_judged_by_what_it_changes_itself() {
    let mut o = listed("merges");
    let old = o.base();
    let new = o.main_moves(&[("src/held.rs", Some("// held, second\n"))]);
    let (a, b) = (o.task("a"), o.task("b"));
    o.start();
    let merge = |held: &str, other: &str| {
        let head = git(&a.worktree, &["rev-parse", "HEAD"]);
        git(&a.worktree, &["checkout", "-q", held, "--", "src/held.rs"]);
        let tree = git(&a.worktree, &["write-tree"]);
        let id = git(
            &a.worktree,
            &[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-p",
                other,
                "-m",
                "merge",
            ],
        );
        git(&a.worktree, &["reset", "-q", "--hard", &id]);
    };
    a.commit("plain", &[("src/plain.rs", CHANGED)]);
    merge(&old, &old);
    merge(&new, &new);
    let net = git(&a.worktree, &["diff", "--name-only", &new, "HEAD"]);
    assert_eq!(net, "src/plain.rs", "the merges leave no net change");
    o.held_back("the older version", "push", &a, &["src/held.rs"]);

    b.commit("plain", &[("src/plain.rs", CHANGED)]);
    let moved = o.main_moves(&[("src/held.rs", Some("// held, third\n"))]);
    git(&b.worktree, &["merge", "-q", "--no-edit", &moved]);
    let parents = git(&b.worktree, &["rev-list", "--parents", "-1", "HEAD"]);
    assert_eq!(parents.split(' ').count(), 3, "a merge commit: {parents}");
    let none: [&str; 0] = [];
    assert_eq!(o.keep(&b, &[("docs/a.md", Some("b\n"))]), none);
    b.take_out();
    o.goes("a clean merge of the base", &b);
}

// ---- the lists themselves -------------------------------------------------------------------------

/// A new text of a list file, which every list can hold.
const NEW_LIST: Option<&str> = Some("src/held.rs\nsrc/trusted.rs\nsrc/plain.rs\n");

/// Case 20: each list alone, beside a document and beside a test, is not held at `keep` and goes;
/// also where the base's own list cannot be read.
#[test]
fn a_change_of_a_list_alone_is_not_held() {
    let none: [&str; 0] = [];
    for (name, files) in [
        ("lists", [HOLD, TRUST]),
        ("listsbroken", [(".github/design-hold", BROKEN), TRUST]),
    ] {
        let mut o = world(name, &files);
        let ts: Vec<Task> = (0..LISTS.len()).map(|n| o.task(&format!("l{n}"))).collect();
        o.start();
        for (list, t) in LISTS.iter().zip(&ts) {
            let case = format!("{name}: {list}");
            let change = [(*list, NEW_LIST), ("docs/a.md", CHANGED), A_TEST];
            assert_eq!(o.keep(t, &change[..1]), none, "{case}");
            assert_eq!(o.keep(t, &change[..2]), none, "{case}, a document");
            assert_eq!(o.keep(t, &change), none, "{case}, a test");
            t.take_out();
            t.commit("the list", &change);
            o.goes(&case, t);
        }
        // The rule is of the lists: anything else is judged there as before.
        let held = &ts[0];
        let more = o.keep(held, &[("src/held.rs", CHANGED)]);
        assert!(
            more.contains(&"src/held.rs".to_string()),
            "{name}: {more:?}"
        );
    }
}

/// Cases 21 and 24: a list beside anything else is held with it: a line of code, a workflow,
/// another list of makiba's, a test inside a built-in place, a document on the hold list; and one
/// that went out alone is, when code follows on the same branch.
#[test]
fn a_list_beside_anything_else_is_held() {
    let list = ".github/trust-paths";
    let hold = (".github/design-hold", "src/held.rs\ndocs/listed.md\n");
    let mut o = world("beside", &[hold, TRUST, ("docs/listed.md", "l\n")]);
    // (what stands beside the list, whether it is held itself)
    let beside = [
        ("src/plain.rs", false),
        (".github/workflows/x.yml", true),
        (".github/check-paths", true),
        (".github/tests/x.rs", true),
        ("docs/listed.md", true),
    ];
    let ts: Vec<Task> = (0..beside.len())
        .map(|n| o.task(&format!("b{n}")))
        .collect();
    let last = o.task("late");
    o.start();
    for ((other, held), t) in beside.iter().zip(&ts) {
        let change = [(list, NEW_LIST), (*other, Some("src/held.rs\n"))];
        let mut want = vec![list];
        if *held {
            want.push(other);
        }
        want.sort();
        assert_eq!(o.keep(t, &change), want, "{other}");
        t.take_out();
        t.commit("both", &change);
        o.held_back(other, "push", t, &want);
    }
    last.commit("the list", &[(list, NEW_LIST)]);
    o.goes("the list alone", &last);
    last.commit("code", &[("src/plain.rs", CHANGED)]);
    o.held_back("code later", "push", &last, &[list]);
}

/// Case 23: a list changed and put back, so that the merge gate would see only tests, is refused by
/// its name; also when it went out alone first and the commit that puts it back comes later.
#[test]
fn a_list_changed_and_put_back_is_refused() {
    let mut o = listed("hidden");
    let ts: Vec<(Task, Task)> = (0..LISTS.len())
        .map(|n| (o.task(&format!("a{n}")), o.task(&format!("b{n}"))))
        .collect();
    o.start();
    for (list, (a, b)) in LISTS.iter().zip(&ts) {
        a.commit("a test", &[A_TEST]);
        a.commit("the list", &[(list, NEW_LIST)]);
        a.put_back(list);
        o.held_back("in one push", "push", a, &[list]);

        b.commit("a test", &[A_TEST]);
        b.commit("the list", &[(list, NEW_LIST)]);
        o.goes("the list alone", b);
        b.put_back(list);
        o.held_back("in a later push", "push", b, &[list]);
    }
}

/// Case 25: while the hold list cannot be read (a hold file, or the trust list that stands in for
/// one), makibad approves no design, an approval it gave before lets nothing through, at the wait
/// and at the push, and the person's yes opens the hold.
#[test]
fn an_unreadable_list_leaves_the_hold_to_the_person() {
    for (name, files, list, after) in [
        ("unhold", &[HOLD, TRUST][..], HOLD.0, "src/held.rs"),
        ("untrust", &[TRUST][..], TRUST.0, "src/trusted.rs"),
    ] {
        let mut o = world(name, files);
        let ts = ["a", "b", "c"].map(|n| o.task(n));
        let [a, b, c] = &ts;
        o.start();
        // Approved by makibad while the list could be read: `a` by its kept change, `b` never kept.
        assert_eq!(
            o.keep(a, &[(after, CHANGED), ("src/plain.rs", CHANGED)]),
            [after],
            "{name}"
        );
        a.take_out();
        a.test_commit();
        o.makibad_approves(a, &["src/plain.rs"]);
        o.makibad_approves(b, &["src/plain.rs"]);
        b.commit("the change", &[("src/plain.rs", CHANGED)]);

        o.main_moves(&[(list, Some(BROKEN))]);
        o.held_back(name, "push", a, &[after, list]);
        // Only the hold judges `b` where the trust list can be read.
        if list == HOLD.0 {
            o.held_back(name, "push", b, &["src/plain.rs", list]);
        } else {
            assert_eq!(o.send("push", b), "failed", "{name}");
            assert_eq!(o.at_origin(b), None, "{name}");
        }

        // No approval of makibad's now.
        assert_eq!(
            o.keep(c, &[("src/plain.rs", CHANGED)]),
            ["src/plain.rs"],
            "{name}"
        );
        c.take_out();
        c.test_commit();
        o.round(c, &["src/plain.rs"]);
        let id = o.person_is_asked(c, "Approve the design of c?", json!({}));
        o.held_back(name, "push", c, &["src/plain.rs"]);
        o.person_says_yes(id);
        o.goes(name, c);
        for t in [a, b] {
            let q = format!("Approve the design of {}, again?", t.task);
            let id = o.person_is_asked(t, &q, json!({}));
            o.person_says_yes(id);
            o.goes(name, t);
        }
    }
}

// ---- the commit hook ------------------------------------------------------------------------------

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running; and the
/// file of its standard error.
struct Process(Child, PathBuf);

impl Process {
    /// Panics with what makibad said, once it has ended.
    fn runs(&mut self) {
        if let Some(end) = self.0.try_wait().unwrap() {
            let said = std::fs::read_to_string(&self.1).unwrap_or_default();
            panic!("makibad ended ({end}): {said}");
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl World {
    /// `makibad` as a process on this state, which writes the hooks and prepares the queued runs.
    fn process(&mut self) -> Process {
        let root = root();
        let log = self.state.join("makibad.stderr");
        let key = self.state.join("key/person.key");
        let mut child = Process(
            makibad::daemon(&self.state)
                .env("MAKIBA_STATE_DIR", &self.state)
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0")
                .env("MAKIBA_PERSON_KEY", &key)
                .env("MAKIBA_BASE", "stub")
                .env("MAKIBA_WORKERS_DIR", root.join("workers"))
                .env("MAKIBA_REPOS_DIR", root.join("repos"))
                .env("MAKIBA_DOCS_DIR", root.join("docs"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
            log,
        );
        // Its start makes the key file the one person's key.
        self.person = wait("the person's key file", || {
            child.runs();
            let k = std::fs::read_to_string(&key).unwrap_or_default();
            (!k.trim().is_empty()).then(|| k.trim().to_string())
        });
        child
    }

    /// The run of `task` once makibad has prepared its worktree, put to work as `verified` does. The
    /// test agent has no program here, so makibad takes its launch no further than its settings.
    fn prepared(&self, makibad: &mut Process, task: &str) -> Task {
        let (worktree, branch) = wait(&format!("{task} to be prepared"), || {
            makibad.runs();
            let (stage, worktree, branch): (String, String, Option<String>) = self
                .conn()
                .query_row(
                    "SELECT l.stage, l.worktree, r.branch FROM run_launch l
                     JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1
                     ORDER BY l.id DESC LIMIT 1",
                    [task],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            (!["planned", "worktree_ready"].contains(&stage.as_str()))
                .then_some((PathBuf::from(worktree), branch))
        });
        assert!(worktree.join(".git").exists(), "{task} has no worktree");
        let branch = branch.unwrap_or_else(|| format!("makiba/{task}"));
        self.verified(task, &branch, worktree)
    }
}

/// Case 11: the commit hook refuses the test commit of a lane's task while makibad's marker is
/// there, and lets it through after the yes; it names who approves, as a `design_first` task's
/// refusal still names the person alone.
#[test]
fn the_commit_hook_refuses_the_test_commit_until_the_yes() {
    let (mut o, task) = lane("lhook");
    let first = o.dispatch("first", true);
    let mut d = o.process();
    let (t, f) = (o.prepared(&mut d, &task), o.prepared(&mut d, &first));
    let try_commit = |t: &Task| -> Result<(), String> {
        write(&t.worktree, &[("tests/x.rs", Some("#[test]\nfn x() {}\n"))]);
        git(&t.worktree, &["add", "--", "tests/x.rs"]);
        let out = git_out(&t.worktree, true, &["commit", "-q", "-m", TEST_COMMIT]);
        if out.status.success() {
            return Ok(());
        }
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let marker = |t: &Task| o.state.join("git-hooks/design-wait").join(&t.task);

    let why = try_commit(&f).expect_err("a design_first task's test commit is refused");
    assert!(why.contains("wait for the person's yes"), "{why}");
    assert!(!why.contains(MAKIBAD_MAY), "{why}");

    assert_eq!(o.keep(&t, &[("src/held.rs", CHANGED)]), ["src/held.rs"]);
    t.take_out();
    wait("the marker", || marker(&t).exists().then_some(()));
    let before = git(&t.worktree, &["rev-parse", "HEAD"]);
    let why = try_commit(&t).expect_err("the held task's test commit is refused");
    assert!(
        why.contains("L-K13") && why.contains("src/held.rs"),
        "{why}"
    );
    assert!(why.contains(MAKIBAD_MAY), "{why}");
    assert!(!why.contains("wait for the person's yes"), "{why}");
    assert_eq!(git(&t.worktree, &["rev-parse", "HEAD"]), before);

    let id = o.person_is_asked(&t, "Approve the design?", json!({}));
    o.person_says_yes(id);
    wait("the marker gone", || (!marker(&t).exists()).then_some(()));
    try_commit(&t).unwrap_or_else(|why| panic!("still refused after the yes: {why}"));
    assert_ne!(git(&t.worktree, &["rev-parse", "HEAD"]), before);
}
