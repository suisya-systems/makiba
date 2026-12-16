//! Issue 2259: a test kept where its own language keeps it (`pkg/calc_test.go`,
//! `src/calc.test.ts`, `src/__tests__/calc.js`) is an existing test to design approval. A design
//! whose round passed and whose `Files:` name such a test the base holds goes to the person; it
//! is not approved by makibad. The control: a design naming only a new one is approved by
//! makibad. The push of a task whose design makibad approved refuses a branch that edits such a
//! test, and lets one that only adds one through (`design_approval::push_refusal`).
//!
//! The door runs in this process on a `state.db` of each test, with the keys of the secretary and
//! the person; a design round is the `commands` row the review verb writes for it, written by SQL
//! (no reader runs here). Helpers copied from `tests/design_auto_approval.rs`. Project `p`'s base
//! holds `.github/trust-paths` naming `src/guard.rs`, and the three native tests.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::design_approval;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, OnceLock};

/// The native tests project `p`'s base holds.
const NATIVE: &[&str] = &[
    "pkg/calc_test.go",
    "src/calc.test.ts",
    "src/__tests__/calc.js",
];

/// The trust list of project `p` and of the push's repository.
const TRUST: &str = "# the trust list\n\nsrc/guard.rs\n";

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
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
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

/// Write each file under `dir` and add it.
fn write_all(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        git(dir, &["add", path]);
    }
}

/// The files of project `p`'s base, and of the push's repository.
fn base_files() -> Vec<(&'static str, &'static str)> {
    let mut files = vec![
        ("file.txt", "first\n"),
        ("src/guard.rs", "// a guard\n"),
        ("src/plain.rs", "// plain\n"),
        (".github/trust-paths", TRUST),
    ];
    files.extend(NATIVE.iter().map(|p| (*p, "test('add', () => {});\n")));
    files
}

/// A project's repository under `repos/<name>` with `files` on `main`, pushed to a bare origin.
fn project(root: &Path, name: &str, files: &[(&str, &str)]) {
    let repo = root.join("repos").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    write_all(&repo, files);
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
        project(&root, "p", &base_files());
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

/// The organization of one test: its `state.db`, door and keys.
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
    issue_key(&w, Role::Person, "person", None, None).unwrap();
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

    /// A one-off code run of `task` in project `p`, dispatched by the secretary.
    fn dispatch(&self, task: &str) {
        let r = self.secretary(
            "dispatch",
            json!({
                "kind": "code",
                "task_id": task,
                "title": format!("the task {task}"),
                "brief": "write the design first",
                "project": "p",
                "branch": format!("makiba/{task}"),
            }),
        );
        assert!(r.is_ok(), "dispatch: {r:?}");
    }

    /// A passed design round of `task` with no blocker and no major, as the review verb records
    /// it: its `commands` row.
    fn round(&self, task: &str, base: &str, note: &str) -> i64 {
        let result = json!({
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 1,
            "base": base, "head": base, "text": "the answer",
            "findings": {"blocker": 0, "major": 0, "minor": 0},
        });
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

    /// The design question of `task` added by the secretary and escalated; its id and the answer
    /// of `escalate`.
    fn escalate(&self, task: &str) -> (i64, Value) {
        let r = self
            .secretary(
                "pending",
                json!({
                    "action": "add",
                    "task": task,
                    "question": format!("Approve the design of {task}?"),
                    "background": "the design is written and reviewed once",
                    "if_yes": "the worker makes the test commit",
                    "if_no": "the worker changes the design",
                    "recommend": "yes",
                    "why": "the review found nothing left",
                    "stop_kind": "design",
                    "recommend_answer": "yes",
                }),
            )
            .unwrap();
        let id = r["id"].as_i64().unwrap();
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

    /// How many `design_approved` events name pending entry `id`.
    fn approvals(&self, id: i64) -> usize {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'design_approved'")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|p| p["pending_id"] == json!(id))
            .count()
    }
}

/// 1. A passed design naming an existing native test goes to the person, for each of the three
///    kinds.
#[test]
fn a_design_naming_an_existing_native_test_goes_to_the_person() {
    let o = org("person");
    let base = base_of("p");
    for (i, test) in NATIVE.iter().enumerate() {
        let task = format!("n{i}");
        o.dispatch(&task);
        o.round(&task, &base, &note(&["src/plain.rs", test]));
        let (id, answer) = o.escalate(&task);
        assert_eq!(answer["status"], json!("escalated"), "{test}: {answer}");
        assert_eq!(o.entry(id), ("escalated".into(), None, None), "{test}");
        assert_eq!(o.approvals(id), 0, "{test}");
    }
}

/// 2. The control: a passed design naming only a new native test is approved by makibad.
#[test]
fn a_design_naming_a_new_native_test_is_approved_by_makibad() {
    let o = org("approve");
    let base = base_of("p");
    o.dispatch("a1");
    o.round("a1", &base, &note(&["src/plain.rs", "pkg/new_test.go"]));
    let (id, answer) = o.escalate("a1");
    assert_eq!(answer["status"], json!("answered"), "{answer}");
    assert_eq!(answer["answered_by"], json!("makibad"), "{answer}");
    assert_eq!(
        o.entry(id),
        (
            "answered".into(),
            Some("yes".into()),
            Some("makibad".into())
        )
    );
    assert_eq!(o.approvals(id), 1);
}

/// 3. The push of a makibad-approved design refuses a branch that edits an existing native test,
///    naming it, and lets one that only adds one through.
#[test]
fn the_push_refuses_an_edited_native_test() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write_all(repo, &base_files());
    git(repo, &["commit", "-q", "-m", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);

    git(repo, &["checkout", "-q", "-b", "edit", &base]);
    write_all(
        repo,
        &[("pkg/calc_test.go", "test('add', () => { skip });\n")],
    );
    git(repo, &["commit", "-q", "-m", "edit"]);
    let edit = git(repo, &["rev-parse", "HEAD"]);
    let refusal = design_approval::push_refusal(repo, &base, &edit, &[]);
    assert!(
        refusal
            .as_deref()
            .is_some_and(|r| r.contains("pkg/calc_test.go")),
        "{refusal:?}"
    );

    git(repo, &["checkout", "-q", "-b", "add", &base]);
    write_all(repo, &[("pkg/new_test.go", "test('new', () => {});\n")]);
    git(repo, &["commit", "-q", "-m", "add"]);
    let add = git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        design_approval::push_refusal(repo, &base, &add, &[]),
        None,
        "an added native test"
    );
}
