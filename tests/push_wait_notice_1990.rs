//! Issue 1990: a push that makibad accepted and does not carry out yet, because another task's
//! change of skills/ or roles/ is at origin and has not landed (Issue 1845), is told to the
//! secretary with its reason, once. It stays `accepted` and goes by itself when the other lands.
//!
//! The world is that of tests/serial_shared_folders_1845.rs, with two tasks: a local bare origin,
//! a `gh` stand-in that answers nothing, a pull request as a record in the ledger. No network.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2; exit 1\n";

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "share"] {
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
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

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    name: String,
    repo: String,
    state: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

struct Task {
    id: String,
    worktree: PathBuf,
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
    commit_in(
        &clone,
        "first",
        &[
            ("src/lib.rs", "pub fn f() {}\n"),
            (".github/serial-folders", "skills/\nroles/\n"),
        ],
    );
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
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        state,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
    }
}

impl Org {
    fn task(&self, short: &str) -> Task {
        let id = format!("{}-{short}", self.name);
        let worktree = root().join("workers").join(&id);
        let clone = root().join("repos").join(&self.name);
        let branch = format!("makiba/{id}");
        makiba::daemon::run_repo::create(
            &clone,
            &makiba::daemon::run_repo::dir(&self.state.join("settings"), &id),
            &worktree,
            &branch,
            "main",
            &self.state.join("git-hooks"),
        )
        .unwrap();
        let w = self.write();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &id,
                project_slug: &self.name,
                status: Some("review"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [&self.name, &format!("https://github.com/{}", self.repo)],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(
                &json!({"project": self.name, "key": "merge_approval_mode", "value": "human"}),
            ),
            ..Default::default()
        })
        .unwrap();
        let spawn = format!("{id}-s1");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![run, spawn, worktree.to_string_lossy()],
            )
            .unwrap();
        Task { id, worktree }
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
        .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
        .unwrap_or(0)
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

    /// The secretary's `push` of `t`, and the command's id.
    fn ask(&self, t: &Task) -> i64 {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": t.id}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        self.count("SELECT max(id) FROM commands")
    }

    fn status_of(&self, command: i64) -> String {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(
            "SELECT status FROM commands WHERE id = ?1",
            [command],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn event(&self, t: &Task, kind: &str, payload: serde_json::Value) {
        self.write()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&t.id),
                ..Default::default()
            })
            .unwrap();
    }

    /// The bodies of makibad's notices to the secretary about `t`.
    fn notices(&self, t: &Task) -> Vec<String> {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut st = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = 'secretary'
                   AND r.task_id = ?1 ORDER BY m.id",
            )
            .unwrap();
        st.query_map([&t.id], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn skill(t: &Task, skill: &str) -> String {
    commit_in(
        &t.worktree,
        "Say how widgets are named",
        &[(&format!("skills/{skill}/SKILL.md"), &format!("{}\n", t.id))],
    )
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_push_held_back_by_another_shared_task_is_told_with_its_reason_once() {
    let mut o = org("waitnotice");
    let (a, b) = (o.task("a"), o.task("b"));
    let head_a = skill(&a, "a");
    skill(&b, "b");
    o.start();
    // The first task goes to origin and has its pull request open.
    let first = o.ask(&a);
    wait("the first push to end", || o.status_of(first) != "accepted");
    assert_eq!(o.status_of(first), "done");
    o.event(
        &a,
        "pr_opened",
        json!({"repo": o.repo, "pr": 7, "head_oid": head_a}),
    );
    // The second changes skills/ as well: it waits, and the secretary is told why.
    let held = o.ask(&b);
    wait("the held push's notice", || !o.notices(&b).is_empty());
    assert_eq!(o.status_of(held), "accepted");
    let told = o.notices(&b);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("was not done"), "{}", told[0]);
    assert!(told[0].contains(&a.id), "{}", told[0]);
    assert!(told[0].contains("#7"), "{}", told[0]);
    // Another tick of makibad does not tell it again.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(o.notices(&b).len(), 1);
}
