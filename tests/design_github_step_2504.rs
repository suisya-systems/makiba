//! Issue 2504: a design that lists an edit under `.github/` beside the task's code is refused
//! before the person is asked.
//!
//! A task's branch may change `.github/` neither in its test commit nor after it (the commit-msg
//! hook, the acceptance checker and the merge gate refuse it), so a design whose `Files:` list a
//! path under `.github/` beside a path that needs a test placed first (the push's own rule) cannot
//! be built as approved. The secretary's `pending escalate` of such a design, and a hold for the
//! person on it, are refused, with a hint that such a step lands first on main as its own change.
//! A design of `.github/` paths beside only documents, tests or manifests (that change of its own,
//! with no test commit) still goes to the person.
//!
//! The door runs in this process on a `state.db` of each test, as in
//! `tests/design_entry_words_2429.rs`; a design round is the `commands` row the review verb
//! writes, written by SQL (no reader runs here).

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

const CI: &str = ".github/workflows/ci.yml";
const HINT: &str = "lands first on main as its own change";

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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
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

/// The root of the organization's folders, made once per process, with project `p`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos").join("p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (path, text) in [
            ("src/plain.rs", "// plain\n"),
            (CI, "name: ci\n"),
            ("docs/a.md", "# a\n"),
            (".github/trust-paths", "# the trust list\n\nsrc/guard.rs\n"),
        ] {
            let p = repo.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            git(&repo, &["add", path]);
        }
        git(&repo, &["commit", "-q", "-m", "first"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

fn base() -> String {
    git(&root().join("repos").join("p"), &["rev-parse", "main"])
}

/// The organization of one test: its `state.db`, door and the secretary's key.
struct Org {
    state: PathBuf,
    door: Door,
    secretary: String,
}

fn org(name: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        door,
        secretary,
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// A one-off code run of `task` in project `p`, dispatched by the secretary, with a passed
    /// design round (no blocker, no major) on the design listing `files`, at the project's base.
    fn task(&self, task: &str, files: &[&str]) {
        let r = self.secretary(
            "dispatch",
            json!({
                "kind": "code", "task_id": task, "title": format!("the task {task}"),
                "brief": "write the design first", "project": "p",
                "branch": format!("makiba/{task}"),
            }),
        );
        assert!(r.is_ok(), "dispatch: {r:?}");
        let result = json!({
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 3,
            "base": base(), "head": base(), "text": "the answer",
            "findings": {"blocker": 0, "major": 0, "minor": 0},
        });
        StateWriter::open(&self.state.join("state.db"))
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES (?1, 'review', ?2, 'done', ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    format!("w-{task}"),
                    json!({"kind": "design", "note": note(files)}).to_string(),
                    json!({"ok": true, "result": result}).to_string()
                ],
            )
            .unwrap();
    }

    /// The secretary's escalate of a new design question of `task`: its id and the answer.
    fn escalate(&self, task: &str) -> (i64, Response) {
        let r = self
            .secretary(
                "pending",
                json!({
                    "action": "add", "task": task,
                    "question": format!("Approve the design of {task}?"),
                    "background": "the design is written and reviewed",
                    "if_yes": "the worker makes the test commit",
                    "if_no": "the worker changes the design",
                    "recommend": "yes", "why": "the review found nothing left",
                    "stop_kind": "design", "recommend_answer": "yes",
                }),
            )
            .unwrap();
        let id = r["id"].as_i64().unwrap();
        (
            id,
            self.secretary("pending", json!({"action": "escalate", "id": id})),
        )
    }

    fn status(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn count(&self, sql: &str, task: &str) -> i64 {
        self.conn().query_row(sql, [task], |r| r.get(0)).unwrap()
    }

    fn approvals(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'design_approved'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The refusal of `r`, which must be one: its message and hint.
fn refused(case: &str, r: &Response) -> (String, String) {
    match r {
        Err(DoorError { message, hint, .. }) => (message.clone(), hint.clone()),
        Ok(v) => panic!("{case}: not refused: {v}"),
    }
}

/// 1. A design listing the task's code and a `.github/workflows/ci.yml` edit is refused at the
///    secretary's escalate, before its question is written for the person: the refusal names the
///    `.github/` path and says the step lands first on main as its own change; the entry stays
///    open and makibad approves nothing.
#[test]
fn a_design_with_a_github_step_beside_code_is_not_put_forward() {
    let o = org("refused");
    o.task("g1", &["src/plain.rs", CI]);
    let (id, r) = o.escalate("g1");
    let (message, hint) = refused("ci.yml beside code", &r);
    assert!(message.contains(CI), "{message}");
    assert!(message.contains("src/plain.rs"), "{message}");
    assert!(hint.contains(HINT), "{hint}");
    assert_eq!(o.status(id), "open");
    assert_eq!(o.approvals(), 0);
}

/// 2. The same design without the `.github/` edit goes on: makibad approves it itself, as its file
///    touches no trust boundary.
#[test]
fn the_same_design_without_the_github_step_goes_on() {
    let o = org("plain");
    o.task("g2", &["src/plain.rs"]);
    let (id, r) = o.escalate("g2");
    let r = r.unwrap_or_else(|e| panic!("without ci.yml: {e:?}"));
    assert_eq!(r["answered_by"], json!("makibad"), "{r}");
    assert_eq!(o.status(id), "answered");
}

/// 3. A `.github/` step beside only documents, its own change with no test commit, still goes to
///    the person.
#[test]
fn a_github_step_of_its_own_still_reaches_the_person() {
    let o = org("own");
    o.task("g3", &[CI, "docs/a.md"]);
    let (id, r) = o.escalate("g3");
    let r = r.unwrap_or_else(|e| panic!("ci.yml beside a document: {e:?}"));
    assert_eq!(r["status"], json!("escalated"), "{r}");
    assert_eq!(o.status(id), "escalated");
}

/// 4. A hold for the person whose question is such a design is refused the same way, and nothing
///    of it is recorded.
#[test]
fn a_hold_for_the_person_on_such_a_design_is_refused() {
    let o = org("hold");
    o.task("g4", &["src/plain.rs", CI]);
    let r = o.secretary(
        "merge",
        json!({"action": "hold", "task": "g4", "for_person": true,
               "reason": "Approve the design of g4?",
               "background": "the design is written and reviewed",
               "if_yes": "the worker makes the test commit",
               "if_no": "the worker changes the design",
               "recommend": "yes", "why": "the review found nothing left",
               "stop_kind": "design", "recommend_answer": "yes"}),
    );
    let (message, hint) = refused("hold", &r);
    assert!(message.contains(CI), "{message}");
    assert!(hint.contains(HINT), "{hint}");
    let pending = "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id
                   WHERE r.task_id = ?1";
    assert_eq!(o.count(pending, "g4"), 0);
    let held = "SELECT count(*) FROM events WHERE kind = 'merge_held'
                AND json_extract(payload_json, '$.task_id') = ?1";
    assert_eq!(o.count(held, "g4"), 0);
}

/// 5. Beside `.github/workflows/ci.yml`, a folder of tests or documents or a test file is no
///    code: the design goes to the person. A folder that may hold other files (`test/`) or code
///    (`src/`) is: the refusal names it.
#[test]
fn listed_folders_count_as_code_unless_all_they_hold_is_exempt() {
    let o = org("folders");
    for (n, other) in ["tests/", "docs/", "test/a.test.js"]
        .into_iter()
        .enumerate()
    {
        let task = format!("f{n}");
        o.task(&task, &[CI, other]);
        let (id, r) = o.escalate(&task);
        let r = r.unwrap_or_else(|e| panic!("{other}: {e:?}"));
        assert_eq!(r["status"], json!("escalated"), "{other}: {r}");
        assert_eq!(o.status(id), "escalated", "{other}");
    }
    for (n, other) in ["test/", "src/"].into_iter().enumerate() {
        let task = format!("c{n}");
        o.task(&task, &[CI, other]);
        let (id, r) = o.escalate(&task);
        let (message, hint) = refused(other, &r);
        assert!(
            message.contains(&format!("beside {other},")),
            "{other}: {message}"
        );
        assert!(hint.contains(HINT), "{other}: {hint}");
        assert_eq!(o.status(id), "open", "{other}");
    }
}
