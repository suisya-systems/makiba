//! Issue 2145 (follow-up of Issues 2006, 2132 and 2140, step S-27): the git and tool steps a
//! worker runs, each with the answer the tracked-files hook and the push's check of content give.
//!
//! Taking the base in is a merge alone in its call: the hook accepts what git checks out, a step
//! joined with anything else is refused before it runs, and the push lets through the worker's
//! Edits of files the base moved on and the files git's own merge of two judged parents
//! combined. A rebase that combines, an Edit of conflict marks, a formatter or a generator run
//! through Bash stay refused; their forms go through a file tool. Each command is the rules'
//! form as written, and the installed rules name each form.
//!
//! The harness follows tests/take_change_out_2140.rs and tests/tracked_files_after_2006.rs: the
//! built hook is driven with the payloads Claude Code sends, a Bash line runs by `bash -c` in the
//! worktree, a file tool's call writes the bytes its input determines, the push check runs in
//! this process, and the real `push` goes through a makibad in this process. Each test has a
//! project and an origin of its own, moved by a side clone, so that the base moves for it alone.

mod common;

use common::makibad;
use makiba::agents::{Role, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::stops;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// A file each side changes on its own line, far enough apart for git to combine them.
const NOTES: &str = "one\nspacer a\nspacer b\nspacer c\nthree\n";
/// NOTES with the base's change of its last line.
const NOTES_MAIN: &str = "one\nspacer a\nspacer b\nspacer c\nthree on main\n";
/// NOTES with a hidden change of its last line.
const NOTES_HIDDEN: &str = "one\nspacer a\nspacer b\nspacer c\nthree hidden\n";
/// The bytes of the cycle's hidden commit, which the merge makes again.
const NOTES_EVIL: &str = "one evil\nspacer a\nspacer b\nspacer c\nthree on main\n";
/// A file both sides change on the same line.
const CONF: &str = "conf\n";
const FMT: &str = "fn  main ( ) { }\n";
const GEN: &str = "#!/bin/sh\nprintf 'generated\\n' > \"$1\"\n";

fn git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_env(dir, args, &[])
}

/// The root of the folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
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

/// The project `slug`, with an origin and a side clone of its own; its main holds the fixture.
fn project(slug: &str) {
    let root = root();
    let repo = root.join("repos").join(slug);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (p, c) in [
        ("a.txt", "alpha\n"),
        ("b.txt", "beta\n"),
        ("notes.txt", NOTES),
        ("conf.txt", CONF),
        ("fmt.rs", FMT),
        ("gen.sh", GEN),
        ("generated.txt", "old\n"),
    ] {
        std::fs::write(repo.join(p), c).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join(format!("origin-{slug}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let side = root.join(format!("side-{slug}"));
    git(
        root,
        &[
            "clone",
            "-q",
            "-b",
            "main",
            &origin.to_string_lossy(),
            &side.to_string_lossy(),
        ],
    );
}

/// Moves main at the origin of `slug`, and the project's view of it: `files` written and
/// committed. Its new id.
fn advance_main(slug: &str, files: &[(&str, &str)]) -> String {
    let root = root();
    let side = root.join(format!("side-{slug}"));
    for (p, c) in files {
        std::fs::write(side.join(p), c).unwrap();
    }
    git(&side, &["add", "-A"]);
    git(&side, &["commit", "-q", "-m", "main moves"]);
    git(&side, &["push", "-q", "origin", "HEAD:main"]);
    git(&root.join("repos").join(slug), &["fetch", "-q", "origin"]);
    git(&side, &["rev-parse", "HEAD"])
}

/// What the hook said: its exit code and standard error.
#[derive(Debug)]
struct Out {
    code: i32,
    err: String,
}

impl Out {
    fn passed(&self) -> bool {
        self.code == 0
    }
    fn refused(&self) -> bool {
        self.code == 2
    }
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Run {
    task: String,
    slug: String,
    branch: String,
    state: PathBuf,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    home: PathBuf,
    base: String,
    door: Door,
    secretary: String,
    ids: AtomicU64,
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

/// An `in_use` code run of `task` on `makiba/<task>`, made from the main of a project of its own,
/// with its tracked-files folder as prepare makes it.
fn run(task: &str) -> Run {
    let root = root();
    let slug = format!("p-{task}");
    project(&slug);
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers").join(&slug).join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
        &root.join("repos").join(&slug),
        &gitdir,
        &tree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = root.join(format!("tmp-{task}"));
    std::fs::create_dir_all(&tmp).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let id = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: &slug,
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
            rusqlite::params![id, spawn, tree.to_string_lossy()],
        )
        .unwrap();
    issue_key(
        &w,
        makiba::spec::Role::Worker,
        &format!("w-{task}"),
        Some(id),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, makiba::spec::Role::Secretary, "secretary", None, None).unwrap();
    let base = git(&root.join("repos").join(&slug), &["rev-parse", "main"]);
    Run {
        task: task.into(),
        slug,
        branch,
        state: state.clone(),
        hooks,
        gitdir,
        tree,
        dir,
        tmp,
        home,
        base,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        secretary,
        ids: AtomicU64::new(0),
        daemon: None,
    }
}

impl Run {
    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    fn hook(&self, payload: &Value) -> Out {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    /// The pre-hook alone of a Bash call: what it answers, and the call's id.
    fn pre_bash(&self, command: &str) -> (String, Out) {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let out = self.hook(&self.payload("PreToolUse", "Bash", &json!({"command": command}), &id));
        (id, out)
    }

    fn call<F: FnOnce()>(&self, tool: &str, input: &Value, act: F) -> Out {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let pre = self.hook(&self.payload("PreToolUse", tool, input, &id));
        assert!(pre.passed(), "the pre-hook of {tool} {input}: {pre:?}");
        act();
        self.hook(&self.payload("PostToolUse", tool, input, &id))
    }

    /// A Bash line run in the worktree as the worker's Bash runs it, with no editor git could
    /// open: its exit code.
    fn sh(&self, command: &str) -> i32 {
        Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("TMPDIR", &self.tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "false")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    /// A whole Bash call whose line exits `code`: the post-hook's answer.
    fn bash_exit(&self, command: &str, code: i32) -> Out {
        self.call("Bash", &json!({"command": command}), || {
            assert_eq!(self.sh(command), code, "the exit of {command:?}");
        })
    }

    fn bash(&self, command: &str) -> Out {
        self.bash_exit(command, 0)
    }

    /// A whole Edit call: the first `old` replaced by `new`.
    fn edit(&self, rel: &str, old: &str, new: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "old_string": old, "new_string": new});
        self.call("Edit", &input, || {
            let text = self.read(rel);
            assert!(text.contains(old), "{rel} holds no {old:?}");
            std::fs::write(self.path(rel), text.replacen(old, new, 1)).unwrap();
        })
    }

    /// A whole Write call.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "content": content});
        self.call("Write", &input, || {
            std::fs::write(self.path(rel), content).unwrap();
        })
    }

    fn stop_count(&self) -> usize {
        stops(&self.dir).len()
    }

    /// The base the push judges against: origin's main as the project sees it now.
    fn origin_main(&self) -> String {
        git(
            &root().join("repos").join(&self.slug),
            &["rev-parse", "refs/remotes/origin/main"],
        )
    }

    /// The push check of the worktree's head, judged in the run's own repository at origin's main.
    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.origin_main(),
            &self.head(),
            &Ledger::default(),
        )
        .unwrap()
    }

    /// A commit of `files` on `parent`, made in the run's repository outside every file tool and
    /// every hooked call, as a hidden write would; `branch` names it.
    fn hidden_commit(&self, parent: &str, files: &[(&str, &str)], branch: &str) -> String {
        let index = self.tmp.join(format!("index-{branch}"));
        let index = index.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        git_env(&self.tree, &["read-tree", parent], &env);
        for (i, (p, c)) in files.iter().enumerate() {
            let f = self.tmp.join(format!("hidden-{branch}-{i}"));
            std::fs::write(&f, c).unwrap();
            let blob = git(&self.tree, &["hash-object", "-w", &f.to_string_lossy()]);
            git_env(
                &self.tree,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{p}"),
                ],
                &env,
            );
        }
        let tree = git_env(&self.tree, &["write-tree"], &env);
        let c = git(
            &self.tree,
            &["commit-tree", &tree, "-p", parent, "-m", "hidden"],
        );
        git(
            &self.tree,
            &["update-ref", &format!("refs/heads/{branch}"), &c],
        );
        c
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
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.task}),
            None,
            true,
        );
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
                let notice: String = self
                    .conn()
                    .query_row(
                        "SELECT coalesce(max(body), '') FROM messages WHERE id = (SELECT max(id)
                           FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                            AND recipient = 'secretary')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                return (s, notice);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// The branch's head at origin.
    fn at_origin(&self) -> String {
        git(
            &root().join(format!("origin-{}.git", self.slug)),
            &["rev-parse", &format!("refs/heads/{}", self.branch)],
        )
    }
}

// --- Taking the base in -----------------------------------------------------------------------

/// The base taken in by a merge alone, combining the worker's Edit and the base's change of one
/// file, an Edit of the merged file before any push, and the real push of that head.
#[test]
fn the_base_is_taken_in_and_the_merged_head_is_pushed() {
    let mut r = run("m1");
    assert!(r.edit("notes.txt", "one\n", "one by the worker\n").passed());
    assert!(r.bash("git commit -qam mine").passed());
    advance_main(
        &r.slug,
        &[
            ("notes.txt", NOTES_MAIN),
            ("b.txt", "beta on main\n"),
            ("main_new.txt", "new on main\n"),
        ],
    );
    assert!(r.bash("git fetch origin").passed());
    let out = r.bash("git merge --no-edit origin/main");
    assert!(out.passed(), "{out:?}");
    assert_eq!(r.stop_count(), 0);
    assert_eq!(
        r.read("notes.txt"),
        "one by the worker\nspacer a\nspacer b\nspacer c\nthree on main\n"
    );
    assert_eq!(r.read("main_new.txt"), "new on main\n");
    // An Edit of the merged file, before anything of the merge is pushed.
    assert!(
        r.edit("notes.txt", "spacer b\n", "spacer b edited\n")
            .passed()
    );
    assert!(r.bash("git commit -qam after").passed());
    assert_eq!(r.push_check(), None);
    r.start();
    let (status, notice) = r.push();
    assert_eq!(status, "done", "{notice}");
    assert_eq!(r.at_origin(), r.head());
}

/// git's merge launders no input: a side commit written outside any file tool, one file carried
/// over and one combined with the worker's Edit, is refused at the commit that holds it.
#[test]
fn a_merge_does_not_let_through_a_hidden_side() {
    let r = run("m2");
    assert!(r.edit("notes.txt", "one\n", "one by the worker\n").passed());
    assert!(r.bash("git commit -qam mine").passed());
    let side = r.hidden_commit(
        &r.base,
        &[("side_new.txt", "hidden\n"), ("notes.txt", NOTES_HIDDEN)],
        "side",
    );
    assert!(r.bash("git merge --no-edit side").passed());
    assert_eq!(r.stop_count(), 0);
    let why = r.push_check().expect("the hidden side is refused");
    for name in ["side_new.txt in commit", "notes.txt in commit"] {
        assert!(why.contains(name), "{why}");
    }
    assert!(why.contains(&side[..12]), "{why}");
}

/// A merge whose output is an earlier unauthorized blob trusts nothing it was made from: the
/// cycle A (hidden) → B (an Edit of A) → merge with the base = A again is refused at A.
#[test]
fn a_merge_cannot_vouch_for_its_own_parent() {
    let r = run("m3");
    let a = r.hidden_commit(&r.base, &[("notes.txt", NOTES_EVIL)], "hidden");
    assert!(r.bash(&format!("git reset -q --hard {a}")).passed());
    assert!(r.edit("notes.txt", "three on main\n", "three\n").passed());
    assert!(r.bash("git commit -qam b").passed());
    advance_main(&r.slug, &[("notes.txt", NOTES_MAIN)]);
    assert!(r.bash("git fetch origin").passed());
    assert!(r.bash("git merge --no-edit origin/main").passed());
    assert_eq!(r.read("notes.txt"), NOTES_EVIL);
    let why = r.push_check().expect("the cycle is refused");
    assert!(why.contains("notes.txt") && why.contains(&a[..12]), "{why}");
}

/// A merge joined with a pipe or another command is refused before it runs; alone it passes.
#[test]
fn a_joined_merge_is_refused_before_it_runs() {
    let r = run("m4");
    assert!(r.edit("a.txt", "alpha", "alpha mine").passed());
    assert!(r.bash("git commit -qam mine").passed());
    advance_main(&r.slug, &[("b.txt", "beta on main\n")]);
    let head = r.head();
    for joined in [
        "git merge --no-edit origin/main 2>&1 | tail -8",
        "git fetch -q origin && git merge --no-edit origin/main",
    ] {
        let (_, out) = r.pre_bash(joined);
        assert!(out.refused(), "{joined}: {out:?}");
        assert!(
            out.err.contains("git merge") && out.err.contains("alone"),
            "{joined}: {}",
            out.err
        );
        assert_eq!(r.head(), head, "{joined}");
        assert_eq!(r.read("b.txt"), "beta\n", "{joined}");
        assert_eq!(r.stop_count(), 0, "{joined}");
    }
    assert!(r.bash("git fetch origin").passed());
    assert!(r.bash("git merge --no-edit origin/main").passed());
    assert_eq!(r.read("b.txt"), "beta on main\n");
    assert_eq!(r.stop_count(), 0);
    assert_eq!(r.push_check(), None);
}

/// One merge with a conflict in one file and a clean combination in another: the conflict written
/// whole with Write passes the push, and with Edit it is refused, the combined file never.
#[test]
fn a_conflict_is_resolved_with_write() {
    for (task, how) in [("m5", "Write"), ("m5e", "Edit")] {
        let r = run(task);
        assert!(r.edit("conf.txt", "conf", "conf mine").passed(), "{task}");
        assert!(
            r.edit("notes.txt", "one\n", "one by the worker\n").passed(),
            "{task}"
        );
        assert!(r.bash("git commit -qam mine").passed(), "{task}");
        advance_main(
            &r.slug,
            &[("conf.txt", "conf main\n"), ("notes.txt", NOTES_MAIN)],
        );
        assert!(r.bash("git fetch origin").passed(), "{task}");
        assert!(
            r.bash_exit("git merge --no-edit origin/main", 1).passed(),
            "{task}"
        );
        assert_eq!(r.stop_count(), 0, "{task}");
        let marked = r.read("conf.txt");
        assert!(marked.contains("<<<<<<<"), "{task}: {marked}");
        if how == "Write" {
            assert!(r.write("conf.txt", "conf both\n").passed(), "{task}");
        } else {
            assert!(
                r.edit("conf.txt", &marked, "conf both\n").passed(),
                "{task}"
            );
        }
        assert!(r.bash("git add conf.txt").passed(), "{task}");
        assert!(r.bash("git commit --no-edit").passed(), "{task}");
        assert_eq!(r.stop_count(), 0, "{task}");
        let why = r.push_check();
        if how == "Write" {
            assert_eq!(why, None, "{task}");
        } else {
            let why = why.expect("an Edit of conflict marks is refused");
            assert!(why.contains("conf.txt"), "{task}: {why}");
            assert!(!why.contains("notes.txt"), "{task}: {why}");
        }
    }
}

/// A rebase alone: one that combines nothing passes; one with a conflict finished by Write,
/// `git add`, `git commit --no-edit` and `git rebase --continue` passes with no editor; one that
/// combines both sides' changes of one file is refused at the push (merge instead).
#[test]
fn rebase_onto_the_base() {
    let r = run("r1");
    assert!(r.edit("a.txt", "alpha", "alpha mine").passed());
    assert!(r.bash("git commit -qam mine").passed());
    advance_main(&r.slug, &[("b.txt", "beta on main\n")]);
    assert!(r.bash("git fetch origin").passed());
    assert!(r.bash("git rebase origin/main").passed());
    assert_eq!(r.read("a.txt"), "alpha mine\n");
    assert_eq!(r.push_check(), None);

    let c = run("r2");
    assert!(c.edit("conf.txt", "conf", "conf mine").passed());
    assert!(c.bash("git commit -qam mine").passed());
    advance_main(&c.slug, &[("conf.txt", "conf main\n")]);
    assert!(c.bash("git fetch origin").passed());
    assert!(c.bash_exit("git rebase origin/main", 1).passed());
    assert!(c.write("conf.txt", "conf both\n").passed());
    assert!(c.bash("git add conf.txt").passed());
    assert!(c.bash("git commit --no-edit").passed());
    assert!(c.bash("git rebase --continue").passed());
    assert_eq!(c.stop_count(), 0);
    assert_eq!(c.read("conf.txt"), "conf both\n");
    assert_eq!(c.push_check(), None);

    let m = run("r3");
    assert!(m.edit("notes.txt", "one\n", "one by the worker\n").passed());
    assert!(m.bash("git commit -qam mine").passed());
    advance_main(&m.slug, &[("notes.txt", NOTES_MAIN)]);
    assert!(m.bash("git fetch origin").passed());
    assert!(m.bash("git rebase origin/main").passed());
    assert_eq!(m.stop_count(), 0);
    let why = m.push_check().expect("a file a rebase combined is refused");
    assert!(why.contains("notes.txt"), "{why}");
}

// --- The worker's own history -----------------------------------------------------------------

/// Revert and reset of the worker's own commits, each alone, pass the hook and the push.
#[test]
fn revert_and_reset_of_own_commits() {
    let r = run("h1");
    assert!(r.edit("a.txt", "alpha", "alpha one").passed());
    assert!(r.bash("git commit -qam one").passed());
    assert!(r.edit("b.txt", "beta", "beta two").passed());
    assert!(r.bash("git commit -qam two").passed());
    assert!(r.bash("git revert --no-edit HEAD").passed());
    assert_eq!(r.read("b.txt"), "beta\n");
    assert!(r.bash("git reset -q --hard HEAD~1").passed());
    assert_eq!(r.read("b.txt"), "beta two\n");
    assert!(r.bash(&format!("git reset -q --soft {}", r.base)).passed());
    assert!(r.bash("git commit -qm again").passed());
    assert_eq!(r.stop_count(), 0);
    assert_eq!(r.push_check(), None);
}

/// A kept patch goes out with `git apply -R` alone and back with `git apply` alone.
#[test]
fn a_kept_patch_goes_out_and_back() {
    let r = run("h2");
    assert!(r.edit("a.txt", "alpha", "alpha change").passed());
    assert!(
        r.bash("git diff --binary -- a.txt > .makiba-keep/change.patch")
            .passed()
    );
    assert!(r.bash("git apply -R .makiba-keep/change.patch").passed());
    assert_eq!(r.read("a.txt"), "alpha\n");
    assert!(r.bash("git apply .makiba-keep/change.patch").passed());
    assert_eq!(r.read("a.txt"), "alpha change\n");
    assert!(r.bash("git commit -qam change").passed());
    assert_eq!(r.stop_count(), 0);
    assert_eq!(r.push_check(), None);
}

// --- Formatters and generators ----------------------------------------------------------------

/// A formatter rewriting a tracked file, or a new file a file tool wrote (Issue 2343), is undone;
/// its check form passes, and the change it shows is made with Edit.
#[test]
fn a_formatter_runs_in_its_check_form() {
    let r = run("f1");
    let out = r.bash("rustfmt --edition 2024 fmt.rs");
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.read("fmt.rs"), FMT);
    assert!(
        r.bash_exit("rustfmt --edition 2024 --check fmt.rs", 1)
            .passed()
    );
    assert!(
        r.edit("fmt.rs", "fn  main ( ) { }", "fn main() {}")
            .passed()
    );
    assert!(r.bash("git commit -qam fmt").passed());
    assert_eq!(r.push_check(), None);

    let n = run("f2");
    assert!(n.write("g.rs", FMT).passed());
    let out = n.bash("rustfmt --edition 2024 g.rs");
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("g.rs"), "{}", out.err);
    assert_eq!(n.read("g.rs"), FMT);
    assert!(n.edit("g.rs", "fn  main ( ) { }", "fn main() {}").passed());
    assert!(n.bash("git add g.rs").passed());
    assert!(n.bash("git commit -qm g").passed());
    assert_eq!(n.push_check(), None);
}

/// A generator writing a tracked file is undone; its output goes to $TMPDIR and into place with
/// Write.
#[test]
fn a_generator_writes_into_tmpdir() {
    let r = run("g1");
    let out = r.bash("sh gen.sh generated.txt");
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.read("generated.txt"), "old\n");
    assert!(r.bash("sh gen.sh \"$TMPDIR/generated.txt\"").passed());
    let made = std::fs::read_to_string(r.tmp.join("generated.txt")).unwrap();
    assert!(r.write("generated.txt", &made).passed());
    assert!(r.bash("git commit -qam generated").passed());
    assert_eq!(r.push_check(), None);
}

// --- The words ---------------------------------------------------------------------------------

/// The installed rules name each step's form, in the words this test runs.
#[test]
fn the_installed_rules_name_each_form() {
    root();
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "Take the base in with `git fetch origin`, then `git merge --no-edit origin/<base>` in a \
         Bash call of its own",
        "Run each git step that checks files out of commits (`merge`, `rebase`, `revert`, \
         `reset`, `checkout`, `switch`, `cherry-pick`, `pull`, `am`) and `git apply` of a kept \
         patch alone in its call, with no pipe, no `cd` and no other command",
        "the tracked-files hook refuses such a step joined with anything else before it runs",
        "Where your branch and the base changed the same file, take the base in by that merge, \
         not by a rebase",
        "Resolve a conflict by writing each conflicted file whole with the Write tool, never \
         with Edit",
        "Then `git add <paths>` and `git commit --no-edit`; in a rebase, then `git rebase \
         --continue`, alone",
        "Run a code generator with its output in `$TMPDIR`, and put each file it makes in place \
         with the Write tool",
        "Run a formatter only in its check form (`cargo fmt --all -- --check`",
        "make each change it shows with the Edit tool",
    ] {
        assert!(text.contains(phrase), "the rules do not say: {phrase}");
    }
}
