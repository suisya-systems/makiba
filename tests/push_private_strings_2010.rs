//! Issue 2010 (line L-K14): the `push` verb refuses to send what would raise the count of a
//! string makibad knows to be private to the person's machine: in a file, in a path (a gitlink's
//! included), in a commit message, or in the run's branch name. A string the remote already holds
//! is not refused again on an unrelated commit, a rename, or a merge that brings it from the side
//! that held it. A refusal names the kind of string, never its value, and redacts the paths it
//! shows. A list that cannot be read, or that makibad could not derive at its start, refuses every
//! push.
//!
//! The harness is that of `tests/push_secret_scan.rs`: `makibad` and the door in this process on
//! the stand-in base, a local bare `origin`, commits written with git's plumbing so no hook runs.
//! makibad's start derives the list from this process's own environment; each case then writes
//! the list of stand-in values over it (`private_strings::write`) before it calls the verb. No
//! real value of the machine appears here: the stand-ins are built at run time.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::private_strings;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// The stand-in e-mail and user name.
const EMAIL: &str = "person@example.com";
const NAME: &str = "standin-person";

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
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// The stand-in home folder path.
fn home() -> String {
    root().join("home-standin").to_string_lossy().into_owned()
}

/// The stand-in values, as makibad's start would derive them on a machine that had them.
fn stand_ins() -> Vec<private_strings::Known> {
    private_strings::derive(
        Some(Path::new(&home())),
        Some(NAME.into()),
        Some(EMAIL.into()),
        None,
    )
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

/// Whether the origin holds the object `oid` at all.
fn origin_has(oid: &str) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(origin())
        .args(["cat-file", "-e", oid])
        .output()
        .unwrap()
        .status
        .success()
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    task: String,
    branch: String,
    state: PathBuf,
    worktree: PathBuf,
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

/// One change of a plumbed commit's tree.
enum Op<'a> {
    /// A file added or replaced with this text.
    File(&'a str, &'a str),
    /// A file taken out.
    Remove(&'a str),
    /// A gitlink (a submodule's entry) at this path, naming this commit.
    Gitlink(&'a str, &'a str),
}

/// An `in_use` code run of `task` on `branch` with a `verified` launch whose worktree is made
/// from `main`, and the secretary's key; `makibad` not started yet.
fn org_on(task: &str, branch: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p").join(task);
    // One at a time, as since Issue 240: the runs read the one clone.
    static ADD: Mutex<()> = Mutex::new(());
    let added = ADD.lock().unwrap_or_else(|e| e.into_inner());
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &worktree,
        branch,
        "main",
        &hooks,
    )
    .unwrap();
    drop(added);
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(branch),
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
    Org {
        task: task.into(),
        branch: branch.into(),
        state: state.clone(),
        worktree,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        daemon: None,
    }
}

/// `org_on` the branch `makiba/<task>`, `makibad` started, and the stand-in list written over
/// the one its start derived.
fn org(task: &str) -> Org {
    let mut org = org_on(task, &format!("makiba/{task}"));
    org.start();
    org.write_list();
    org
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        // The first `Resync` handled (`base_resynced` is written last), so the start's own list
        // is written and the door's writes cannot race makibad's start writes (Issue 181).
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let up = self.conn().and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            });
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    fn hooks(&self) -> PathBuf {
        self.state.join("git-hooks")
    }

    /// The stand-in list in makibad's hooks folder.
    fn write_list(&self) {
        private_strings::write(&self.hooks(), &stand_ins()).unwrap();
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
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
        self.finished()
    }

    /// A commit written with git's plumbing on top of `parents` (HEAD when empty), its tree
    /// HEAD's with `ops` applied; the branch moved to it. Returns its id; the worktree is left
    /// clean.
    fn plumb_on(&self, parents: &[&str], ops: &[Op], message: &str) -> String {
        let wt = &self.worktree;
        for op in ops {
            match op {
                Op::File(name, text) => {
                    std::fs::write(wt.join(name), text).unwrap();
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
                Op::Remove(name) => {
                    git(wt, &["rm", "-q", "--", name]);
                }
                Op::Gitlink(path, oid) => {
                    git(
                        wt,
                        &[
                            "update-index",
                            "--add",
                            "--cacheinfo",
                            &format!("160000,{oid},{path}"),
                        ],
                    );
                }
            }
        }
        let tree = git(wt, &["write-tree"]);
        let head = git(wt, &["rev-parse", "HEAD"]);
        let parents: Vec<&str> = if parents.is_empty() {
            vec![head.as_str()]
        } else {
            parents.to_vec()
        };
        let mut args = vec!["commit-tree", tree.as_str()];
        for p in &parents {
            args.push("-p");
            args.push(p);
        }
        args.push("-m");
        args.push(message);
        let commit = git(wt, &args);
        git(
            wt,
            &[
                "update-ref",
                &format!("refs/heads/{}", self.branch),
                &commit,
            ],
        );
        // The index and the work tree follow the new head, a gitlink's empty folder aside.
        git(wt, &["reset", "-q", "--hard", &commit]);
        commit
    }

    fn plumb(&self, ops: &[Op], message: &str) -> String {
        self.plumb_on(&[], ops, message)
    }

    /// `commit` sent to the origin by the person's own git, as `refs/heads/<name>`.
    fn person_pushes(&self, commit: &str, name: &str) {
        git(
            &self.worktree,
            &[
                "push",
                "-q",
                "origin",
                &format!("{commit}:refs/heads/{name}"),
            ],
        );
    }

    /// The status of this task's newest `push` once `makibad` has finished it.
    fn finished(&self) -> String {
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [&self.task], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// How many events of `kind` this run has.
    fn events(&self, kind: &str) -> i64 {
        self.conn()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = ?1 AND r.task_id = ?2",
                [kind, &self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The newest notice of `makibad` to the secretary about this run.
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

    /// The push failed, nothing of `bad` reached the origin, and the notice holds every one of
    /// `words` and no stand-in value. Returns the notice.
    fn refused(&self, bad: &str, words: &[&str]) -> String {
        assert_eq!(self.finished(), "failed");
        assert!(!origin_has(bad), "the refused commit reached the origin");
        assert_eq!(self.events("branch_pushed"), 0);
        let n = self.last_notice();
        for w in words {
            assert!(n.contains(w), "the notice lacks {w:?}: {n}");
        }
        for value in [home(), EMAIL.to_string(), NAME.to_string()] {
            assert!(
                !n.contains(&value),
                "the notice prints a private value: {n}"
            );
        }
        n
    }
}

/// A file holding the home folder path, written without a hook and taken out again by a later
/// commit: the push is refused, the notice names the commit, the file and the kind, and nothing
/// reaches the origin.
#[test]
fn a_commit_adding_the_home_path_is_refused_and_nothing_reaches_the_remote() {
    let org = org("h1");
    let text = format!("plain\nlogs go to {}/logs\n", home());
    let bad = org.plumb(&[Op::File("conf.txt", &text)], "add conf");
    let clean = org.plumb(&[Op::File("conf.txt", "plain\n")], "take it out");
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    assert!(!origin_has(&clean));
    org.refused(&bad, &[&bad, "conf.txt", "the home folder path", "line 2"]);
}

/// The stand-in e-mail in a commit message only: refused, naming the commit and the kind.
#[test]
fn a_commit_message_holding_the_email_is_refused() {
    let org = org("h2");
    let bad = org.plumb(
        &[Op::File("notes.txt", "notes\n")],
        &format!("notes\n\nasked by {EMAIL}"),
    );
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    org.refused(&bad, &[&bad, "message", "git's user.email"]);
}

/// A run whose branch name holds the stand-in user name: refused before anything is read or
/// sent, the branch itself not shown.
#[test]
fn a_branch_name_holding_the_user_name_is_refused_before_any_fetch() {
    let branch = format!("makiba/{NAME}-h3");
    let mut org = org_on("h3", &branch);
    org.start();
    org.write_list();
    let head = org.plumb(&[Op::File("plain.txt", "plain\n")], "plain");
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&branch), None);
    org.refused(&head, &["branch name", "git's user.name"]);
}

/// An occurrence the remote holds already: an unrelated commit and a rename of its file are
/// pushed; a commit adding a second occurrence is refused.
#[test]
fn an_occurrence_the_remote_already_tracks_is_not_refused_on_an_unrelated_commit_or_a_rename() {
    let org = org("h4");
    let held = org.plumb(
        &[Op::File("held.txt", &format!("contact {EMAIL}\n"))],
        "a fixture the person published",
    );
    org.person_pushes(&held, &org.branch);
    let unrelated = org.plumb(&[Op::File("other.txt", "other\n")], "other");
    assert_eq!(org.push(), "done");
    assert_eq!(at_origin(&org.branch), Some(unrelated));
    let renamed = org.plumb(
        &[
            Op::Remove("held.txt"),
            Op::File("moved.txt", &format!("contact {EMAIL}\n")),
        ],
        "move it",
    );
    assert_eq!(org.push(), "done");
    assert_eq!(at_origin(&org.branch), Some(renamed.clone()));
    let bad = org.plumb(
        &[Op::File(
            "moved.txt",
            &format!("contact {EMAIL}\nand again {EMAIL}\n"),
        )],
        "twice",
    );
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), Some(renamed));
    let n = org.last_notice();
    assert!(n.contains(&bad) && n.contains("moved.txt"), "{n}");
    assert!(n.contains("git's user.email"), "{n}");
    assert!(!n.contains(EMAIL), "{n}");
}

/// A merge whose second parent holds an occurrence the remote has already: no rise against that
/// side, so the merge is pushed.
#[test]
fn a_merge_bringing_an_occurrence_one_side_holds_is_not_refused() {
    let org = org("h5");
    let base = git(&org.worktree, &["rev-parse", "HEAD"]);
    let side = org.plumb(
        &[Op::File("side.txt", &format!("contact {EMAIL}\n"))],
        "the side",
    );
    org.person_pushes(&side, "side-h5");
    // Back to the base, a commit of the branch's own, then the merge of both.
    git(&org.worktree, &["reset", "-q", "--hard", &base]);
    git(
        &org.worktree,
        &["update-ref", &format!("refs/heads/{}", org.branch), &base],
    );
    let own = org.plumb(&[Op::File("own.txt", "own\n")], "own");
    let merge = org.plumb_on(
        &[&own, &side],
        &[Op::File("side.txt", &format!("contact {EMAIL}\n"))],
        "merge the side",
    );
    assert_eq!(
        git(&org.worktree, &["rev-list", "--parents", "-n", "1", &merge])
            .split_whitespace()
            .count(),
        3,
        "a merge commit with two parents"
    );
    assert_eq!(org.push(), "done");
    assert_eq!(at_origin(&org.branch), Some(merge));
}

/// An empty file named after the stand-in e-mail: refused for its path, shown redacted.
#[test]
fn a_file_named_after_a_known_value_is_refused_and_shown_redacted() {
    let org = org("h6");
    let name = format!("{EMAIL}.txt");
    let bad = org.plumb(&[Op::File(&name, "")], "an empty file");
    assert_eq!(org.push(), "failed");
    org.refused(&bad, &[&bad, "<git's user.email>.txt", "git's user.email"]);
}

/// The list taken away after makibad's start: the push cannot check, so it refuses.
#[test]
fn a_missing_list_refuses_the_push() {
    let org = org("h7");
    std::fs::remove_file(org.hooks().join(private_strings::FILE)).unwrap();
    let head = org.plumb(&[Op::File("plain.txt", "plain\n")], "plain");
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    org.refused(&head, &["list of known private strings"]);
}

/// A gitlink whose path holds the stand-in e-mail: its path counts though its content is not read.
#[test]
fn a_gitlink_named_after_a_known_value_is_refused() {
    let org = org("h8");
    let target = git(&org.worktree, &["rev-parse", "HEAD"]);
    let path = format!("mods/{EMAIL}");
    let bad = org.plumb(&[Op::Gitlink(&path, &target)], "a submodule");
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    org.refused(&bad, &[&bad, "mods/<git's user.email>", "git's user.email"]);
}

/// A stale list left readable in a hooks folder the start can neither write nor clear: the start
/// fails to derive the list, and every push refuses without reading the stale file.
#[test]
fn a_failed_refresh_at_start_refuses_every_push_even_with_a_stale_list() {
    use std::os::unix::fs::PermissionsExt;
    let mut org = org_on("h9", "makiba/h9");
    let hooks = org.hooks();
    // A stale list that knows nothing the push would meet.
    private_strings::write(&hooks, &[]).unwrap();
    // not an executable: a folder made read-only, so makibad's start can neither write nor clear it
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o500)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            // not an executable: the folder's mode given back, so the temporary folder is removed
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Restore(hooks.clone());
    let probe = hooks.join("probe");
    assert!(
        std::fs::write(&probe, "x").is_err(),
        "the read-only hooks folder took a write (run as root?): this case cannot be shown here"
    );
    org.start();
    assert!(
        private_strings::read(&hooks).is_ok(),
        "the stale list is still there and readable"
    );
    let head = org.plumb(&[Op::File("plain.txt", "plain\n")], "plain");
    assert_eq!(org.push(), "failed");
    assert_eq!(at_origin(&org.branch), None);
    org.refused(&head, &["list of known private strings", "makibad's start"]);
}
