//! Issue 2187 (step S-27): a file the person approved with transfer passes the push by its bytes.
//!
//! The secretary's `transfer` keeps the git blob id of the bytes it holds in the entry; the
//! person's yes records it in `file_transferred` (also when the copy was already in place), and
//! the push then lets exactly those bytes through for the task, wherever the worker puts them. A
//! changed copy is refused, with words that name transfer. The card the person answers says the
//! push sends those bytes; an entry asked before the blob was kept approves nothing for the push
//! and its card does not say it does. The yes also puts a run in review back in use, as admit's
//! does (tests/admit_sends_back_2185.rs), also for a range's task, whose answer goes to the
//! secretary.
//!
//! Each test has its own run (`run_repo::create`) of a shared project repository, its own state
//! folder and tracked-files folder, as in tests/push_admitted_files_2185.rs. Files are written and
//! committed without the hook: no file tool certified them, as for a Bash write.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::tracked_files::{Check, Ledger, push_check};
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

/// The bytes of a released STL the secretary prepared: binary, with a NUL.
const STL: &[u8] = b"solid\0handed over\x01\x02\x03\xff\xfe binary facets\n";

/// The Japanese word for the push, as the Japanese card writes it.
const PUSH_JA: &str = "\u{30d7}\u{30c3}\u{30b7}\u{30e5}";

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

/// A code run of `task` in review on `makiba/<task>` made from `main`, with its launch's worktree
/// and kept folder and its tracked-files folder as prepare makes them; in a range when `range`.
fn run(task: &str, range: bool) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(state.join("secretary")).unwrap();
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
    if range {
        let project: i64 = w
            .conn()
            .query_row("SELECT id FROM projects WHERE slug = 'p'", [], |r| r.get(0))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                     brief_head, proposed_by, status, approved_by, approved_at)
                 VALUES (1, ?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         '2026-12-07T00:00:00.000Z')",
                [project],
            )
            .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = ?1", [task])
            .unwrap();
    }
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

    /// The push check of the worktree's head, judged in the run's own repository.
    fn check(&self, ledger: &Ledger) -> Check {
        push_check(
            &self.state.join("git-hooks"),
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

    /// The secretary's `push`, waited for: its status and makibad's newest notice to the
    /// secretary.
    fn push(&self) -> (String, String) {
        let before = self.count("SELECT coalesce(max(id), 0) FROM commands");
        let r = self.ask(&self.secretary, "push", json!({"task": self.task}), true);
        assert!(r.is_ok(), "push: {r:?}");
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = 'push' AND id > ?1
                       AND status != 'accepted' ORDER BY id DESC LIMIT 1",
                    [before],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            if let Some(s) = s {
                return (s, self.newest("secretary"));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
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

    fn status(&self) -> String {
        self.conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&self.task],
                |q| q.get(0),
            )
            .unwrap()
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

    /// The secretary's transfer of `bytes`, put in its folder as `name`: the entry's id.
    fn transfer(&self, name: &str, bytes: &[u8]) -> i64 {
        std::fs::write(self.state.join("secretary").join(name), bytes).unwrap();
        let r = self.ask(
            &self.secretary,
            "transfer",
            json!({"task": self.task, "file": name, "reason": "released models for the case"}),
            true,
        );
        let v = r.unwrap_or_else(|e| panic!("transfer: {e:?}"));
        v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"))
    }

    /// The person's yes to entry `id`.
    fn yes(&self, id: i64) {
        let r = self.ask(
            &self.person,
            "answer",
            json!({"id": id, "answer": "yes"}),
            false,
        );
        assert!(r.is_ok(), "the person's yes: {r:?}");
    }

    /// The question and context of entry `id`.
    fn entry(&self, id: i64) -> (String, Value) {
        let (q, c): (String, String) = self
            .conn()
            .query_row(
                "SELECT question, context_json FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        (q, serde_json::from_str(&c).unwrap())
    }

    /// The path of a file the transfer copied.
    fn copy(&self, name: &str) -> PathBuf {
        self.tree.join(".makiba-keep/transferred").join(name)
    }
}

/// The whole path: the entry keeps the blob id of the bytes it holds; before the yes those bytes
/// are refused; the yes records the blob and the push then lets those bytes through, also put by
/// Bash at another path; a changed copy is refused, with words that name transfer; another task's
/// transfer approves nothing for this one.
#[test]
fn a_transferred_file_put_elsewhere_by_bash_pushes_and_a_changed_copy_is_refused() {
    let mut r = run("x1", false);
    let id = r.transfer("case.stl", STL);
    let (_, context) = r.entry(id);
    assert_eq!(
        context["transfer"]["blob"],
        json!(blob_id(STL)),
        "{context}"
    );
    assert!(r.ledger().approved.is_empty());
    // The same bytes committed before the yes are refused.
    r.commit_file("out/case.stl", STL);
    assert!(
        matches!(r.check(&r.ledger()), Check::Content { .. }),
        "the bytes passed before the yes"
    );

    r.yes(id);
    assert_eq!(std::fs::read(r.copy("case.stl")).unwrap(), STL);
    let done = r.events("file_transferred");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["blob"], json!(blob_id(STL)), "{done:?}");
    assert_eq!(r.ledger().approved, BTreeSet::from([blob_id(STL)]));
    assert_eq!(r.check(&r.ledger()), Check::Pass);

    r.start();
    let (status, notice) = r.push();
    assert_eq!(status, "done", "{notice}");
    // The handed-over copy put by Bash at another path.
    r.sh(
        "mkdir -p docs && cp .makiba-keep/transferred/case.stl docs/copy.stl \
         && git add docs && git commit -qm copy",
    );
    let (status, notice) = r.push();
    assert_eq!(status, "done", "{notice}");

    // A copy changed by one byte is a new blob, and the refusal names transfer.
    let mut changed = STL.to_vec();
    changed[0] = b'S';
    r.commit_file("docs/copy.stl", &changed);
    let Check::Content { why, files } = r.check(&r.ledger()) else {
        panic!("the changed copy is not refused");
    };
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].blob, blob_id(&changed));
    assert!(why.contains("transfer"), "{why}");
    let (status, notice) = r.push();
    assert_eq!(status, "failed", "{notice}");
    assert!(
        notice.contains("docs/copy.stl") && notice.contains("transfer"),
        "{notice}"
    );

    // Bytes another task was handed approve nothing for this one.
    let other = b"\0bytes of another task\xff".to_vec();
    r.writer()
        .append_event(&NewEvent {
            kind: "file_transferred",
            actor: Some("makibad"),
            payload: Some(&json!({
                "task_id": "another", "pending_id": 99, "name": "o.bin",
                "size": other.len(), "sha256": "0".repeat(64), "blob": blob_id(&other),
                "to": ".makiba-keep/transferred/o.bin", "recovered": false,
            })),
            run_task_id: None,
            ..Default::default()
        })
        .unwrap();
    assert!(!r.ledger().approved.contains(&blob_id(&other)));
}

/// A yes given again over a copy already in place (a commit that failed after the write) records
/// the blob too, and the push lets it through.
#[test]
fn a_recovered_yes_records_the_blob_too() {
    let r = run("x2", false);
    let id = r.transfer("r.stl", STL);
    std::fs::create_dir_all(r.copy("r.stl").parent().unwrap()).unwrap();
    std::fs::write(r.copy("r.stl"), STL).unwrap();
    r.yes(id);
    let done = r.events("file_transferred");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["recovered"], json!(true), "{done:?}");
    assert_eq!(done[0]["blob"], json!(blob_id(STL)), "{done:?}");
    assert!(r.ledger().approved.contains(&blob_id(STL)));
}

/// An entry asked before the blob was kept (as an older makibad wrote it): its card is the
/// copy-only one and says nothing of the push, and its yes copies the file and approves nothing
/// for the push. It passes before the change too: it holds that the change keeps it so.
#[test]
fn an_entry_asked_before_the_blob_approves_nothing_and_says_so() {
    let r = run("x3", false);
    let id = r.transfer("old.stl", STL);
    r.writer()
        .conn()
        .execute(
            "UPDATE pending SET context_json = json_remove(context_json, '$.transfer.blob')
              WHERE id = ?1",
            [id],
        )
        .unwrap();
    let (question, context) = r.entry(id);
    let own = PendingContext::of(context)
        .own(id, "question", &question)
        .expect("a transfer entry has words of its own");
    assert_eq!(own["fixed"]["case"], json!("transfer"), "{own}");
    let vals = [
        ("task", "x3".to_string()),
        ("name", "old.stl".to_string()),
        ("size", STL.len().to_string()),
    ];
    for (lang, push) in [("en", "push"), ("ja", PUSH_JA)] {
        let w = Words::new(lang);
        for part in ["question", "if_yes"] {
            let text = w.fill(&format!("own.transfer.{part}"), &vals);
            assert!(!text.contains(push), "{lang} {part}: {text}");
        }
    }
    r.yes(id);
    assert_eq!(std::fs::read(r.copy("old.stl")).unwrap(), STL);
    let done = r.events("file_transferred");
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0]["blob"].is_null(), "{done:?}");
    assert!(r.ledger().approved.is_empty());
}

/// The person's yes sends the work back to the worker: a run in review is in use again, with no
/// range and for a range's belt stop, whose answer goes to the secretary.
#[test]
fn the_persons_yes_puts_a_run_in_review_back_in_use() {
    for (task, range) in [("x4", false), ("x5", true)] {
        let r = run(task, range);
        let id = r.transfer("case.stl", STL);
        let in_range: Option<i64> = r
            .conn()
            .query_row(
                "SELECT json_extract(context_json, '$.range_id') FROM pending WHERE id = ?1",
                [id],
                |q| q.get(0),
            )
            .unwrap();
        assert_eq!(in_range.is_some(), range, "range {range}");
        assert_eq!(r.status(), "review");
        r.yes(id);
        assert_eq!(r.events("file_transferred").len(), 1, "range {range}");
        assert_eq!(r.status(), "in_use", "range {range}");
    }
}

/// What the person reads says the push sends those exact bytes: the entry's own if_yes, and the
/// card's words in English and Japanese, under the case `transfer_push`.
#[test]
fn the_words_say_the_push_sends_those_bytes() {
    let r = run("x6", false);
    let id = r.transfer("case.stl", STL);
    let (question, context) = r.entry(id);
    let if_yes = context["if_yes"].as_str().unwrap();
    assert!(
        if_yes.contains("push") && if_yes.contains("exact bytes"),
        "{if_yes}"
    );
    let own = PendingContext::of(context)
        .own(id, "question", &question)
        .expect("a transfer entry has words of its own");
    assert_eq!(own["fixed"]["case"], json!("transfer_push"), "{own}");
    assert_eq!(own["fixed"]["task"], json!("x6"));
    assert_eq!(own["fixed"]["name"], json!("case.stl"));
    assert_eq!(own["fixed"]["size"], json!(STL.len()));
    let vals = [
        ("task", "x6".to_string()),
        ("name", "case.stl".to_string()),
        ("size", STL.len().to_string()),
    ];
    let mut seen = Vec::new();
    for (lang, push) in [("en", "push"), ("ja", PUSH_JA)] {
        let w = Words::new(lang);
        for part in ["question", "if_yes", "if_no", "recommend", "why"] {
            let key = format!("own.transfer_push.{part}");
            assert_ne!(w.get(&key), key, "{lang}: {key} has no words");
        }
        let yes = w.fill("own.transfer_push.if_yes", &vals);
        assert!(
            yes.contains(push) && yes.contains("x6") && yes.contains("case.stl"),
            "{lang}: {yes}"
        );
        seen.push(yes);
    }
    assert_ne!(seen[0], seen[1], "the Japanese card is not the English one");
}

/// S-27 names transfers, and this test holds it.
#[test]
fn s27_names_transfers_and_this_test() {
    let e = makiba::lines::entry(makiba::lines::S_27);
    assert!(
        e.statement.contains("bytes the person approved") && e.statement.contains("transfer"),
        "{}",
        e.statement
    );
    assert!(e.holders.contains(&makiba::lines::Holder::Test {
        file: "tests/push_transferred_files_2187.rs",
        func: None,
    }));
}
