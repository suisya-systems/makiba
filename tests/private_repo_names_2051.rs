//! Issue 2051 (line L-K14): the `OWNER/NAME` of every other registered project's repository that
//! is not known to be public joins the list of known private strings, and `push` refuses to send
//! what would raise the count of one. makibad reads each repository's visibility from GitHub and
//! records it; only `"public"` is public, and what cannot be read is private. The run's own
//! repository is left out.
//!
//! The harness is that of `tests/push_private_strings_2010.rs`: `makibad` and the door in this
//! process on the stand-in base, a local bare `origin`, commits written with git's plumbing so no
//! hook runs; `gh` is a stand-in that answers from a file per repository. Every owner and name
//! here is a stand-in; each case has an owner of its own.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog, not a measure.
const WAIT: Duration = Duration::from_secs(60);

/// What a refusal says for a repository's name.
const WORDS: &str = "the name of another project's repository not known to be public";

/// The stand-in for `gh`: a repository's answer is the file `<owner>.<name>`, none is GitHub's
/// 404; while `<owner>.hang` is there a call does not answer. Every call is written down.
const STAND_IN: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE_GH_DIR/calls"
path=""
for a in "$@"; do case "$a" in repos/*) path=${a#repos/} ;; esac; done
[ -n "$path" ] || { echo "unexpected call: $*" >&2; exit 2; }
owner=${path%%/*}; name=${path#*/}
if [ -e "$FAKE_GH_DIR/$owner.hang" ]; then exec sleep 600; fi
case "$name" in */*) echo "unexpected call: $*" >&2; exit 2 ;; esac
if [ -e "$FAKE_GH_DIR/$owner.$name" ]; then cat "$FAKE_GH_DIR/$owner.$name"; exit 0; fi
echo '{"message":"Not Found"}'; echo "gh: Not Found (HTTP 404)" >&2; exit 1
"#;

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
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let gh = root.join("bin/gh");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("gh")).unwrap();
        common::exe::write(&gh, STAND_IN);
        std::fs::write(root.join("gitconfig"), "").unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("gh"));
            std::env::set_var("MAKIBA_VISIBILITY_INTERVAL_MS", "200");
            // No identity of this machine's git joins the list.
            std::env::set_var("GIT_CONFIG_GLOBAL", root.join("gitconfig"));
        }
        root
    })
}

fn origin() -> PathBuf {
    root().join("origin.git")
}

/// The commit `refs/heads/<branch>` names at the origin, if it exists there.
fn at_origin(branch: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(origin())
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

/// Wait until `what` holds.
fn until(what: &str, mut holds: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !holds() {
        assert!(Instant::now() < end, "not after {WAIT:?}: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    task: String,
    branch: String,
    /// The owner of this case's repositories.
    owner: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

/// Stops the daemon when the test ends, passed or failed.
impl Drop for Org {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An `in_use` code run of the own project `p` with a `verified` launch whose worktree is made
/// from `main`, and five more projects: `secret-repo` private, `open-repo` and `twin-repo`
/// public, `gone-repo` that cannot be read, and an origin outside github.com with the owner and
/// name of `twin-repo`. `p`'s own repository is private. `makibad` not started yet.
fn org_on(task: &str) -> Org {
    let root = root();
    let owner = format!("standin-{task}");
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    // One at a time, as since Issue 240: the runs read the one clone.
    static ADD: Mutex<()> = Mutex::new(());
    let added = ADD.lock().unwrap_or_else(|e| e.into_inner());
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    drop(added);
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    for (slug, repo) in [
        ("p", "own-repo"),
        ("secret", "secret-repo"),
        ("open", "open-repo"),
        ("twin", "twin-repo"),
        ("gone", "gone-repo"),
    ] {
        let url = format!("https://github.com/{owner}/{repo}");
        w.ensure_project(slug, None, Some(&url)).unwrap();
    }
    let elsewhere = format!("https://example.com/{owner}/twin-repo");
    w.ensure_project("elsewhere", None, Some(&elsewhere))
        .unwrap();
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
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let org = Org {
        task: task.into(),
        branch,
        owner,
        state: state.clone(),
        worktree,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        daemon: None,
    };
    org.answer("own-repo", "private");
    org.answer("secret-repo", "private");
    org.answer("open-repo", "public");
    org.answer("twin-repo", "public");
    org
}

/// `org_on`, `makibad` started, and every repository read.
fn org(task: &str) -> Org {
    let mut org = org_on(task);
    org.start();
    org.all_read();
    org
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        // The first `Resync` handled, so the door's writes cannot race makibad's start writes
        // (Issue 181).
        until("makibad handled its first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    fn stop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }

    /// What the stand-in `gh` answers for `repo` of this case's owner.
    fn answer(&self, repo: &str, visibility: &str) {
        let at = root().join("gh").join(format!("{}.{repo}", self.owner));
        let tmp = at.with_extension("new");
        let body = json!({"visibility": visibility, "private": visibility != "public"});
        std::fs::write(&tmp, body.to_string()).unwrap();
        std::fs::rename(&tmp, &at).unwrap();
    }

    fn name(&self, repo: &str) -> String {
        format!("{}/{repo}", self.owner)
    }

    fn hooks(&self) -> PathBuf {
        self.state.join("git-hooks")
    }

    /// The repositories' names in the list as it is on disk; `None` with no list.
    fn listed(&self) -> Option<Vec<String>> {
        let text = std::fs::read(self.hooks().join("private-strings")).ok()?;
        let v: Value = serde_json::from_slice(&text).ok()?;
        Some(
            v["strings"]
                .as_array()?
                .iter()
                .filter(|s| s["kind"] == json!("private_repo"))
                .filter_map(|s| s["value"].as_str().map(String::from))
                .collect(),
        )
    }

    fn holds(&self, repo: &str) -> bool {
        self.listed().is_some_and(|l| l.contains(&self.name(repo)))
    }

    /// The recorded reading of `repo`: `(ok, private)`.
    fn recorded(&self, repo: &str) -> Option<(bool, bool)> {
        let payload: String = self
            .conn()
            .ok()?
            .query_row(
                "SELECT payload_json FROM events
                 WHERE kind = 'repo_visibility_read'
                   AND json_extract(payload_json, '$.repo') = ?1
                 ORDER BY id DESC LIMIT 1",
                [self.name(repo)],
                |r| r.get(0),
            )
            .ok()?;
        let v: Value = serde_json::from_str(&payload).ok()?;
        Some((v["ok"].as_bool()?, v["private"].as_bool()?))
    }

    /// Every github.com repository read and recorded, and the list brought up to them.
    fn all_read(&self) {
        until("every repository is read", || {
            [
                "own-repo",
                "secret-repo",
                "open-repo",
                "twin-repo",
                "gone-repo",
            ]
            .iter()
            .all(|r| self.recorded(r).is_some())
        });
        until("the public repository leaves the list", || {
            self.listed().is_some() && !self.holds("open-repo")
        });
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)))
            .unwrap_or(0)
    }

    /// `push` called as a tool by the secretary and finished by `makibad`: its final status.
    fn push(&self) -> String {
        let r: Response = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.task}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let mut status = None;
        until("the push is finished", || {
            status = self
                .conn()
                .and_then(|c| {
                    c.query_row(sql, [&self.task], |r| r.get::<_, String>(0))
                        .optional()
                })
                .unwrap_or(None)
                .filter(|s| s != "accepted");
            status.is_some()
        });
        status.unwrap()
    }

    /// A commit written with git's plumbing on HEAD: each file added or replaced, the branch
    /// moved to it and the worktree left clean.
    fn plumb(&self, files: &[(&str, &str)], message: &str) -> String {
        let wt = &self.worktree;
        for (name, text) in files {
            let at = wt.join(name);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
            let blob = git(wt, &["hash-object", "-w", "--", name]);
            git(
                wt,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{name}"),
                ],
            );
        }
        let tree = git(wt, &["write-tree"]);
        let head = git(wt, &["rev-parse", "HEAD"]);
        let commit = git(wt, &["commit-tree", &tree, "-p", &head, "-m", message]);
        git(
            wt,
            &[
                "update-ref",
                &format!("refs/heads/{}", self.branch),
                &commit,
            ],
        );
        git(wt, &["reset", "-q", "--hard", &commit]);
        commit
    }

    /// The newest notice of `makiba` to the secretary about this run.
    fn last_notice(&self) -> String {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id DESC LIMIT 1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The push of the commit `bad` fails, it does not reach the origin, and the notice holds
    /// every one of `words` and, in no letter case, none of `secrets`.
    fn refused(&self, bad: &str, words: &[&str], secrets: &[&str]) {
        let before = at_origin(&self.branch);
        assert_eq!(self.push(), "failed");
        assert_eq!(at_origin(&self.branch), before);
        let n = self.last_notice();
        for w in words.iter().chain([&bad]) {
            assert!(n.contains(w), "the notice lacks {w:?}: {n}");
        }
        let lower = n.to_lowercase();
        for s in secrets {
            assert!(
                !lower.contains(&s.to_lowercase()),
                "the notice prints a private name: {n}"
            );
        }
    }
}

/// The list holds the private repository's name, the unreadable one's and the name of an origin
/// outside github.com, and nothing of a public one; each reading is recorded, and each call names
/// github.com.
#[test]
fn private_and_unreadable_repositories_are_listed_and_public_ones_are_not() {
    let org = org("v1");
    assert_eq!(org.recorded("secret-repo"), Some((true, true)));
    assert_eq!(org.recorded("open-repo"), Some((true, false)));
    assert_eq!(org.recorded("gone-repo"), Some((false, true)));
    let mut listed = org.listed().unwrap();
    listed.sort();
    // `twin-repo` is public on github.com; its name is the other origin's too.
    let mut want: Vec<String> = ["gone-repo", "own-repo", "secret-repo", "twin-repo"]
        .iter()
        .map(|r| org.name(r))
        .collect();
    want.sort();
    assert_eq!(listed, want);
    let calls = std::fs::read_to_string(root().join("gh/calls")).unwrap();
    let call = format!(
        "api --hostname github.com repos/{}",
        org.name("secret-repo")
    );
    assert!(calls.lines().any(|l| l == call), "no {call:?} in {calls}");
}

/// The private repository's name in another letter case, in a file and as a path: refused, the
/// notice naming the kind and showing the name in no case.
#[test]
fn a_commit_adding_a_private_name_is_refused_and_the_name_not_shown() {
    let org = org("v2");
    let other_case = org.name("secret-repo").to_uppercase();
    let path = format!("{other_case}.txt");
    let text = format!("plain\nsee https://github.com/{other_case}.git\n");
    let bad = org.plumb(&[("notes.txt", &text), (&path, "")], "add notes");
    org.refused(&bad, &[WORDS], &[&org.name("secret-repo")]);
    assert_eq!(at_origin(&org.branch), None);
}

/// The run's own repository, a public one, and a private name inside a longer one: pushed.
#[test]
fn the_runs_own_name_a_public_name_and_a_longer_word_go() {
    let org = org("v3");
    let text = format!(
        "{}\n{}\n{}-tools\nx{}\n",
        org.name("own-repo"),
        org.name("open-repo"),
        org.name("secret-repo"),
        org.name("secret-repo"),
    );
    let head = org.plumb(&[("notes.txt", &text)], "add notes");
    assert_eq!(org.push(), "done");
    assert_eq!(at_origin(&org.branch), Some(head));
}

/// One private name taken out does not make room for another.
#[test]
fn swapping_one_private_name_for_another_is_refused() {
    let org = org("v4");
    let held = org.plumb(&[("notes.txt", &org.name("secret-repo"))], "held");
    git(
        &org.worktree,
        &[
            "push",
            "-q",
            "origin",
            &format!("{held}:refs/heads/{}", org.branch),
        ],
    );
    let bad = org.plumb(&[("notes.txt", &org.name("gone-repo"))], "swap");
    org.refused(&bad, &[WORDS], &[&org.name("gone-repo")]);
}

/// The list cannot be written when a private project is registered, and a stale one stays: every
/// push refuses until a write succeeds.
#[test]
fn a_list_that_cannot_be_written_refuses_the_push_until_it_is() {
    use std::os::unix::fs::PermissionsExt;
    let org = org("v5");
    let hooks = org.hooks();
    // not an executable: a folder made read-only, so makibad can neither write nor clear the list
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o500)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            // not an executable: the folder's mode given back, so the temporary folder is removed
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let restore = Restore(hooks.clone());
    assert!(
        std::fs::write(hooks.join("probe"), "x").is_err(),
        "the read-only hooks folder took a write (run as root?): this case cannot be shown here"
    );
    let url = format!("https://github.com/{}", org.name("late-repo"));
    StateWriter::open(&org.state.join("state.db"))
        .unwrap()
        .ensure_project("late", None, Some(&url))
        .unwrap();
    // Recorded only after a pass that had the new name to write.
    until("the new repository is read", || {
        org.recorded("late-repo").is_some()
    });
    assert!(
        org.listed().is_some() && !org.holds("late-repo"),
        "the stale list is still there"
    );
    let head = org.plumb(&[("plain.txt", "plain\n")], "plain");
    // Refused before any commit is read, so the notice names none.
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    let n = org.last_notice();
    assert!(n.contains("list of known private strings"), "{n}");
    drop(restore);
    until("the list is written", || org.holds("late-repo"));
    assert_eq!(org.push(), "done");
    assert_eq!(at_origin(&org.branch), Some(head));
}

/// A public repository turned private joins the list at a later read.
#[test]
fn a_repository_turned_private_is_listed_and_refused() {
    let org = org("v6");
    org.answer("open-repo", "private");
    until("the repository turned private is listed", || {
        org.holds("open-repo")
    });
    assert_eq!(org.recorded("open-repo"), Some((true, true)));
    let bad = org.plumb(&[("notes.txt", &org.name("open-repo"))], "add notes");
    org.refused(&bad, &[WORDS], &[&org.name("open-repo")]);
}

/// A restart goes by the recorded readings before GitHub answers.
#[test]
fn a_restart_lists_by_the_recorded_readings() {
    let mut org = org("v7");
    org.stop();
    std::fs::write(root().join("gh").join(format!("{}.hang", org.owner)), "").unwrap();
    std::fs::remove_file(org.hooks().join("private-strings")).unwrap();
    org.start();
    until("the start wrote the list", || org.listed().is_some());
    assert!(org.holds("secret-repo"), "{:?}", org.listed());
    assert!(!org.holds("open-repo"), "{:?}", org.listed());
}
