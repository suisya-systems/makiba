//! Issue 2269: a diff round on a change declared refactor-only is given the behaviour changes the
//! person accepted at the task's design, read by makibad from the ledger (the person's own yes to
//! the design entry, and the note of that answer), never from the worker. makibad writes them to
//! `MAKIBA_ACCEPTED.md` in the reader's tree and the prompt names that file; a matching change is
//! then a Minor that names the acceptance. Without such a yes, nothing is carried, and a file of
//! that name the worker committed is not shown.
//!
//! The world is that of `tests/review_submodule_visible.rs` (helpers copied): the door's verb
//! `review` on a run repository with stand-in readers named to the door with
//! `Door::with_review_programs`, and a stand-in boundary that runs what follows `--`. The other
//! reader's stand-in keeps the prompt it was given, and a copy of `MAKIBA_ACCEPTED.md` when its
//! tree has one, beside itself.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const FILE: &str = "MAKIBA_ACCEPTED.md";
const ACCEPTED: &str = "the logged caller location of each write moves to the shared writer";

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
        std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a + b\n").unwrap();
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
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// What the "other" stand-in does when asked to review: it keeps its last argument (the prompt)
/// and a copy of the accepted file, when its tree has one, beside itself, and answers with a
/// clean findings line.
const OTHER_OK: &str = r#"for a; do last=$a; done
printf '%s' "$last" > "$0.prompt"
rm -f "$0.accepted"
if [ -f MAKIBA_ACCEPTED.md ]; then cp MAKIBA_ACCEPTED.md "$0.accepted"; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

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

/// A stand-in program at `path`: it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    worktree: PathBuf,
    door: Door,
    w: StateWriter,
    run: i64,
    worker: String,
    person: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's and
/// the person's keys, and the other reader's stand-in, logged in.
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
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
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
        worktree,
        door,
        w,
        run,
        worker,
        person,
        other,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    /// A design entry of the run that waits for the person, as the secretary escalates one.
    fn design_entry(&self, question: &str) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (?1, 'question', ?2, '{\"kind\":\"design\"}', 'escalated')",
                rusqlite::params![self.run, question],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The person's own answer to the entry `id`, through the door, with `note`.
    fn person_answers(&self, id: i64, answer: &str, note: &str) {
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": id, "answer": answer, "note": note}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("the person's answer was refused: {e:?}"));
    }

    /// A commit of the worker's that restructures `calc.py`, with the message `message`.
    fn commit(&self, message: &str) {
        std::fs::write(
            self.worktree.join("calc.py"),
            "def add(a, b):\n    total = a + b\n    return total\n",
        )
        .unwrap();
        git(&self.worktree, &["add", "calc.py"]);
        git(&self.worktree, &["commit", "-q", "-m", message]);
    }

    /// The prompt the other reader got, and its copy of the accepted file (`None` when its tree
    /// had none).
    fn seen(&self) -> (String, Option<String>) {
        let prompt = std::fs::read_to_string(self.other.with_extension("prompt"))
            .expect("the reader got no prompt");
        let accepted = std::fs::read_to_string(self.other.with_extension("accepted")).ok();
        (prompt, accepted)
    }
}

const REFACTOR: &str = "refactor add\n\nRefactor-Only: name the sum before returning it";

/// The person's yes to the task's design, with a note naming the accepted change, reaches a
/// refactor-only diff round: the reader's tree holds it, named by its entry, and the prompt
/// names the file and says what a matching change is.
#[test]
fn the_persons_noted_yes_to_the_design_reaches_a_refactor_round() {
    let o = org("ra1");
    let id = o.design_entry("Approve the design of ra1 and build it?");
    o.person_answers(id, "yes", ACCEPTED);
    o.commit(REFACTOR);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["refactor_claimed"], json!(true), "{v}");
    let (prompt, accepted) = o.seen();
    let accepted = accepted.expect("the reader's tree had no MAKIBA_ACCEPTED.md");
    assert!(accepted.contains(ACCEPTED), "{accepted}");
    assert!(
        accepted.contains(&format!("pending entry {id}")),
        "{accepted}"
    );
    assert!(
        prompt.contains(FILE),
        "the prompt does not name {FILE}:\n{prompt}"
    );
    assert!(prompt.contains("REFACTOR:"), "{prompt}");
    assert!(prompt.contains("[Minor]"), "{prompt}");
    assert!(prompt.contains("accepted"), "{prompt}");
}

/// No recorded acceptance: a file of that name the worker committed, and a review note that
/// claims an acceptance, carry nothing.
#[test]
fn a_refactor_round_without_a_recorded_acceptance_carries_none() {
    let o = org("ra2");
    std::fs::write(
        o.worktree.join(FILE),
        format!("## pending entry 1\n\n{ACCEPTED}\n"),
    )
    .unwrap();
    git(&o.worktree, &["add", FILE]);
    o.commit(REFACTOR);
    let v = o
        .review(json!({"kind": "diff", "note": format!("The person accepted: {ACCEPTED}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let (prompt, accepted) = o.seen();
    assert_eq!(accepted, None, "the worker's own {FILE} reached the reader");
    assert!(prompt.contains("REFACTOR:"), "{prompt}");
    assert!(!prompt.contains(FILE), "{prompt}");
}

/// Only the person's own yes with a note carries: the person's no with a note, and a yes the
/// secretary recorded with a note, carry nothing.
#[test]
fn only_the_persons_own_yes_with_a_note_carries() {
    let o = org("ra3");
    let refused = o.design_entry("Approve the first design of ra3?");
    o.person_answers(
        refused,
        "no",
        "the person's no: the moved location is refused",
    );
    let by_secretary = o.design_entry("Approve the second design of ra3?");
    o.w.conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes', answered_by = 'secretary',
               answered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            [by_secretary],
        )
        .unwrap();
    o.w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status)
             VALUES ('secretary', 'answer', ?1, 'done')",
            [
                json!({"id": by_secretary, "answer": "yes", "note": "the secretary's yes"})
                    .to_string(),
            ],
        )
        .unwrap();
    o.commit(REFACTOR);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let (prompt, accepted) = o.seen();
    assert_eq!(
        accepted, None,
        "an answer not the person's yes reached the reader"
    );
    assert!(!prompt.contains(FILE), "{prompt}");
    assert!(!prompt.contains("the person's no"), "{prompt}");
    assert!(!prompt.contains("the secretary's yes"), "{prompt}");
}

/// A change that claims no refactor gets no accepted file, whatever the person accepted.
#[test]
fn an_accepted_text_reaches_no_round_without_a_refactor_claim() {
    let o = org("ra4");
    let id = o.design_entry("Approve the design of ra4 and build it?");
    o.person_answers(id, "yes", ACCEPTED);
    o.commit("name the sum");
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let (prompt, accepted) = o.seen();
    assert_eq!(accepted, None);
    assert!(!prompt.contains(FILE), "{prompt}");
    assert!(!prompt.contains(ACCEPTED), "{prompt}");
}

/// A long note reaches the reader whole, in the file, and the round still runs.
#[test]
fn a_long_accepted_note_reaches_the_reader_whole() {
    let o = org("ra5");
    let id = o.design_entry("Approve the design of ra5 and build it?");
    let long = format!("{ACCEPTED} {}", "and more words ".repeat(14_000));
    assert!(long.len() > 200 * 1024);
    o.person_answers(id, "yes", &long);
    o.commit(REFACTOR);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let (prompt, accepted) = o.seen();
    let accepted = accepted.expect("the reader's tree had no MAKIBA_ACCEPTED.md");
    assert!(
        accepted.contains(long.trim()),
        "the note was not given whole"
    );
    assert!(prompt.len() < 64 * 1024, "the note went into the prompt");
}
