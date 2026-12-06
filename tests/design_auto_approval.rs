//! Issue 1422: makibad approves a design itself when its design review passed and its files touch
//! no trust boundary (docs/design/design-auto-approval.md).
//!
//! At `pending escalate` of a design entry, makibad answers it `yes` itself (answered by
//! `makibad`, with the review it rests on in `approved_on` and a `design_approved` event) when the
//! task's newest design round passed with no blocker and no major, its note lists the design's
//! files in the strict form `Files:` then `- <path>` lines, and none of those files touches a trust
//! boundary: under `.github/` or `.claude/`, `.mcp.json`, an existing test, or an entry of the
//! project's `.github/trust-paths` at the round's base. Anything else is escalated as before. The
//! push of a task whose one design approval is makibad's judges the branch's real changes by the
//! same rule, and refuses one that touches a trust boundary.
//!
//! The door runs in this process on a `state.db` of each test, with the keys of the secretary and
//! the person; a design round is the `commands` row the review verb writes for it, written by SQL
//! (no reader runs here). The push tests run `makibad` in this process on the stand-in base, as
//! `tests/design_first_push.rs` does: the project `p` is a git repository whose `main` is pushed to
//! a local bare `origin`, no network. Project `p`'s base holds `.github/trust-paths` naming
//! `src/guard.rs` and an existing test `tests/old.rs`; project `q`'s base holds no trust list.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// A design note whose file list is `files`, in the strict form.
fn note(files: &[&str]) -> String {
    let mut n = String::from(
        "The design of the task: what it changes and why, at enough length to be a design.\n\nFiles:\n",
    );
    for f in files {
        n.push_str(&format!("- {f}\n"));
    }
    n.push_str("\nThe end of the design.\n");
    n
}

fn git_out(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A project's repository under `repos/<name>` with `files` on `main`, pushed to a bare origin.
fn project(root: &Path, name: &str, files: &[(&str, &str)]) {
    let repo = root.join("repos").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (path, text) in files {
        let p = repo.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        git(&repo, &["add", path]);
    }
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
}

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        project(
            &root,
            "p",
            &[
                ("file.txt", "first\n"),
                ("src/guard.rs", "// a guard\n"),
                ("src/plain.rs", "// plain\n"),
                ("tests/old.rs", "#[test]\nfn old() {}\n"),
                (
                    ".github/trust-paths",
                    "# the trust list\n\nsrc/guard.rs\nsrc/hooks/\n",
                ),
            ],
        );
        project(&root, "q", &[("file.txt", "first\n")]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// The id of `main` in project `name`'s repository: the base of every design round.
fn base_of(name: &str) -> String {
    git(&root().join("repos").join(name), &["rev-parse", "main"])
}

/// The commit `refs/heads/<branch>` names at project `p`'s origin, if it exists there.
fn at_origin(branch: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(root().join("origin-p.git"))
        .args([
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// The organization of one test: its `state.db`, door and keys.
struct Org {
    state: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// How a task is dispatched.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    OneOff,
    Range,
    DesignFirst,
}

/// A review round's findings, or none read.
type Findings = Option<(i64, i64, i64)>;

fn org(name: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        door,
        secretary,
        person,
        daemon: None,
    }
}

impl Org {
    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// A door call as the secretary's tool.
    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// A door call with the person's key, as `makiba` in the person's shell.
    fn person(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    /// A code run of `task` in `project`, dispatched by the secretary; a range task is put into
    /// an active range approved by the person (by SQL, as the belt's approval leaves it).
    fn dispatch(&self, task: &str, project: &str, kind: Kind) {
        let mut args = json!({
            "kind": "code",
            "task_id": task,
            "title": format!("the task {task}"),
            "brief": "write the design first",
            "project": project,
            "branch": format!("makiba/{task}"),
        });
        if kind == Kind::DesignFirst {
            args["design_first"] = json!(true);
        }
        let r = self.secretary("dispatch", args);
        assert!(r.is_ok(), "dispatch: {r:?}");
        if kind == Kind::Range {
            let w = self.writer();
            w.conn()
                .execute(
                    "INSERT INTO ranges (project_id, at_once, budget_tasks, brief_head,
                       proposed_by, approved_by, approved_at, status)
                     SELECT project_id, 1, 5, 'head', 'secretary', 'person',
                       strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'active'
                     FROM runs WHERE task_id = ?1",
                    [task],
                )
                .unwrap();
            let range = w.conn().last_insert_rowid();
            w.conn()
                .execute(
                    "UPDATE runs SET range_id = ?1 WHERE task_id = ?2",
                    params![range, task],
                )
                .unwrap();
        }
    }

    /// A design round of `task` as the review verb records it: its `commands` row.
    fn round(&self, task: &str, base: &str, verdict: &str, findings: Findings, note: &str) -> i64 {
        let mut result = json!({
            "verdict": verdict, "kind": "design", "reader": "codex", "round": 1, "allowed": 1,
            "base": base, "head": base, "text": "the answer",
        });
        if let Some((b, ma, mi)) = findings {
            result["findings"] = json!({"blocker": b, "major": ma, "minor": mi});
        }
        let w = self.writer();
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES (?1, 'review', ?2, 'done', ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    format!("w-{task}"),
                    json!({"kind": "design", "note": note}).to_string(),
                    json!({"ok": true, "result": result}).to_string()
                ],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    /// The design question of `task` added by the secretary with `extra` arguments; its id.
    fn add(&self, task: &str, question: &str, extra: Value) -> i64 {
        let mut args = json!({
            "action": "add",
            "task": task,
            "question": question,
            "background": "the design is written and reviewed once",
            "if_yes": "the worker makes the test commit",
            "if_no": "the worker changes the design",
            "recommend": "yes",
            "why": "the review found nothing left",
            "stop_kind": "design",
            "recommend_answer": "yes",
        });
        if let (Value::Object(a), Value::Object(e)) = (&mut args, extra) {
            a.extend(e);
        }
        let r = self.secretary("pending", args).unwrap();
        r["id"].as_i64().unwrap()
    }

    /// The design question of `task` added and escalated; its id and the answer of `escalate`.
    fn escalate(&self, task: &str, question: &str, extra: Value) -> (i64, Value) {
        let id = self.add(task, question, extra);
        let r = self.secretary("pending", json!({"action": "escalate", "id": id}));
        (id, r.unwrap_or_else(|e| panic!("escalate {id}: {e:?}")))
    }

    /// The entry's status, answer and who answered it.
    fn entry(&self, id: i64) -> (String, Option<String>, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answer, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn context(&self, id: i64) -> Value {
        let c: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&c).unwrap()
    }

    /// The payloads of the events of `kind` that name pending entry `id`.
    fn events(&self, kind: &str, id: i64) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|p| p["pending_id"] == json!(id))
            .collect()
    }

    /// Asserts the entry `id` was escalated as before, not approved by makibad; `range`: its task
    /// is a range task, so the stop is recorded.
    fn assert_escalated(&self, case: &str, id: i64, answer: &Value, range: bool) {
        assert_eq!(answer["status"], json!("escalated"), "{case}: {answer}");
        assert_eq!(self.entry(id), ("escalated".into(), None, None), "{case}");
        assert!(self.events("design_approved", id).is_empty(), "{case}");
        assert_eq!(
            self.events("belt_stopped", id).len(),
            usize::from(range),
            "{case}: belt_stopped"
        );
    }

    /// Asserts the entry `id` was approved by makibad on the round `command` with `files`.
    fn assert_approved(&self, id: i64, answer: &Value, command: i64, files: &[&str]) {
        assert_eq!(answer["status"], json!("answered"), "{answer}");
        assert_eq!(answer["answered_by"], json!("makibad"), "{answer}");
        assert_eq!(answer["approved_on"]["review_command"], json!(command));
        assert_eq!(
            self.entry(id),
            (
                "answered".into(),
                Some("yes".into()),
                Some("makibad".into())
            )
        );
        let on = &self.context(id)["approved_on"];
        assert_eq!(on["review_command"], json!(command), "{on}");
        assert_eq!(on["files"], json!(files), "{on}");
        assert_eq!(on["reader"], json!("codex"), "{on}");
        let ev = self.events("design_approved", id);
        assert_eq!(ev.len(), 1, "design_approved: {ev:?}");
        assert_eq!(ev[0]["review_command"], json!(command));
        assert_eq!(ev[0]["files"], json!(files));
        assert!(self.events("belt_stopped", id).is_empty(), "belt_stopped");
    }
}

/// 1. A passed round with no blocker or major, whose note lists plain files and a new test: the
///    design entry is answered yes by makibad on that round, with `design_approved`, and no stop;
///    for a range task and for a one-off task. The same range task's entry with a major in its
///    round is stopped, so the stop's absence is not vacuous.
#[test]
fn a_passed_design_on_plain_files_is_approved_by_makibad() {
    let o = org("approve");
    let base = base_of("p");
    let files = ["src/plain.rs", "tests/new.rs", "src/new/"];
    for (task, kind) in [("a1", Kind::Range), ("a2", Kind::OneOff)] {
        o.dispatch(task, "p", kind);
        let command = o.round(task, &base, "passed", Some((0, 0, 2)), &note(&files));
        let (id, answer) = o.escalate(task, &format!("Approve the design of {task}?"), json!({}));
        o.assert_approved(id, &answer, command, &files);
    }
    o.dispatch("a3", "p", Kind::Range);
    o.round("a3", &base, "passed", Some((0, 1, 0)), &note(&files));
    let (id, answer) = o.escalate("a3", "Approve the design of a3?", json!({}));
    o.assert_escalated("a3 major", id, &answer, true);
}

/// 2. Every case the Issue keeps for the person is escalated as before.
#[test]
fn a_design_that_does_not_pass_or_touches_a_trust_boundary_goes_to_the_person() {
    let o = org("person");
    let p = base_of("p");
    let q = base_of("q");
    let plain = note(&["src/plain.rs"]);
    // (case, project, base, verdict, findings, note, kind, extra arguments of the add)
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Findings,
        String,
        Kind,
        Value,
    );
    let none = json!({});
    let cases: Vec<Case> = vec![
        (
            "major",
            "p",
            &p,
            "passed",
            Some((0, 1, 0)),
            plain.clone(),
            Kind::Range,
            none.clone(),
        ),
        (
            "blocker",
            "p",
            &p,
            "passed",
            Some((1, 0, 0)),
            plain.clone(),
            Kind::Range,
            none.clone(),
        ),
        (
            "not established",
            "p",
            &p,
            "not-established",
            Some((0, 0, 0)),
            plain.clone(),
            Kind::Range,
            none.clone(),
        ),
        (
            "no findings",
            "p",
            &p,
            "passed",
            None,
            plain.clone(),
            Kind::Range,
            none.clone(),
        ),
        (
            "no Files line",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            "A design that names src/plain.rs in its prose only, at length.".into(),
            Kind::Range,
            none.clone(),
        ),
        (
            "two Files lines",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            format!("{plain}\nFiles:\n- src/other.rs\n"),
            Kind::Range,
            none.clone(),
        ),
        (
            "a space in a path",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/plain.rs", "src/a b.rs"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a line not of the form",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/plain.rs"]).replace("\n\nThe end", "\n* src/other.rs\n\nThe end"),
            Kind::Range,
            none.clone(),
        ),
        (
            "a dot-dot path",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/plain.rs", "src/../src/guard.rs"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a listed trust path",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/plain.rs", "src/guard.rs"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a path under a listed folder",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/hooks/x.rs"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a folder holding a trust path",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["src/"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "an existing test",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&["tests/old.rs"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a path under .github",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&[".github/x"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a path under .claude",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&[".claude/settings.json"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "the mcp file",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            note(&[".mcp.json"]),
            Kind::Range,
            none.clone(),
        ),
        (
            "a base without a trust list",
            "q",
            &q,
            "passed",
            Some((0, 0, 0)),
            plain.clone(),
            Kind::Range,
            none.clone(),
        ),
        (
            "design first",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            plain.clone(),
            Kind::DesignFirst,
            none.clone(),
        ),
        (
            "owner",
            "p",
            &p,
            "passed",
            Some((0, 0, 0)),
            plain.clone(),
            Kind::Range,
            json!({"owner": true}),
        ),
    ];
    for (n, (case, project, base, verdict, findings, text, kind, extra)) in
        cases.into_iter().enumerate()
    {
        let task = format!("n{n}");
        o.dispatch(&task, project, kind);
        o.round(&task, base, verdict, findings, &text);
        let (id, answer) = o.escalate(&task, &format!("Approve the design of {task}?"), extra);
        o.assert_escalated(case, id, &answer, kind == Kind::Range);
    }

    // No design round at all.
    o.dispatch("n-none", "p", Kind::Range);
    let (id, answer) = o.escalate("n-none", "Approve the design of n-none?", json!({}));
    o.assert_escalated("no round", id, &answer, true);

    // An entry naming existing tests it edits (the path on the question's first line).
    o.dispatch("n-edits", "p", Kind::Range);
    o.round("n-edits", &p, "passed", Some((0, 0, 0)), &plain);
    let (id, answer) = o.escalate(
        "n-edits",
        "Approve the design of n-edits, which edits tests/old.rs",
        json!({"edits_tests": ["tests/old.rs"]}),
    );
    o.assert_escalated("edits_tests", id, &answer, true);

    // A second design entry of a task makibad approved already.
    o.dispatch("n-again", "p", Kind::Range);
    let command = o.round("n-again", &p, "passed", Some((0, 0, 0)), &plain);
    let (id, answer) = o.escalate("n-again", "Approve the design of n-again?", json!({}));
    o.assert_approved(id, &answer, command, &["src/plain.rs"]);
    o.round("n-again", &p, "passed", Some((0, 0, 0)), &plain);
    let (id, answer) = o.escalate("n-again", "Approve the new design of n-again?", json!({}));
    o.assert_escalated("a second design", id, &answer, true);
}

// ---- the push --------------------------------------------------------------------------------

/// A code run of `task` in project `p`, dispatched by the secretary, made `in_use` with its launch
/// `verified`, its worktree on `makiba/<task>` made from `main`; the organization started.
struct Run {
    org: Org,
    task: String,
    branch: String,
    worktree: PathBuf,
}

fn run(task: &str) -> Run {
    let org = org(&format!("push-{task}"));
    org.dispatch(task, "p", Kind::OneOff);
    let branch = format!("makiba/{task}");
    let w = org.writer();
    let worktree: String = w
        .conn()
        .query_row(
            "SELECT l.worktree FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .unwrap();
    let worktree = PathBuf::from(worktree);
    let gitdir = makiba::daemon::run_repo::dir(&org.state.join("settings"), task);
    makiba::daemon::run_repo::create(
        &root().join("repos/p"),
        &gitdir,
        &worktree,
        &branch,
        "main",
        &org.state.join("git-hooks"),
    )
    .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("in_use"),
        branch: Some(&branch),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'verified'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [task],
        )
        .unwrap();
    Run {
        org,
        task: task.into(),
        branch,
        worktree,
    }
}

impl Run {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.org.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.org.daemon = Some((stop, d));
        // The first `Resync` handled, so the door's writes cannot race makibad's start writes.
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let up: rusqlite::Result<i64> = Connection::open_with_flags(
                self.org.state.join("state.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get(0),
                )
            });
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    /// The design approved by makibad on a round listing `src/plain.rs`.
    fn approved_by_makibad(&self) -> i64 {
        let command = self.org.round(
            &self.task,
            &base_of("p"),
            "passed",
            Some((0, 0, 0)),
            &note(&["src/plain.rs"]),
        );
        let q = format!("Approve the design of {}?", self.task);
        let (id, answer) = self.org.escalate(&self.task, &q, json!({}));
        self.org
            .assert_approved(id, &answer, command, &["src/plain.rs"]);
        id
    }

    /// A commit in the worktree writing `text` into each of `names`; its id.
    fn commit(&self, names: &[&str], text: &str) -> String {
        for name in names {
            let path = self.worktree.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            git(&self.worktree, &["add", name]);
        }
        git(&self.worktree, &["commit", "-q", "-m", "a change"]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// `verb` (`push` or `update`) by the secretary's tool; how `makibad` finished it.
    fn send(&self, verb: &str) -> String {
        let args = if verb == "push" {
            json!({"task": self.task})
        } else {
            json!({"task": self.task, "base": "main"})
        };
        let r = self.org.secretary(verb, args);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = ?1
                   AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .org
                .conn()
                .query_row(sql, [verb, &self.task], |r| r.get(0))
                .optional()
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the {verb} of {} is not finished after {WAIT:?}", self.task);
    }

    /// The newest notice `makibad` sent the secretary about this run: what a push or an update
    /// that failed says.
    fn refusal(&self) -> String {
        self.org
            .conn()
            .query_row(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id DESC LIMIT 1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// 3. A branch of a task approved by makibad goes when it changes only plain files, and is
///    refused, with nothing sent, once it changes a trust path; the question asked again goes to
///    the person, and the person's yes lets the push go.
#[test]
fn the_push_holds_a_makibad_approval_to_files_off_the_trust_boundary() {
    let mut r = run("p1");
    r.start();
    r.approved_by_makibad();
    let plain = r.commit(&["src/plain.rs"], "// changed\n");
    assert_eq!(r.send("push"), "done");
    assert_eq!(at_origin(&r.branch), Some(plain.clone()));

    r.commit(&["src/guard.rs"], "// weakened\n");
    assert_eq!(r.send("push"), "failed");
    assert_eq!(
        at_origin(&r.branch),
        Some(plain),
        "the trust change reached origin"
    );
    let why = r.refusal();
    assert!(why.contains("src/guard.rs"), "{why}");
    assert!(why.contains("nothing was pushed"), "{why}");

    let (id, answer) = r.org.escalate(
        &r.task,
        &format!("Approve the design of {} with src/guard.rs?", r.task),
        json!({}),
    );
    r.org.assert_escalated("asked again", id, &answer, false);
    let a = r.org.person("answer", json!({"id": id, "answer": "yes"}));
    assert!(a.is_ok(), "the person's answer: {a:?}");
    assert_eq!(r.send("push"), "done");
}

/// 3b. A rename of a trust path to a plain one is refused, naming the path it left.
#[test]
fn a_renamed_trust_path_is_refused_at_the_push() {
    let mut r = run("p2");
    r.start();
    r.approved_by_makibad();
    git(&r.worktree, &["mv", "src/guard.rs", "src/moved.rs"]);
    git(&r.worktree, &["commit", "-q", "-m", "move"]);
    assert_eq!(r.send("push"), "failed");
    assert_eq!(at_origin(&r.branch), None);
    let why = r.refusal();
    assert!(why.contains("src/guard.rs"), "{why}");
}

/// 3c. An edit of an existing test is refused at the push.
#[test]
fn an_edited_existing_test_is_refused_at_the_push() {
    let mut r = run("p3");
    r.start();
    r.approved_by_makibad();
    r.commit(&["tests/old.rs"], "#[test]\nfn old() { assert!(true) }\n");
    assert_eq!(r.send("push"), "failed");
    assert_eq!(at_origin(&r.branch), None);
    let why = r.refusal();
    assert!(why.contains("tests/old.rs"), "{why}");
}

/// 4. `update` of a task approved by makibad whose branch changes a trust path: refused, nothing
///    sent.
#[test]
fn the_update_holds_a_makibad_approval_too() {
    let mut r = run("p4");
    r.start();
    r.approved_by_makibad();
    let plain = r.commit(&["src/plain.rs"], "// changed\n");
    assert_eq!(r.send("push"), "done");
    r.commit(&["src/hooks/new.rs"], "// a hook\n");
    assert_eq!(r.send("update"), "failed");
    assert_eq!(
        at_origin(&r.branch),
        Some(plain),
        "the trust change reached origin"
    );
    let why = r.refusal();
    assert!(why.contains("src/hooks/new.rs"), "{why}");
}

/// 5. A task whose design the person approved is not judged by the check.
#[test]
fn a_design_the_person_approved_is_not_held() {
    let mut r = run("p5");
    r.start();
    let id = r.org.add(&r.task, "Approve the design of p5?", json!({}));
    let e = r
        .org
        .secretary("pending", json!({"action": "escalate", "id": id}));
    assert_eq!(e.unwrap()["status"], json!("escalated"));
    let a = r.org.person("answer", json!({"id": id, "answer": "yes"}));
    assert!(a.is_ok(), "the person's answer: {a:?}");
    let head = r.commit(&["src/guard.rs"], "// changed by the approved design\n");
    assert_eq!(r.send("push"), "done");
    assert_eq!(at_origin(&r.branch), Some(head));
}
