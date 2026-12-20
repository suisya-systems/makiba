//! Issue 2402, the review's findings on stale entries: under `repository_mode` `limits` the
//! person's yes lets go only the head its own entry showed.
//!
//! - A head that a job tried after the waiting one withdraws the waiting entry, also when that job
//!   is refused before the gate (here by the private-string scan).
//! - A yes to an entry whose head is no longer the branch's sends nothing else: the push it queues
//!   again finds the newer head and waits for the person again.
//!
//! The world is that of tests/push_limits_gate_2402.rs, with no acceptance check named and no pull
//! request to open. `makibad` runs in this process; a case waits on a record.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings;
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// A `gh` that answers nothing: no case here reaches GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2; exit 1\n";

/// The stand-in e-mail the private-string scan knows.
const EMAIL: &str = "person@example.com";

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
            "-c",
            "init.defaultBranch=main",
        ])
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

fn commit_in(dir: &Path, msg: &str, file: &str) -> String {
    std::fs::write(dir.join(file), msg).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` under `limits`, its worktree on `makiba/<name>`.
struct Org {
    name: String,
    branch: String,
    origin: PathBuf,
    clone: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    daemon: Option<Daemon>,
    commits: u32,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", "file.txt");
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let o = Org {
        name: name.into(),
        branch,
        origin,
        clone,
        state,
        worktree,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        person,
        daemon: None,
        commits: 0,
    };
    let args = json!({"action": "set", "key": "repository_mode", "value": "limits",
                      "project": o.name});
    o.door
        .handle(Some(&o.person), "config", args, None, false)
        .unwrap();
    o
}

impl Org {
    fn commit(&mut self, msg: &str) -> String {
        self.commits += 1;
        commit_in(&self.worktree, msg, &format!("file{}.txt", self.commits))
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    /// The secretary's push; waits for its end and returns its status.
    fn push(&self) -> String {
        self.secretary("push", json!({"task": self.name}))
    }

    /// The secretary's `verb`; waits for its end and returns its status.
    fn secretary(&self, verb: &str, args: Value) -> String {
        let r = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = format!(
            "SELECT status FROM commands WHERE verb = '{verb}' AND actor != 'makibad'
             ORDER BY id DESC LIMIT 1"
        );
        wait(&format!("the secretary's {verb}"), || {
            self.text(&sql).is_some_and(|s| s != "accepted")
        });
        self.text(&sql).unwrap()
    }

    fn yes(&self, id: i64) -> Result<Value, String> {
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": id, "answer": "yes"}),
                None,
                false,
            )
            .map_err(|e| format!("{e:?}"))
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
    }

    /// The entries of line `push_gate`: (id, status, head), in order.
    fn gate_entries(&self) -> Vec<(i64, String, String)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT id, status, json_extract(context_json, '$.push_gate.head') FROM pending
                 WHERE json_valid(context_json)
                   AND json_extract(context_json, '$.stop_line') = 'push_gate' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The one open or escalated entry, which names `head`: its id.
    fn waits_for(&self, head: &str) -> i64 {
        let open: Vec<_> = self
            .gate_entries()
            .into_iter()
            .filter(|(_, s, _)| s == "escalated" || s == "open")
            .collect();
        assert_eq!(open.len(), 1, "one entry waits: {open:?}");
        assert_eq!(open[0].2, head, "{open:?}");
        open[0].0
    }

    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/{}", self.branch);
        let refs = git(
            root(),
            &[
                "ls-remote",
                "--heads",
                &self.origin.to_string_lossy(),
                &full,
            ],
        );
        refs.split_whitespace().next().map(str::to_string)
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_newer_head_refused_before_the_gate_withdraws_the_waiting_entry() {
    let mut o = org("stale");
    let a = o.commit("First");
    o.start();
    assert_eq!(o.push(), "rejected");
    let first = o.waits_for(&a);
    // The next head carries a private string: its push is refused before the gate.
    o.commit(&format!("Mail {EMAIL}"));
    let known = private_strings::derive(None, None, Some(EMAIL.into()), None);
    private_strings::write(&o.state.join("git-hooks"), &known).unwrap();
    assert_eq!(o.push(), "failed");
    let entries = o.gate_entries();
    assert_eq!(
        entries.len(),
        1,
        "no entry for the refused head: {entries:?}"
    );
    assert_eq!(entries[0].1, "withdrawn", "{entries:?}");
    assert!(
        o.yes(first).is_err(),
        "a yes to the withdrawn entry is refused"
    );
    assert_eq!(o.at_origin(), None);
}

#[test]
fn a_push_of_the_merged_head_keeps_the_waiting_merge() {
    let mut o = org("keepmerge");
    let a = o.commit("First");
    // The branch is at origin at `a` already.
    git(
        &o.worktree,
        &[
            "push",
            "-q",
            &o.origin.to_string_lossy(),
            &format!("{a}:refs/heads/{}", o.branch),
        ],
    );
    o.start();
    commit_in(&o.clone, "base moves", "base.txt");
    git(&o.clone, &["push", "-q", "origin", "main"]);
    assert_eq!(
        o.secretary("update", json!({"task": o.name, "base": "main"})),
        "rejected"
    );
    let entries = o.gate_entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (id, merged) = (entries[0].0, entries[0].2.clone());
    assert_ne!(merged, a);
    // A push of `a`, which the merge descends from, ends without a question (origin holds it).
    assert_eq!(o.push(), "done");
    let entries = o.gate_entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(
        entries[0].1, "escalated",
        "the merge still waits: {entries:?}"
    );
    let r = o.yes(id);
    assert!(r.is_ok(), "{r:?}");
    wait("the merge at origin", || {
        o.at_origin().as_deref() == Some(merged.as_str())
    });
}

#[test]
fn a_yes_to_an_older_head_sends_nothing_newer() {
    let mut o = org("older");
    let a = o.commit("First");
    o.start();
    assert_eq!(o.push(), "rejected");
    let first = o.waits_for(&a);
    // A new commit, with no job since: the entry still waits for `a`.
    let b = o.commit("Second");
    let r = o.yes(first);
    assert!(r.is_ok(), "{r:?}");
    // The push the yes queues again finds `b`, which the person was not asked about.
    let own = "SELECT status FROM commands WHERE verb = 'push' AND actor = 'makibad'
               ORDER BY id DESC LIMIT 1";
    wait("the push queued by the yes", || {
        o.text(own).is_some_and(|s| s != "accepted")
    });
    assert_eq!(o.text(own).as_deref(), Some("rejected"));
    o.waits_for(&b);
    assert_eq!(o.at_origin(), None, "neither head goes");
}
