//! Issue 1758: a design whose existing test files are all everyday, with a design review that
//! passed with no blocker and no major, said `SAME-CHECKS: yes` and found no new word the person
//! reads (`PERSON-WORDS: none`), is approved by makibad itself; a design that lists a trust-path
//! test or a helper, or whose review said `SAME-CHECKS: no` or found a word, is put to the person
//! as before. The push of a task so approved lets the edits of exactly those everyday tests go.
//!
//! The door runs in this process on a `state.db` of each test, with the secretary's key. Most
//! design rounds are the `commands` row the review verb writes (written by SQL, as
//! tests/design_auto_approval.rs does); the rounds that show what the reader is asked run
//! through the door with stand-in readers (the shape of tests/design_rounds_1651.rs), no model.
//! The push tests run `makibad` in this process on the stand-in base; the project `p` is a git
//! repository whose `main` is pushed to a local bare `origin`, no network. Its base holds
//! `.github/trust-paths` naming `src/guard.rs` and `tests/guarded.rs`, the everyday test
//! `tests/old.rs`, the helpers `tests/common/mod.rs` and `tests/fixtures/data.json`, and
//! `src/unit.rs` with a unit test.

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
        "The design of the task: what it changes and why, at enough length to be a design. It \
         edits the tests it lists only by adding cases; every case that ran before still runs.\n\n\
         Files:\n",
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

/// The unit test `src/unit.rs` holds at the base.
const UNIT: &str = "pub fn f() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";

/// The root of the organization's folders, made once per process, with project `p`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let files: &[(&str, &str)] = &[
            ("file.txt", "first\n"),
            ("src/guard.rs", "// a guard\n"),
            ("src/plain.rs", "// plain\n"),
            ("src/unit.rs", UNIT),
            ("tests/old.rs", "#[test]\nfn old() {}\n"),
            ("tests/guarded.rs", "#[test]\nfn guarded() {}\n"),
            ("tests/common/mod.rs", "pub fn help() {}\n"),
            ("tests/fixtures/data.json", "{}\n"),
            (
                ".github/trust-paths",
                "# the trust list\n\nsrc/guard.rs\ntests/guarded.rs\n",
            ),
        ];
        for (path, text) in files {
            let p = repo.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            git(&repo, &["add", path]);
        }
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin-p.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// The id of `main` in project `p`'s repository: the base of every design round.
fn base() -> String {
    git(&root().join("repos/p"), &["rev-parse", "main"])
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

/// What a design round's reader answered, as the review verb records it.
struct Round {
    findings: (i64, i64, i64),
    /// `result.same_checks`, absent when `None`.
    same: Option<bool>,
    /// `result.adds_words`, absent when `None`.
    words: Option<bool>,
}

/// A clean round whose reader said `SAME-CHECKS: yes` and `PERSON-WORDS: none`.
const YES: Round = Round {
    findings: (0, 0, 0),
    same: Some(true),
    words: Some(false),
};

fn org(name: &str) -> Org {
    org_with(name, |d| d)
}

fn org_with(name: &str, door: impl FnOnce(Door) -> Door) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = door(Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    ));
    Org {
        state,
        door,
        secretary,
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

    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// A code run of `task` in project `p`, dispatched by the secretary.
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

    /// A design round of `task` as the review verb records it: its `commands` row.
    fn round(&self, task: &str, round: &Round, note: &str) -> i64 {
        let (b, ma, mi) = round.findings;
        let base = base();
        let mut result = json!({
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 3,
            "base": base, "head": base, "text": "the answer",
            "findings": {"blocker": b, "major": ma, "minor": mi},
        });
        if let Some(s) = round.same {
            result["same_checks"] = json!(s);
        }
        if let Some(w) = round.words {
            result["adds_words"] = json!(w);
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

    /// The design question of `task`, naming `edits` in `edits_tests` when not empty, added and
    /// escalated by the secretary; its id and the answer of `escalate`.
    fn escalate(&self, task: &str, edits: &[&str]) -> (i64, Value) {
        let mut question = format!("Approve the design of {task}");
        if !edits.is_empty() {
            question.push_str(&format!(", which edits {} ", edits.join(", ")));
        }
        question.push_str("as reviewed?");
        let mut args = json!({
            "action": "add",
            "task": task,
            "question": question,
            "background": "the design is written and reviewed",
            "if_yes": "the worker makes the test commit",
            "if_no": "the worker changes the design",
            "recommend": "yes",
            "why": "the review found nothing left",
            "stop_kind": "design",
            "recommend_answer": "yes",
        });
        if !edits.is_empty() {
            args["edits_tests"] = json!(edits);
        }
        let id = self.secretary("pending", args).unwrap()["id"]
            .as_i64()
            .unwrap();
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

    /// The `design_approved` events that name pending entry `id`.
    fn approvals(&self, id: i64) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = 'design_approved' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str::<Value>(&p.unwrap()).unwrap())
            .filter(|p| p["pending_id"] == json!(id))
            .collect()
    }

    /// Asserts the entry `id` went to the person as before, not approved by makibad.
    fn assert_escalated(&self, case: &str, id: i64, answer: &Value) {
        assert_eq!(answer["status"], json!("escalated"), "{case}: {answer}");
        assert_eq!(self.entry(id), ("escalated".into(), None, None), "{case}");
        assert!(self.approvals(id).is_empty(), "{case}");
    }

    /// Asserts the entry `id` was approved by makibad on the round `command`, covering `tests`.
    fn assert_approved(&self, case: &str, id: i64, answer: &Value, command: i64, tests: &[&str]) {
        assert_eq!(answer["status"], json!("answered"), "{case}: {answer}");
        assert_eq!(answer["answered_by"], json!("makibad"), "{case}: {answer}");
        assert_eq!(
            self.entry(id),
            (
                "answered".into(),
                Some("yes".into()),
                Some("makibad".into())
            ),
            "{case}"
        );
        let on = &self.context(id)["approved_on"];
        assert_eq!(on["review_command"], json!(command), "{case}: {on}");
        assert_eq!(on["same_checks"], json!(true), "{case}: {on}");
        assert_eq!(on["adds_words"], json!(false), "{case}: {on}");
        assert_eq!(on["everyday_tests"], json!(tests), "{case}: {on}");
        assert_eq!(self.approvals(id).len(), 1, "{case}: design_approved");
    }
}

/// 1. A design listing an everyday test it edits, named in `edits_tests`, whose clean round said
///    SAME-CHECKS yes and no new word: approved by makibad, on that round, covering that test.
///    The same for a source file whose unit tests the design edits.
#[test]
fn a_design_editing_only_everyday_tests_with_same_checks_is_approved_by_makibad() {
    let o = org("approved");
    o.dispatch("a1");
    let command = o.round("a1", &YES, &note(&["src/plain.rs", "tests/old.rs"]));
    let (id, answer) = o.escalate("a1", &["tests/old.rs"]);
    o.assert_approved("tests/old.rs", id, &answer, command, &["tests/old.rs"]);

    o.dispatch("a2");
    let command = o.round("a2", &YES, &note(&["src/unit.rs"]));
    let (id, answer) = o.escalate("a2", &["src/unit.rs"]);
    o.assert_approved("src/unit.rs", id, &answer, command, &["src/unit.rs"]);

    // Listed without `edits_tests`, the everyday test is judged the same way.
    o.dispatch("a3");
    let command = o.round("a3", &YES, &note(&["tests/old.rs"]));
    let (id, answer) = o.escalate("a3", &[]);
    o.assert_approved("no edits_tests", id, &answer, command, &["tests/old.rs"]);
}

/// 2. What stays the person's: each of these designs is escalated as before.
#[test]
fn a_trust_path_a_helper_a_no_or_a_word_goes_to_the_person() {
    let o = org("asked");
    let cases: Vec<(&str, Round, Vec<&str>, Vec<&str>)> = vec![
        (
            "SAME-CHECKS no",
            Round {
                same: Some(false),
                ..YES
            },
            vec!["tests/old.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "no SAME-CHECKS line",
            Round {
                same: None,
                words: None,
                ..YES
            },
            vec!["tests/old.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "a word added",
            Round {
                words: Some(true),
                ..YES
            },
            vec!["tests/old.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "a major",
            Round {
                findings: (0, 1, 0),
                ..YES
            },
            vec!["tests/old.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "a trust-path test",
            YES,
            vec!["tests/guarded.rs"],
            vec!["tests/guarded.rs"],
        ),
        (
            "a trust-path test beside an everyday one",
            YES,
            vec!["tests/old.rs", "tests/guarded.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "a helper under tests/common/",
            YES,
            vec!["tests/common/mod.rs"],
            vec![],
        ),
        (
            "a helper outside tests/common/",
            YES,
            vec!["tests/fixtures/data.json"],
            vec![],
        ),
        (
            "edits_tests the note does not list",
            YES,
            vec!["src/plain.rs"],
            vec!["tests/old.rs"],
        ),
        (
            "unit tests with SAME-CHECKS no",
            Round {
                same: Some(false),
                ..YES
            },
            vec!["src/unit.rs"],
            vec!["src/unit.rs"],
        ),
        (
            "unit tests with a word added",
            Round {
                words: Some(true),
                ..YES
            },
            vec!["src/unit.rs"],
            vec!["src/unit.rs"],
        ),
    ];
    for (i, (case, round, files, edits)) in cases.iter().enumerate() {
        let task = format!("n{i}");
        o.dispatch(&task);
        o.round(&task, round, &note(files));
        let (id, answer) = o.escalate(&task, edits);
        o.assert_escalated(case, id, &answer);
    }
}

// ---- the push --------------------------------------------------------------------------------

/// A code run of `task` in project `p`, dispatched, `in_use` with its launch `verified`, its
/// worktree on `makiba/<task>` made from `main`, and `makibad` started.
struct Run {
    org: Org,
    task: String,
    branch: String,
    worktree: PathBuf,
}

fn run(task: &str) -> Run {
    let org = org(&format!("push-{task}"));
    org.dispatch(task);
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
    let mut r = Run {
        org,
        task: task.into(),
        branch,
        worktree,
    };
    r.start();
    r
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
            let up: rusqlite::Result<i64> = self.org.conn().query_row(
                "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                [],
                |r| r.get(0),
            );
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    /// The design approved by makibad on a clean round listing `files`; `tests`, what the
    /// approval covers.
    fn approved_by_makibad(&self, files: &[&str], edits: &[&str], tests: &[&str]) {
        let command = self.org.round(&self.task, &YES, &note(files));
        let (id, answer) = self.org.escalate(&self.task, edits);
        self.org
            .assert_approved("the push's design", id, &answer, command, tests);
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

    /// The push by the secretary's tool; how `makibad` finished it.
    fn push(&self) -> String {
        let r = self.org.secretary("push", json!({"task": self.task}));
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .org
                .conn()
                .query_row(sql, [&self.task], |r| r.get(0))
                .optional()
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// The newest notice `makibad` sent the secretary about this run.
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

/// 3. The push of a task makibad approved on an everyday test lets that test's edit go, and
///    still refuses a trust-path test and a helper, with nothing sent.
#[test]
fn the_push_lets_the_approved_everyday_test_go_and_nothing_else() {
    let r = run("p1");
    r.approved_by_makibad(
        &["src/plain.rs", "tests/old.rs"],
        &["tests/old.rs"],
        &["tests/old.rs"],
    );
    r.commit(&["src/plain.rs"], "// changed\n");
    let edited = r.commit(
        &["tests/old.rs"],
        "#[test]\nfn old() {}\n#[test]\nfn new() {}\n",
    );
    assert_eq!(r.push(), "done", "{}", r.refusal());
    assert_eq!(at_origin(&r.branch), Some(edited.clone()));

    r.commit(&["tests/guarded.rs"], "#[test]\nfn guarded() {}\n// more\n");
    assert_eq!(r.push(), "failed");
    assert_eq!(at_origin(&r.branch), Some(edited.clone()));
    let why = r.refusal();
    assert!(why.contains("tests/guarded.rs"), "{why}");
    assert!(why.contains("nothing was pushed"), "{why}");
}

/// 3b. A helper the approval does not cover is refused at the push.
#[test]
fn the_push_refuses_a_helper_beside_the_approved_test() {
    let r = run("p2");
    r.approved_by_makibad(&["tests/old.rs"], &["tests/old.rs"], &["tests/old.rs"]);
    r.commit(
        &["tests/old.rs"],
        "#[test]\nfn old() {}\n#[test]\nfn new() {}\n",
    );
    r.commit(&["tests/fixtures/data.json"], "{\"more\": 1}\n");
    assert_eq!(r.push(), "failed");
    assert_eq!(at_origin(&r.branch), None);
    let why = r.refusal();
    assert!(why.contains("tests/fixtures/data.json"), "{why}");
}

/// 3c. A design approved on plain files only covers no test: an edit of the everyday test is
///     refused at the push, as before.
#[test]
fn an_approval_on_plain_files_still_refuses_an_edited_test() {
    let r = run("p3");
    let command = r.org.round(&r.task, &YES, &note(&["src/plain.rs"]));
    let (id, answer) = r.org.escalate(&r.task, &[]);
    assert_eq!(answer["answered_by"], json!("makibad"), "{answer}");
    assert_eq!(
        r.org.context(id)["approved_on"]["review_command"],
        json!(command)
    );
    r.commit(
        &["tests/old.rs"],
        "#[test]\nfn old() {}\n#[test]\nfn new() {}\n",
    );
    assert_eq!(r.push(), "failed");
    assert_eq!(at_origin(&r.branch), None);
    let why = r.refusal();
    assert!(why.contains("tests/old.rs"), "{why}");
}

// ---- what the design reader is asked -----------------------------------------------------------

/// A stand-in boundary (Issue 262) that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// The "other" stand-in: it records its arguments (one per line, then `--`) in `<path>.args`,
/// answers `login status` as logged in, and else reads the design note and answers with the
/// final message kept in `<path>.reply`.
const OTHER: &str = r#"#!/bin/sh
printf '%s\n' "$@" -- >> "$0.args"
if [ "$1" = login ]; then exit 0; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
cat "$0.reply"
"#;

/// The "same" stand-in: never logged in to, never called for a review here.
const SAME: &str = "#!/bin/sh\nexit 1\n";

/// A worker of `task` whose design rounds run through the door with the stand-in readers.
struct Reader {
    org: Org,
    worker: String,
    other: PathBuf,
}

fn reader(task: &str) -> Reader {
    let root = root();
    let bin = root.join(format!("state-read-{task}/bin"));
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    common::exe::write(&other, OTHER);
    common::exe::write(&same, SAME);
    let state = root.join(format!("state-read-{task}"));
    let boundary = pass_through(&state);
    let (o, s) = (other.clone(), same.clone());
    let org = org_with(&format!("read-{task}"), move |d| {
        d.with_review_programs(o, s).with_review_boundary(boundary)
    });
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&org.state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &org.state.join("git-hooks"),
    )
    .unwrap();
    let w = org.writer();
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
            params![run, spawn, worktree.to_string_lossy()],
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
    Reader { org, worker, other }
}

impl Reader {
    /// A design round on a note listing `files`, the reader's final message being `said`; the
    /// answer and the prompt the reader was given.
    fn design(&self, files: &[&str], said: &str) -> (Value, String) {
        let reply = json!({"type": "item.completed",
                           "item": {"type": "agent_message", "text": said}});
        std::fs::write(self.other.with_extension("reply"), format!("{reply}\n")).unwrap();
        let _ = std::fs::remove_file(self.other.with_extension("args"));
        let r = self
            .org
            .door
            .handle(
                Some(&self.worker),
                "review",
                json!({"kind": "design", "note": note(files)}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("review: {e:?}"));
        let args = std::fs::read_to_string(self.other.with_extension("args")).unwrap_or_default();
        (r, args)
    }
}

/// 4. A design round whose note lists an existing test asks the reader for SAME-CHECKS and
///    PERSON-WORDS, names the test, and records both verdicts; one whose note lists no test asks
///    neither and records neither.
#[test]
fn the_design_reader_is_asked_for_same_checks_and_words() {
    let r = reader("r1");
    let (a, prompt) = r.design(
        &["src/plain.rs", "tests/old.rs"],
        "SAME-CHECKS: yes\nPERSON-WORDS: none\nFINDINGS: blocker=0 major=0 minor=0",
    );
    assert_eq!(a["verdict"], json!("passed"), "{a}");
    assert!(prompt.contains("SAME-CHECKS"), "{prompt}");
    assert!(prompt.contains("PERSON-WORDS"), "{prompt}");
    assert!(prompt.contains("tests/old.rs"), "{prompt}");
    assert_eq!(a["same_checks"], json!(true), "{a}");
    assert_eq!(a["adds_words"], json!(false), "{a}");

    let (a, _) = r.design(
        &["tests/old.rs"],
        "SAME-CHECKS: yes\nPERSON-WORDS: added - a new notice\nFINDINGS: blocker=0 major=0 minor=0",
    );
    assert_eq!(a["same_checks"], json!(true), "{a}");
    assert_eq!(a["adds_words"], json!(true), "{a}");

    let (a, _) = r.design(
        &["src/unit.rs"],
        "SAME-CHECKS: no - a case is removed\nPERSON-WORDS: none\nFINDINGS: blocker=0 major=0 minor=0",
    );
    assert_eq!(a["same_checks"], json!(false), "{a}");
    assert_eq!(a["adds_words"], json!(false), "{a}");
}

#[test]
fn a_design_listing_no_test_asks_neither_verdict() {
    let r = reader("r2");
    let (a, prompt) = r.design(
        &["src/plain.rs"],
        "SAME-CHECKS: yes\nPERSON-WORDS: none\nFINDINGS: blocker=0 major=0 minor=0",
    );
    assert_eq!(a["verdict"], json!("passed"), "{a}");
    assert!(!prompt.contains("SAME-CHECKS"), "{prompt}");
    assert!(!prompt.contains("PERSON-WORDS"), "{prompt}");
    assert!(a.get("same_checks").is_none(), "{a}");
    assert!(a.get("adds_words").is_none(), "{a}");
}
