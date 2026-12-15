//! Issue 2185 (step S-27): the push lets through files no file tool wrote only when the person
//! approved their bytes.
//!
//! When the push's check of the content leaving a run refuses (an image, a build output a project
//! keeps), it records what it refused as it judged it (`push_content_refused`: head, base, and each
//! file's path, blob id, size and first commit), tells the worker, and the secretary's notice
//! names `admit`. The secretary's `admit` puts that list to the person as one entry, which only
//! the person answers and never typed; their yes records `files_admitted`, and the push then lets
//! exactly those blob ids through for that task, at any path. A changed byte, an unrelated file,
//! or a blob admitted for another task is refused as before.
//!
//! Each test has its own run (`run_repo::create`) of a shared project repository, its own state
//! folder and tracked-files folder; makibad, the door and both push paths (`push`, `update`) run
//! in this process, as in tests/tracked_files_after_2006.rs. Files are written and committed
//! without the hook: no file tool certified them, as for a Bash write.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::tracked_files::{Check, Ledger, Refused, push_check, push_refusal};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::hooks::tracked_files::blob_id;
use makiba::pending::PendingContext;
use makiba::screen::Words;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// The bytes of a released STL: binary, with a NUL, as a build script writes them.
const STL: &[u8] = b"solid\0case\x01\x02\x03\xff\xfe binary facets\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The root of the organization's folders and the project `p`, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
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
        }
        root
    })
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Run {
    task: String,
    branch: String,
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    base: String,
    door: Door,
    secretary: String,
    person: String,
    daemon: Option<Daemon>,
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// A code run of `task` in review on `makiba/<task>` made from `main`, with its tracked-files
/// folder as prepare makes it.
fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let settings = state.join("settings");
    let gitdir = makiba::daemon::run_repo::dir(&settings, task);
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &tree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    std::fs::create_dir_all(makiba::daemon::tracked_files::dir(&hooks, task)).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            // Under the stub base an `in_use` run with no terminal is read as gone and failed at
            // makibad's first resync; a run in review is open and can be told.
            status: Some("review"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, tree.to_string_lossy()],
        )
        .unwrap();
    issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"]);
    Run {
        task: task.into(),
        branch,
        state: state.clone(),
        gitdir,
        tree,
        base,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        person,
        daemon: None,
    }
}

impl Run {
    /// A line run in the worktree as the worker's Bash runs it; no hook judges it.
    fn sh(&self, command: &str) {
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{command} failed");
    }

    /// `bytes` written at `rel` and committed, as a build script's output is.
    fn commit_file(&self, rel: &str, bytes: &[u8]) -> String {
        let p = self.tree.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        self.sh(&format!("git add {rel} && git commit -qm '{rel}'"));
        self.head()
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    fn hooks(&self) -> PathBuf {
        self.state.join("git-hooks")
    }

    /// The push check of the worktree's head, judged in the run's own repository.
    fn check(&self, ledger: &Ledger) -> Check {
        push_check(
            &self.hooks(),
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &self.head(),
            ledger,
        )
        .unwrap()
    }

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

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn ledger(&self) -> Ledger {
        Ledger::read(&self.conn(), &self.task).unwrap()
    }

    fn ask(&self, key: &str, verb: &str, args: Value, tool: bool) -> Response {
        self.door.handle(Some(key), verb, args, None, tool)
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            if self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    /// `verb` (`push` or `update`) by the secretary, waited for: its status and makibad's newest
    /// notice to the secretary.
    fn deliver(&self, verb: &str) -> (String, String) {
        let mut args = json!({"task": self.task});
        if verb == "update" {
            args["base"] = json!("main");
        }
        let before = self.count("SELECT coalesce(max(id), 0) FROM commands");
        let r = self.ask(&self.secretary, verb, args, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = ?1 AND id > ?2
                       AND status != 'accepted' ORDER BY id DESC LIMIT 1",
                    rusqlite::params![verb, before],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            if let Some(s) = s {
                return (s, self.newest("secretary"));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the {verb} of {} is not finished after {WAIT:?}", self.task);
    }

    /// makibad's newest notice to `recipient`, or "".
    fn newest(&self, recipient: &str) -> String {
        self.conn()
            .query_row(
                "SELECT coalesce(max(body), '') FROM messages WHERE id = (SELECT max(id)
                   FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                    AND recipient = ?1)",
                [recipient],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The run's status, with the recipients of makibad's notices.
    fn status(&self) -> String {
        let s: String = self
            .conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&self.task],
                |q| q.get(0),
            )
            .unwrap();
        let to: String = self
            .conn()
            .query_row(
                "SELECT coalesce(group_concat(DISTINCT recipient), '') FROM messages
                  WHERE sender = 'makibad'",
                [],
                |q| q.get(0),
            )
            .unwrap();
        format!("{s} (notices to {to})")
    }

    fn worker(&self) -> String {
        makiba::spec::worker_agent_id(&self.task)
    }

    /// The payloads of the task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                   AND json_extract(payload_json, '$.task_id') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, self.task.as_str()], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// The secretary's admit, answered: its pending entry id.
    fn admit(&self, reason: &str) -> i64 {
        let r = self.ask(
            &self.secretary,
            "admit",
            json!({"task": self.task, "reason": reason}),
            true,
        );
        let v = r.unwrap_or_else(|e| panic!("admit: {e:?}"));
        v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"))
    }
}

fn approved(blobs: &[&str]) -> Ledger {
    Ledger {
        approved: blobs.iter().map(|b| b.to_string()).collect(),
        ..Default::default()
    }
}

/// A binary file no file tool wrote is refused with the way through (`admit`), and the check
/// gives its list: path, blob id, size and first commit. The words of the refusal keep the
/// rebuild for anything else.
#[test]
fn a_bash_written_binary_is_refused_with_its_list_and_the_way_through() {
    let r = run("a1");
    let c = r.commit_file("out/case.stl", STL);
    let Check::Content { why, files } = r.check(&Ledger::default()) else {
        panic!("the binary is not refused");
    };
    assert_eq!(
        files,
        vec![Refused {
            path: "out/case.stl".into(),
            blob: blob_id(STL),
            size: STL.len() as u64,
            commit: c.clone(),
        }]
    );
    assert!(
        why.contains("out/case.stl") && why.contains(&c[..12]),
        "{why}"
    );
    assert!(why.contains("admit"), "{why}");
    assert!(
        why.contains("Write tool") && why.contains("git reset --soft"),
        "{why}"
    );
    let words = push_refusal(
        &r.hooks(),
        &r.gitdir,
        &r.task,
        &r.branch,
        &r.base,
        &r.head(),
        &Ledger::default(),
    )
    .unwrap();
    assert_eq!(words, Some(why));
}

/// The whole path through makibad: the push refuses and records the list as judged, the worker
/// is told and the secretary's notice names admit; the secretary's admit puts it to the person,
/// whose answer alone counts and never typed; their yes lets exactly those bytes through, at any
/// path; a changed byte is refused again, and a no records nothing.
#[test]
fn the_persons_yes_lets_exactly_those_bytes_through() {
    let mut r = run("a2");
    let c = r.commit_file("out/case.stl", STL);
    r.start();
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
    assert!(
        notice.contains("out/case.stl") && notice.contains("admit"),
        "{notice}"
    );
    let told = r.newest(&r.worker());
    assert!(
        told.contains("out/case.stl") && told.contains("did not push"),
        "{told:?}, the run {}",
        r.status()
    );
    let refused = r.events("push_content_refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["head"], json!(c));
    assert_eq!(refused[0]["base"], json!(r.base));
    assert_eq!(
        refused[0]["files"],
        json!([{"path": "out/case.stl", "blob": blob_id(STL), "size": STL.len(), "commit": c}])
    );

    let id = r.admit("released STL models, built by cad/build.py");
    let (status, question): (String, String) = r
        .conn()
        .query_row(
            "SELECT status, question FROM pending WHERE id = ?1",
            [id],
            |q| Ok((q.get(0)?, q.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "escalated");
    assert!(question.contains("released STL models"), "{question}");
    // A second admit while the entry waits answers that entry again.
    assert_eq!(r.admit("again"), id);
    // Nobody but the person, and never typed.
    let answer = |key: &str, args: Value| r.ask(key, "answer", args, false);
    assert!(answer(&r.secretary, json!({"id": id, "answer": "yes"})).is_err());
    assert!(answer(&r.person, json!({"id": id, "answer": "yes", "typed": true})).is_err());
    assert!(r.events("files_admitted").is_empty());
    assert!(r.ledger().approved.is_empty());
    let a = answer(&r.person, json!({"id": id, "answer": "yes"}));
    assert!(a.is_ok(), "{a:?}");
    let admitted = r.events("files_admitted");
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0]["files"], refused[0]["files"]);
    assert_eq!(admitted[0]["pending_id"], json!(id));
    assert_eq!(
        r.ledger().approved,
        BTreeSet::from([blob_id(STL)]),
        "the ledger lets the admitted blob through"
    );
    let told = r.newest(&r.worker());
    assert!(told.contains(&format!("pending entry {id}")), "{told}");

    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
    // The same bytes at another path.
    r.sh("mkdir -p docs && cp out/case.stl docs/copy.stl && git add docs && git commit -qm copy");
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
    // A changed byte is a new blob.
    let mut changed = STL.to_vec();
    changed[0] = b'S';
    r.commit_file("out/case.stl", &changed);
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("out/case.stl"), "{notice}");
    assert_eq!(r.events("push_content_refused").len(), 2);
    // A no records nothing.
    let id2 = r.admit("the changed model");
    assert_ne!(id2, id);
    assert!(answer(&r.person, json!({"id": id2, "answer": "no"})).is_ok());
    assert_eq!(r.events("files_admitted").len(), 1);
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
}

/// admit is refused when no push of the task was refused for such content.
#[test]
fn admit_with_nothing_refused_asks_nothing() {
    let r = run("a3");
    let a = r.ask(
        &r.secretary,
        "admit",
        json!({"task": r.task, "reason": "why"}),
        true,
    );
    assert!(a.is_err(), "{a:?}");
    assert_eq!(r.count("SELECT count(*) FROM pending"), 0);
}

/// A merge whose inputs are admitted is granted git's own merge of them: the merged blob passes
/// without being admitted itself, and not while one input is unapproved.
#[test]
fn a_merge_of_admitted_inputs_is_granted_its_allowance() {
    let r = run("a4");
    r.commit_file("m.txt", b"1\n2\n3\n4\n5\n");
    let p0 = blob_id(b"1\n2\n3\n4\n5\n");
    r.sh("git checkout -q -b side");
    r.commit_file("m.txt", b"one\n2\n3\n4\n5\n");
    let a = blob_id(b"one\n2\n3\n4\n5\n");
    r.sh(&format!("git checkout -q {}", r.branch));
    r.commit_file("m.txt", b"1\n2\n3\n4\nfive\n");
    let b = blob_id(b"1\n2\n3\n4\nfive\n");
    r.sh("git merge -q --no-edit side");
    let merged = blob_id(&std::fs::read(r.tree.join("m.txt")).unwrap());
    assert_eq!(
        std::fs::read(r.tree.join("m.txt")).unwrap(),
        b"one\n2\n3\n4\nfive\n"
    );
    assert!(![&p0, &a, &b].contains(&&merged));
    assert_eq!(r.check(&approved(&[&p0, &a, &b])), Check::Pass);
    let Check::Content { files, .. } = r.check(&approved(&[&p0, &b])) else {
        panic!("an unapproved input is let through");
    };
    let blobs: BTreeSet<&str> = files.iter().map(|f| f.blob.as_str()).collect();
    assert!(
        blobs.contains(a.as_str()) && blobs.contains(merged.as_str()),
        "{files:?}"
    );
}

/// An unrelated binary with no approval is refused as before, and a blob admitted for another
/// task does not pass for this one.
#[test]
fn an_unrelated_binary_and_another_tasks_admission_are_refused() {
    let r = run("a5");
    r.commit_file("img/shot.png", b"\x89PNG\r\n\x1a\n not admitted");
    let other = b"\x89PNG\r\n\x1a\n admitted elsewhere";
    r.commit_file("img/other.png", other);
    r.writer()
        .append_event(&NewEvent {
            kind: "files_admitted",
            actor: Some("makibad"),
            payload: Some(&json!({
                "task_id": "someone-else", "pending_id": 1, "refusal": 1, "head": "x",
                "files": [{"path": "img/other.png", "blob": blob_id(other), "size": 1,
                           "commit": "x"}],
            })),
            ..Default::default()
        })
        .unwrap();
    let ledger = r.ledger();
    assert!(ledger.approved.is_empty(), "{:?}", ledger.approved);
    let Check::Content { files, .. } = r.check(&ledger) else {
        panic!("the binaries are let through");
    };
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["img/shot.png", "img/other.png"]);
}

/// The person's card, in English and in Japanese: the question names the count and the task, and
/// every file and the secretary's reason stay in view under it.
#[test]
fn the_card_shows_every_file_and_the_reason_in_both_languages() {
    let files = json!([
        {"path": "cad/out/case_top.stl", "blob": "a".repeat(40), "size": 1234,
         "commit": "c".repeat(40)},
        {"path": "cad/out/preview.png", "blob": "b".repeat(40), "size": 56, "commit": "d".repeat(40)},
    ]);
    let context = json!({
        "by": "makibad", "stop_line": "admit", "to": "person", "owner": true,
        "admit": {"task": "t9", "refusal": 7, "head": "e".repeat(40), "files": files,
                  "reason": "released models from cad/case.scad"},
    });
    let own = PendingContext::of(context)
        .own(3, "question", "asked")
        .expect("an admit entry has words of its own");
    assert_eq!(own["fixed"]["case"], json!("admit"));
    assert_eq!(own["fixed"]["task"], json!("t9"));
    assert_eq!(own["fixed"]["n"], json!(2));
    let shown: Vec<String> = serde_json::from_value(own["shown"].clone()).unwrap();
    assert_eq!(shown.len(), 3, "{shown:?}");
    assert!(
        shown[0].contains("cad/out/case_top.stl")
            && shown[0].contains("1234")
            && shown[0].contains(&"a".repeat(12))
            && shown[0].contains(&"c".repeat(12)),
        "{shown:?}"
    );
    assert!(
        shown[1].contains("cad/out/preview.png") && shown[1].contains("56"),
        "{shown:?}"
    );
    assert!(
        shown[2].contains("released models from cad/case.scad"),
        "{shown:?}"
    );
    let vals = [("n", "2".to_string()), ("task", "t9".to_string())];
    let mut seen = Vec::new();
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let q = w.fill("own.admit.question", &vals);
        assert!(q.contains('2') && q.contains("t9"), "{lang}: {q}");
        for part in ["question", "if_yes", "if_no", "recommend", "why"] {
            let key = format!("own.admit.{part}");
            assert_ne!(w.get(&key), key, "{lang}: {key} has no words");
        }
        seen.push(q);
    }
    assert_ne!(seen[0], seen[1], "the Japanese card is not the English one");
}

/// The push and the update both record the refusal as judged; the worker is told; and with the
/// worker held, the secretary's notice says it could not be told and carries the refusal.
#[test]
fn push_and_update_record_and_tell_and_a_held_worker_is_named() {
    let mut r = run("a6");
    // The branch is at origin first (an update fetches it): a commit with no content to judge.
    r.sh("git commit -q --allow-empty -m empty");
    r.start();
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
    let c = r.commit_file("out/case.stl", STL);
    for verb in ["push", "update"] {
        let (status, notice) = r.deliver(verb);
        assert_eq!(status, "failed", "{verb}: {notice}");
        assert!(notice.contains("admit"), "{verb}: {notice}");
        let told = r.newest(&r.worker());
        assert!(told.contains("out/case.stl"), "{verb}: {told}");
    }
    let refused = r.events("push_content_refused");
    assert_eq!(refused.len(), 2, "{refused:?}");
    for e in &refused {
        assert_eq!(e["head"], json!(c));
        assert_eq!(e["base"], json!(r.base));
    }
    // The worker held after auto mode refused its step: it cannot be told.
    r.writer()
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'held',
                     '{\"stop_line\": \"auto_mode\"}', 'escalated')",
            [&r.task],
        )
        .unwrap();
    let before = r.count("SELECT count(*) FROM messages");
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("could not be told"), "{notice}");
    assert!(notice.contains("out/case.stl"), "{notice}");
    let to_worker: i64 = r
        .conn()
        .query_row(
            "SELECT count(*) FROM messages WHERE id > ?1 AND recipient = ?2",
            rusqlite::params![before, r.worker()],
            |q| q.get(0),
        )
        .unwrap();
    assert_eq!(to_worker, 0);
}

/// S-27 is held by this test too.
#[test]
fn s27_names_this_test() {
    let e = makiba::lines::entry(makiba::lines::S_27);
    assert!(
        e.statement.contains("bytes the person approved"),
        "{}",
        e.statement
    );
    assert!(e.holders.contains(&makiba::lines::Holder::Test {
        file: "tests/push_admitted_files_2185.rs",
        func: None,
    }));
}
