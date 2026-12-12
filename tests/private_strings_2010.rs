//! Issue 2010 (line L-K14): makibad derives the list of strings private to the person's machine at
//! its start, from its own environment: the home folder path, git's global `user.name` and
//! `user.email` (an included global file followed), the host name. It writes the list to its hooks
//! folder, outside the worktree, which a code run's settings deny for write.
//!
//! makibad runs as a child (the harness of `tests/secret_scan.rs`) with `HOME` set to a stand-in
//! folder and `GIT_CONFIG_GLOBAL` to a stand-in file that sets the user name and includes a second
//! file that sets the e-mail. No real value of the machine appears here: the stand-ins are built at
//! run time.

mod common;

use common::makibad;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings::{self, Kind};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The stand-in e-mail and user name.
const EMAIL: &str = "person@example.com";
const NAME: &str = "standin-person";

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
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A `makibad` that is killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_list_is_derived_at_launch_outside_the_worktree_and_denied_for_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let task = "p1";

    // The stand-in home and git's global files, the e-mail through an include.
    let home = root.join("home-standin");
    std::fs::create_dir_all(&home).unwrap();
    let included = root.join("identity.gitconfig");
    std::fs::write(&included, format!("[user]\n\temail = {EMAIL}\n")).unwrap();
    let global = root.join("global.gitconfig");
    std::fs::write(
        &global,
        format!(
            "[user]\n\tname = {NAME}\n[include]\n\tpath = {}\n",
            included.display()
        ),
    )
    .unwrap();

    // A project with one commit and a queued code run with its planned launch.
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "readme\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    drop(w);
    let conn = Connection::open(state.join("state.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute(
        "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
         VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', 'fake', 'b', ?3)",
        rusqlite::params![
            task,
            format!("spawn-{task}"),
            root.join("workers/p").join(task).to_string_lossy()
        ],
    )
    .unwrap();

    let _d = Daemon(
        makibad::daemon(&root)
            .env("HOME", &home)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("MAKIBA_STATE_DIR", &state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    // The run prepared: its worktree.
    let until = Instant::now() + Duration::from_secs(30);
    let worktree = loop {
        let (stage, worktree, why): (String, String, Option<String>) = conn
            .query_row(
                "SELECT stage, worktree, failed_reason FROM run_launch
                 WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        if stage == "settings_ready" {
            break PathBuf::from(worktree);
        }
        assert!(stage != "failed", "the launch failed: {why:?}");
        assert!(Instant::now() < until, "still {stage}");
        std::thread::sleep(Duration::from_millis(25));
    };

    // The list, in the hooks folder the run's git names, holds each stand-in under its kind.
    let hooks = PathBuf::from(git(&worktree, &["config", "--get", "core.hooksPath"]));
    assert_eq!(hooks, state.join("git-hooks"));
    let file = hooks.join(private_strings::FILE);
    assert!(file.is_file(), "no list at {}", file.display());
    assert!(!file.starts_with(&worktree), "{}", file.display());
    let list = private_strings::read(&hooks).unwrap();
    let has = |kind: Kind, value: &str| list.iter().any(|k| k.kind == kind && k.value == value);
    assert!(has(Kind::Home, &home.to_string_lossy()), "{list:?}");
    assert!(has(Kind::GitName, NAME), "{list:?}");
    assert!(
        has(Kind::GitEmail, EMAIL),
        "the included e-mail is missing: {list:?}"
    );

    // The folder that holds it is denied for write in the run's settings.
    let settings =
        std::fs::read_to_string(state.join("settings").join(format!("{task}.json"))).unwrap();
    let v: serde_json::Value = serde_json::from_str(&settings).unwrap();
    let deny = v["sandbox"]["filesystem"]["denyWrite"].as_array().unwrap();
    assert!(
        deny.iter().any(|d| d.as_str() == hooks.to_str()),
        "the list's folder is not denied for write: {settings}"
    );
}
