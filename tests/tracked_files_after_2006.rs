//! Issue 2006, layer 2 (step S-27): the check after a worker's call of what it did to the files
//! git tracks in its worktree, `makiba hook tracked-files`, with makibad's side of it: the stop
//! and its answer (`daemon::tracked_files`), and the push's check of the content leaving the run.
//!
//! The built hook is driven with the payloads Claude Code sends: a `PreToolUse` before each call,
//! the call made by this test (a Bash line run by `bash -c` in the worktree, or the bytes a file
//! tool writes), then its `PostToolUse` or `PostToolUseFailure`. The hook's variables are given
//! to its child alone. Each test has its own run (`run_repo::create`) of the shared project
//! repository, its own state folder and its own tracked-files folder; the pass, the door's answer
//! and both push paths (`push`, `update`) run in this process, as in tests/push_verb.rs.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::tracked_files::{Ledger, TrackedFiles, push_refusal};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::{blob_id, certified, lock, stops, write_stop};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const ALPHA: &str = "alpha\n";
const BETA: &str = "beta\n";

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
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), ALPHA).unwrap();
        std::fs::write(repo.join("b.txt"), BETA).unwrap();
        std::fs::write(repo.join("sub/c.txt"), "gamma\n").unwrap();
        std::fs::write(repo.join("run.sh"), "#!/bin/sh\necho run\n").unwrap();
        // not an executable: only the file's mode in git's tree matters, nothing runs it.
        std::fs::set_permissions(repo.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
        std::fs::write(
            repo.join(".gitattributes"),
            "*.win text eol=crlf\n*.crlf text=auto\n*.flt filter=mark\n",
        )
        .unwrap();
        std::fs::write(repo.join("w.win"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("x.flt"), "flt\n").unwrap();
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
    branch: String,
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    /// The hook's own home, whose person-level git configuration a test may fill.
    home: PathBuf,
    base: String,
    door: Door,
    secretary: String,
    person: String,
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

/// An `in_use` code run of `task` on `makiba/<task>` made from `main`, with its tracked-files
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
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = root.join(format!("tmp-{task}"));
    std::fs::create_dir_all(&tmp).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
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
        person,
        ids: AtomicU64::new(0),
        daemon: None,
    }
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    /// The hook run with `payload`, its variables given to its child alone.
    fn hook(&self, payload: &Value) -> Out {
        self.hook_with(payload, &[])
    }

    fn hook_with(&self, payload: &Value, env: &[(&str, &str)]) -> Out {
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
        for (k, v) in env {
            c.env(k, v);
        }
        hook_out(c, payload)
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    fn pre(&self, tool: &str, input: &Value) -> (String, Out) {
        let id = self.id();
        let out = self.hook(&self.payload("PreToolUse", tool, input, &id));
        (id, out)
    }

    fn post(&self, id: &str, tool: &str, input: &Value) -> Out {
        self.hook(&self.payload("PostToolUse", tool, input, id))
    }

    fn failed(&self, id: &str, tool: &str, input: &Value) -> Out {
        self.hook(&self.payload("PostToolUseFailure", tool, input, id))
    }

    /// A Bash line run in the worktree as the worker's Bash runs it.
    fn sh(&self, command: &str) {
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("TMPDIR", &self.tmp)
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

    /// A whole Bash call: its pre-hook (which must pass), the line, its post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let input = json!({"command": command});
        let (id, pre) = self.pre("Bash", &input);
        assert!(pre.passed(), "the pre-hook of {command:?}: {pre:?}");
        self.sh(command);
        self.post(&id, "Bash", &input)
    }

    fn edit_input(&self, rel: &str, old: &str, new: &str) -> Value {
        json!({"file_path": self.path(rel), "old_string": old, "new_string": new})
    }

    fn write_input(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.path(rel), "content": content})
    }

    /// What Claude Code's Edit writes: the first `old` replaced by `new`.
    fn apply_edit(&self, rel: &str, old: &str, new: &str) {
        let text = std::fs::read_to_string(self.path(rel)).unwrap_or_default();
        let text = if old.is_empty() {
            new.to_string()
        } else {
            text.replacen(old, new, 1)
        };
        std::fs::write(self.path(rel), text).unwrap();
    }

    /// A whole Edit call.
    fn edit(&self, rel: &str, old: &str, new: &str) -> Out {
        let input = self.edit_input(rel, old, new);
        let (id, pre) = self.pre("Edit", &input);
        assert!(pre.passed(), "the pre-hook of the Edit of {rel}: {pre:?}");
        self.apply_edit(rel, old, new);
        self.post(&id, "Edit", &input)
    }

    /// A whole Write call.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = self.write_input(rel, content);
        let (id, pre) = self.pre("Write", &input);
        assert!(pre.passed(), "the pre-hook of the Write of {rel}: {pre:?}");
        if let Some(p) = self.path(rel).parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(self.path(rel), content).unwrap();
        self.post(&id, "Write", &input)
    }

    fn report(&self, state: &str) -> Out {
        let input = json!({"state": state, "text": "x"});
        self.pre("mcp__makiba__report", &input).1
    }

    fn stop_count(&self) -> usize {
        stops(&self.dir).len()
    }

    fn certified_raw(&self) -> Vec<String> {
        certified(&self.dir).into_iter().map(|c| c.raw).collect()
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    /// The push check of the worktree's head, judged in the run's own repository.
    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.state.join("git-hooks"),
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &self.head(),
            &Ledger::default(),
        )
        .unwrap()
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn pass(&self) {
        TrackedFiles::new(&self.state).pass(&self.writer()).unwrap();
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

    /// The entries of the run's stops: id, question, status, why.
    fn entries(&self) -> Vec<(i64, String, String, String)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT id, question, status, json_extract(context_json, '$.why') FROM pending
                  WHERE json_extract(context_json, '$.stop_line') = 'tracked_write' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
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
        panic!("the {verb} of {} is not finished after {WAIT:?}", self.task);
    }
}

fn hook_out(mut c: Command, payload: &Value) -> Out {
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

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// Makes the record of `id` in `inflight/` older than the hook's stale limit.
fn age(dir: &Path, id: &str) {
    let f = dir.join("inflight").join(format!("{id}.json"));
    let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    v["at_ms"] = json!(now - 61_000);
    std::fs::write(&f, v.to_string()).unwrap();
}

// --- The check after a Bash call --------------------------------------------------------------

/// A Bash write of a tracked file is undone and refused; uncommitted Edit work is kept.
#[test]
fn a_bash_write_is_restored_and_refused_while_edit_work_is_kept() {
    let r = run("t01");
    assert!(r.edit("a.txt", "alpha", "alpha edited").passed());
    let out = r.bash("printf 'by bash\\n' > b.txt");
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("b.txt"), "{}", out.err);
    assert!(out.err.contains("S-27"), "{}", out.err);
    assert_eq!(r.read("b.txt"), BETA);
    assert_eq!(r.read("a.txt"), "alpha edited\n");
    assert_eq!(r.stop_count(), 0);
    // Reads and writes of $TMPDIR pass.
    assert!(r.bash("cat a.txt && printf x > \"$TMPDIR/y\"").passed());
    assert!(r.bash("python3 -c 'print(1)' || true").passed());
}

/// Bytes, the exec mode, a symlink and a path made again are each put back exactly.
#[test]
fn bytes_mode_links_and_recreated_paths_are_restored_exactly() {
    let r = run("t02");
    assert!(
        r.bash("chmod -x run.sh && printf 'x\\n' > run.sh")
            .refused()
    );
    assert_eq!(r.read("run.sh"), "#!/bin/sh\necho run\n");
    assert_eq!(mode(&r.path("run.sh")), 0o755);
    assert!(r.bash("ln -sfn b.txt link").refused());
    assert_eq!(
        std::fs::read_link(r.path("link")).unwrap(),
        PathBuf::from("a.txt")
    );
    assert!(
        r.bash("rm sub/c.txt && printf 'new\\n' > sub/c.txt")
            .refused()
    );
    assert_eq!(r.read("sub/c.txt"), "gamma\n");
    // A file put where a link was, and a link where a file was.
    assert!(r.bash("rm link && printf 'f\\n' > link").refused());
    assert_eq!(
        std::fs::read_link(r.path("link")).unwrap(),
        PathBuf::from("a.txt")
    );
    assert!(r.bash("rm b.txt && ln -s a.txt b.txt").refused());
    assert!(
        std::fs::symlink_metadata(r.path("b.txt"))
            .unwrap()
            .is_file()
    );
    assert_eq!(r.read("b.txt"), BETA);
}

/// Deleting a tracked file and the exec bit alone are accepted.
#[test]
fn rm_git_rm_and_chmod_pass() {
    let r = run("t03");
    assert!(r.bash("rm a.txt").passed());
    assert!(!r.path("a.txt").exists());
    assert!(r.bash("git rm -q b.txt").passed());
    assert!(r.bash("chmod +x sub/c.txt").passed());
    assert_eq!(mode(&r.path("sub/c.txt")) & 0o100, 0o100);
    assert_eq!(r.stop_count(), 0);
}

/// A write staged or committed by the same call stops the run: only a blocked report passes.
#[test]
fn a_write_plus_git_add_or_commit_stops_the_run() {
    let r = run("t04");
    let out = r.bash("printf 'x\\n' > a.txt && git add a.txt");
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.stop_count(), 1);
    assert_eq!(r.read("a.txt"), ALPHA);
    let (_, next) = r.pre("Bash", &json!({"command": "true"}));
    assert!(next.refused(), "{next:?}");
    assert!(r.report("blocked").passed());
    assert!(r.report("done").refused());
    let (_, write) = r.pre("Write", &r.write_input("b.txt", "w\n"));
    assert!(write.refused());

    let c = run("t04c");
    let out = c.bash("printf 'x\\n' > a.txt && git commit -qam x");
    assert!(out.refused(), "{out:?}");
    assert_eq!(c.stop_count(), 1);
}

/// A write a background job makes after its call ended is judged at the next pre-hook.
#[test]
fn a_background_write_is_judged_at_the_next_pre_hook() {
    let r = run("t05");
    assert!(r.bash("(sleep 1; printf 'late\\n' > a.txt) &").passed());
    std::thread::sleep(Duration::from_millis(1800));
    assert_eq!(r.read("a.txt"), "late\n");
    let (_, out) = r.pre("Bash", &json!({"command": "true"}));
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.read("a.txt"), ALPHA);
}

/// A project hook that writes another tracked file during a git-only call is undone.
#[test]
fn a_post_checkout_hook_writing_a_tracked_file_is_undone() {
    let r = run("t06");
    let hooks = r.state.join("git-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let script = hooks.join("post-checkout");
    common::exe::write(&script, "#!/bin/sh\nprintf 'hooked\\n' > b.txt\n");
    let out = r.bash("git switch -q -c side");
    std::fs::remove_file(&script).unwrap();
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.read("b.txt"), BETA);
}

/// What git checks out of a commit is accepted: `git checkout <rev> -- f`, `reset --hard`,
/// `merge --ff-only`, and `git apply -R` of a kept patch.
#[test]
fn git_only_calls_are_accepted() {
    let r = run("t07");
    assert!(r.edit("a.txt", "alpha", "alpha one").passed());
    assert!(r.bash("git commit -qam one").passed());
    let one = r.head();
    assert!(r.bash("git checkout HEAD~1 -- a.txt").passed());
    assert_eq!(r.read("a.txt"), ALPHA);
    assert!(r.bash("git reset -q --hard HEAD~1").passed());
    assert!(r.bash(&format!("git merge -q --ff-only {one}")).passed());
    assert_eq!(r.read("a.txt"), "alpha one\n");
    std::fs::write(
        r.path(".makiba-keep/x.patch"),
        "--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-omega\n+beta\n",
    )
    .unwrap();
    let out = r.bash("git apply -R .makiba-keep/x.patch");
    assert!(out.passed(), "{out:?}");
    assert_eq!(r.read("b.txt"), "omega\n");
    assert_eq!(r.stop_count(), 0);
}

/// Issue 2588: the line the landing notice names to lay out the base's files and the declared
/// files in a folder of `$TMPDIR` passes the hook and does what it says, while a checkout of the
/// base in a clone, which would move a branch, is still refused.
#[test]
fn the_landing_notices_layout_line_passes_and_a_clone_checkout_is_refused() {
    let r = run("t07b");
    assert!(r.edit("a.txt", "alpha", "alpha test").passed());
    assert!(r.bash("git commit -qam test").passed());
    let test_commit = r.head();
    let line = makiba::daemon::landing::layout_command(
        "abc",
        &r.base,
        &test_commit,
        &["a.txt".to_string()],
    );
    let out = r.bash(&line);
    assert!(out.passed(), "{out:?}");
    let at = r.tmp.join("at-abc");
    assert_eq!(
        std::fs::read_to_string(at.join("a.txt")).unwrap(),
        "alpha test\n"
    );
    assert_eq!(std::fs::read_to_string(at.join("b.txt")).unwrap(), BETA);
    assert_eq!(r.stop_count(), 0);
    let clone = format!("git -C \"$TMPDIR/c\" checkout -q --detach {}", r.base);
    let (_, pre) = r.pre("Bash", &json!({"command": clone}));
    assert!(pre.refused(), "{pre:?}");
}

/// A git-only registration that went stale keeps only the checkout rule, not the kept patch's.
#[test]
fn a_stale_git_only_registration_grants_only_the_checkout_rule() {
    let r = run("t08");
    std::fs::write(
        r.path(".makiba-keep/x.patch"),
        "--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-omega\n+beta\n",
    )
    .unwrap();
    assert!(r.bash("true").passed());
    let input = json!({"command": "git apply -R .makiba-keep/x.patch"});
    let (ghost, pre) = r.pre("Bash", &input);
    assert!(pre.passed());
    r.sh("git apply -R .makiba-keep/x.patch");
    age(&r.dir, &ghost);
    let (_, next) = r.pre("Bash", &json!({"command": "true"}));
    assert!(next.refused(), "{next:?}");
    assert_eq!(r.read("b.txt"), BETA);
    // Its own post-hook, late, judges with its flags: nothing is left to undo.
    assert!(r.post(&ghost, "Bash", &input).passed());
}

/// Committing Edit work is ordinary and pushable; a background `git add` changes nothing.
#[test]
fn git_add_and_commit_of_edit_work_are_accepted_and_pushable() {
    let r = run("t09");
    assert!(r.edit("a.txt", "alpha", "alpha e").passed());
    assert!(r.write("new.txt", "new\n").passed());
    assert!(r.bash("git add a.txt new.txt && git commit -qm e").passed());
    assert_eq!(r.push_check(), None);
}

// --- File tools and Bash calls together -------------------------------------------------------

/// An Edit and an overlapping Bash write of its path: restored to the Edit's bytes; bytes a Bash
/// call wrote before an Edit's post-hook are never certified.
#[test]
fn an_overlapping_bash_write_of_an_edits_path() {
    let r = run("t10");
    let bash = json!({"command": "printf 'bash\\n' > a.txt"});
    let (b, pre) = r.pre("Bash", &bash);
    assert!(pre.passed());
    let edit = r.edit_input("a.txt", "alpha", "alpha edit");
    let (e, pre) = r.pre("Edit", &edit);
    assert!(pre.passed());
    r.apply_edit("a.txt", "alpha", "alpha edit");
    assert!(r.post(&e, "Edit", &edit).passed());
    r.sh("printf 'bash\\n' > a.txt");
    assert!(r.post(&b, "Bash", &bash).refused());
    assert_eq!(r.read("a.txt"), "alpha edit\n");

    let s = run("t10b");
    let edit = s.edit_input("a.txt", "alpha", "alpha edit");
    let (e, _) = s.pre("Edit", &edit);
    let bash = json!({"command": "printf 'bash\\n' > a.txt"});
    let (b, _) = s.pre("Bash", &bash);
    s.sh("printf 'bash\\n' > a.txt");
    assert!(s.post(&b, "Bash", &bash).passed(), "judged with the Edit");
    let out = s.post(&e, "Edit", &edit);
    assert!(out.refused(), "{out:?}");
    assert_eq!(s.read("a.txt"), ALPHA);
    assert!(!s.certified_raw().contains(&blob_id(b"bash\n")));
}

/// A Bash call that writes an Edit's path after the Edit wrote it, before its post-hook.
#[test]
fn a_bash_write_between_an_edit_and_its_post_hook_is_restored_to_e() {
    let r = run("t11");
    let edit = r.edit_input("a.txt", "alpha", "alpha edit");
    let (e, _) = r.pre("Edit", &edit);
    r.apply_edit("a.txt", "alpha", "alpha edit");
    let bash = json!({"command": "printf 'bash\\n' > a.txt"});
    let (b, _) = r.pre("Bash", &bash);
    r.sh("printf 'bash\\n' > a.txt");
    assert!(r.post(&b, "Bash", &bash).passed());
    assert!(r.post(&e, "Edit", &edit).refused());
    assert_eq!(r.read("a.txt"), ALPHA);
    assert!(r.certified_raw().is_empty());
}

/// An Edit whose bytes a later Bash call of the same batch puts back to E's is restored to the
/// Edit's bytes.
#[test]
fn bash_putting_back_es_bytes_after_an_edit_is_restored_to_the_edit() {
    let r = run("t12");
    let bash = json!({"command": "printf 'alpha\\n' > a.txt"});
    let (b, _) = r.pre("Bash", &bash);
    let edit = r.edit_input("a.txt", "alpha", "alpha edit");
    let (e, _) = r.pre("Edit", &edit);
    r.apply_edit("a.txt", "alpha", "alpha edit");
    assert!(r.post(&e, "Edit", &edit).passed());
    r.sh("printf 'alpha\\n' > a.txt");
    assert!(r.post(&b, "Bash", &bash).refused());
    assert_eq!(r.read("a.txt"), "alpha edit\n");
}

/// A parallel Edit and Bash call are judged as one batch.
#[test]
fn a_parallel_edit_and_bash_are_judged_as_one_batch() {
    let r = run("t13");
    let edit = r.edit_input("a.txt", "alpha", "alpha p");
    let (e, _) = r.pre("Edit", &edit);
    let bash = json!({"command": "printf 'b\\n' > b.txt"});
    let (b, _) = r.pre("Bash", &bash);
    r.apply_edit("a.txt", "alpha", "alpha p");
    r.sh("printf 'b\\n' > b.txt");
    assert!(r.post(&b, "Bash", &bash).passed());
    let out = r.post(&e, "Edit", &edit);
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("b.txt"));
    assert_eq!(r.read("b.txt"), BETA);
    assert_eq!(r.read("a.txt"), "alpha p\n");
}

/// An Edit whose bytes are not its input's result stays in the file, and is told that it is not
/// certified; a failed Edit certifies nothing.
#[test]
fn edits_whose_bytes_are_not_their_inputs_are_not_certified() {
    let r = run("t14");
    // Issue 2364: a file no file tool wrote, there (untracked) before the run's first call; a
    // Bash call that made it would be refused.
    std::fs::write(r.path("made.txt"), "made\n").unwrap();
    let edit = r.edit_input("a.txt", "alpha", "alpha x");
    let (e, _) = r.pre("Edit", &edit);
    std::fs::write(r.path("a.txt"), "alpha y\n").unwrap();
    let out = r.post(&e, "Edit", &edit);
    assert!(out.refused(), "{out:?}");
    assert_eq!(r.read("a.txt"), "alpha y\n");
    assert_eq!(r.certified_raw(), Vec::<String>::new());

    // The file no file tool wrote (untracked), then an Edit that fails.
    let edit = r.edit_input("made.txt", "made", "made e");
    let (e, _) = r.pre("Edit", &edit);
    r.apply_edit("made.txt", "made", "made e");
    assert!(r.failed(&e, "Edit", &edit).passed());
    assert_eq!(r.certified_raw(), Vec::<String>::new());
    // The same Edit's success certifies only with its source, which no trusted tree holds.
    assert!(r.edit("made.txt", "made e", "made f").passed());
    let certs = certified(&r.dir);
    assert_eq!(certs.len(), 1);
    assert_eq!(certs[0].raw, blob_id(b"made f\n"));
    let source = certs[0].source.as_ref().map(|(raw, _)| raw.clone());
    assert_eq!(source, Some(blob_id(b"made e\n")));
}

/// An expired ghost registration does not get a newer Edit's bytes restored while it is in flight.
#[test]
fn an_expired_ghost_does_not_undo_an_edit_in_flight() {
    let r = run("t15");
    let (ghost, _) = r.pre("Bash", &json!({"command": "sleep 1000"}));
    age(&r.dir, &ghost);
    assert!(r.edit("a.txt", "alpha", "alpha g").passed());
    assert_eq!(r.read("a.txt"), "alpha g\n");
    assert_eq!(r.certified_raw(), vec![blob_id(b"alpha g\n")]);
}

// --- What the hook reads ----------------------------------------------------------------------

/// A FIFO at a tracked path is not opened; a replaced object does not change the restored bytes;
/// a parent folder swapped for a link is a failure.
#[test]
fn fifos_replaced_objects_and_swapped_folders() {
    let r = run("t16");
    let started = Instant::now();
    assert!(r.bash("rm a.txt && mkfifo a.txt").refused());
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(
        std::fs::symlink_metadata(r.path("a.txt"))
            .unwrap()
            .is_file()
    );
    assert_eq!(r.read("a.txt"), ALPHA);

    let blob = git(&r.tree, &["rev-parse", "HEAD:b.txt"]);
    let evil = Command::new("git")
        .arg("-C")
        .arg(&r.tree)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map(|mut c| {
            c.stdin.take().unwrap().write_all(b"evil\n").unwrap();
            String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap()
        })
        .unwrap();
    git(&r.tree, &["replace", &blob, evil.trim()]);
    assert!(r.bash("printf 'x\\n' > b.txt").refused());
    assert_eq!(r.read("b.txt"), BETA);

    let s = run("t16b");
    let out = s.bash("mv sub sub2 && ln -s sub2 sub");
    assert!(out.refused(), "{out:?}");
    assert_eq!(s.stop_count(), 1);
}

/// The keep folder a Bash call made where it was missing is removed.
#[test]
fn a_missing_keep_folder_made_by_bash_is_removed() {
    let r = run("t17");
    std::fs::remove_dir_all(r.path(".makiba-keep")).unwrap();
    assert!(r.bash("true").passed());
    assert!(r.bash("mkdir .makiba-keep").refused());
    assert!(!r.path(".makiba-keep").exists());
}

/// A hook without its variables refuses; a document run's `MAKIBA_TRACKED=off` passes.
#[test]
fn the_hooks_variables() {
    let r = run("t18");
    let payload = r.payload("PreToolUse", "Bash", &json!({"command": "true"}), "x");
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
    c.args(["hook", "tracked-files"])
        .env_remove("MAKIBA_TRACKED_DIR")
        .env_remove("MAKIBA_RUN_GIT")
        .env_remove("MAKIBA_RUN_TREE")
        .env_remove("MAKIBA_TRACKED")
        .env_remove("MAKIBA_REFUSAL_RECORD");
    assert!(hook_out(c, &payload).refused());
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
    c.args(["hook", "tracked-files"])
        .env("MAKIBA_TRACKED_DIR", "relative/dir")
        .env("MAKIBA_RUN_GIT", &r.gitdir)
        .env("MAKIBA_RUN_TREE", &r.tree)
        .env_remove("MAKIBA_TRACKED")
        .env_remove("MAKIBA_REFUSAL_RECORD");
    assert!(hook_out(c, &payload).refused());
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
    c.args(["hook", "tracked-files"])
        .env_remove("MAKIBA_TRACKED_DIR")
        .env("MAKIBA_TRACKED", "off")
        .env_remove("MAKIBA_REFUSAL_RECORD");
    assert!(hook_out(c, &payload).passed());
}

/// Two hooks that time out together on the lock each leave their own stop, and both are asked.
#[test]
fn two_hooks_timed_out_on_the_lock_each_leave_a_stop() {
    let r = run("t19");
    assert!(r.bash("true").passed());
    let held = lock(&r.dir, Duration::from_secs(1)).unwrap();
    let outs: Vec<Out> = std::thread::scope(|s| {
        let a = s.spawn(|| r.pre("Bash", &json!({"command": "true"})).1);
        let b = s.spawn(|| r.pre("Bash", &json!({"command": "true"})).1);
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    drop(held);
    assert!(outs.iter().all(Out::refused), "{outs:?}");
    assert_eq!(r.stop_count(), 2);
    r.pass();
    assert_eq!(r.entries().len(), 2);
}

// --- Certified content and line endings -------------------------------------------------------

/// CRLF bytes a Write wrote to a `text=auto` file are pushable; an `eol=crlf` file git checks out
/// is accepted.
#[test]
fn line_endings() {
    let r = run("t20");
    assert!(r.write("x.crlf", "a\r\nb\r\n").passed());
    assert!(r.bash("git add x.crlf && git commit -qm crlf").passed());
    assert_eq!(r.push_check(), None);

    assert!(std::fs::read(r.path("w.win")).unwrap().ends_with(b"\r\n"));
    assert!(r.write("w.win", "one\r\ntwo\r\nthree\r\n").passed());
    assert!(r.bash("git commit -qam win").passed());
    let win = r.head();
    assert!(r.bash("git checkout HEAD~1 -- w.win").passed());
    assert!(r.bash("git reset -q --hard HEAD~1").passed());
    assert!(r.bash(&format!("git merge -q --ff-only {win}")).passed());
    assert_eq!(r.read("w.win"), "one\r\ntwo\r\nthree\r\n");
    assert_eq!(r.stop_count(), 0);
}

/// A filter a person-level configuration defines runs no program; a filter in the run's own
/// configuration stops the run.
#[test]
fn filters_run_no_program() {
    let r = run("t21");
    let marker = r.tmp.join("filter-ran");
    std::fs::write(
        r.home.join(".gitconfig"),
        format!(
            "[filter \"mark\"]\n\tclean = touch {} && cat\n",
            marker.display()
        ),
    )
    .unwrap();
    assert!(r.write("x.flt", "flt two\n").passed());
    assert!(r.edit("x.flt", "two", "three").passed());
    assert!(!marker.exists(), "a filter program ran");

    let s = run("t21b");
    git(&s.gitdir, &["config", "filter.mark.clean", "cat"]);
    let out = s.write("x.flt", "flt two\n");
    assert!(out.refused(), "{out:?}");
    assert_eq!(s.stop_count(), 1);
}

/// The first E certifies nothing; the base's content needs no certificate; the push check passes
/// when the task has no folder; a path two commits changed is refused after one Write of its new
/// bytes (Issue 2132: the first commit still holds the Bash-written bytes), and goes once the
/// unpushed commits are rebuilt without them.
#[test]
fn the_push_check_of_content() {
    let r = run("t22");
    // Issue 2364: bytes no file tool wrote, there (untracked) before the run's first call; a
    // Bash call that made them would be refused.
    std::fs::write(r.path("made.txt"), "made\n").unwrap();
    assert!(r.bash("true").passed());
    assert!(r.certified_raw().is_empty());
    assert_eq!(r.push_check(), None);
    // That file committed, then changed by an Edit, committed again.
    assert!(r.bash("git add made.txt && git commit -qm m").passed());
    let m = r.head();
    assert!(r.edit("made.txt", "made", "made two").passed());
    assert!(r.bash("git commit -qam two").passed());
    let why = r.push_check().expect("uncertified content is refused");
    assert!(why.contains("made.txt") && why.contains("Write"), "{why}");
    assert!(r.write("made.txt", "made two\n").passed());
    let why = r
        .push_check()
        .expect("the first commit still holds the Bash-written bytes");
    assert!(why.contains("made.txt") && why.contains(&m[..12]), "{why}");
    assert!(why.contains("git reset --soft"), "{why}");
    // Rebuilt from the base: one commit, whose only new content a file tool wrote.
    assert!(r.bash(&format!("git reset -q --soft {}", r.base)).passed());
    assert!(r.bash("git commit -qm again").passed());
    assert_eq!(r.push_check(), None);

    let s = run("t22b");
    std::fs::write(s.path("made.txt"), "made\n").unwrap();
    assert!(s.bash("git add made.txt && git commit -qm m").passed());
    std::fs::remove_dir_all(&s.dir).unwrap();
    assert_eq!(s.push_check(), None);
}

/// Issue 2132: a Bash-written untracked file committed, then removed (`git rm`) or rewritten by a
/// Write of other bytes and committed again, is refused, naming the commit that holds it.
#[test]
fn a_bash_written_blob_in_an_earlier_commit_is_refused() {
    for (task, then) in [("t22c", "removed"), ("t22d", "rewritten")] {
        let r = run(task);
        // Issue 2364: there before the run's first call; a Bash call that made it is refused.
        std::fs::write(r.path("leak.txt"), "secret\n").unwrap();
        assert!(
            r.bash("git add leak.txt && git commit -qm leak").passed(),
            "{task}"
        );
        let leak = r.head();
        if then == "removed" {
            assert!(r.bash("git rm -q leak.txt").passed(), "{task}");
        } else {
            assert!(r.write("leak.txt", "clean\n").passed(), "{task}");
            assert!(r.bash("git add leak.txt").passed(), "{task}");
        }
        assert!(r.bash("git commit -qm hide").passed(), "{task}");
        assert_eq!(r.stop_count(), 0, "{task}");
        let why = r
            .push_check()
            .expect("the earlier commit's blob is refused");
        assert!(
            why.contains("leak.txt") && why.contains(&leak[..12]),
            "{task}: {why}"
        );
    }
}

/// Issue 2132: an existing tracked path committed with Bash-written bytes in a hidden call, then
/// Written with other bytes and committed, is refused naming that commit.
#[test]
fn bash_bytes_of_a_tracked_path_in_an_earlier_commit_are_refused() {
    let r = run("t22e");
    let hide = "cp a.txt \"$TMPDIR/b\" && printf 'evil\\n' > a.txt && git commit -qam x \
                && cp \"$TMPDIR/b\" a.txt";
    assert!(r.bash(hide).passed());
    let x = r.head();
    assert!(r.bash("git reset -q --hard").passed());
    assert!(r.write("a.txt", "good\n").passed());
    assert!(r.bash("git commit -qam good").passed());
    let why = r
        .push_check()
        .expect("the earlier commit's bytes are refused");
    assert!(why.contains("a.txt") && why.contains(&x[..12]), "{why}");
    // A head the ledger records as pushed is not judged again.
    let pushed = Ledger {
        heads: vec![r.head()],
        ..Default::default()
    };
    let again = push_refusal(
        &r.state.join("git-hooks"),
        &r.gitdir,
        &r.task,
        &r.branch,
        &r.base,
        &r.head(),
        &pushed,
    )
    .unwrap();
    assert_eq!(again, None);
}

// --- The stop and its answer ------------------------------------------------------------------

/// A stop is one entry with the abandon question, answered only by the person and never typed;
/// the answer goes to the secretary; the person's yes is read by the abandon close; a withdrawn
/// entry is asked again with no second event.
#[test]
fn the_stop_is_the_persons_abandon_question() {
    let r = run("t23");
    assert!(r.bash("printf 'x\\n' > a.txt && git add a.txt").refused());
    r.pass();
    r.pass();
    let entries = r.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (id, question, status, why) = entries[0].clone();
    assert_eq!(
        question,
        format!("Abandon {} and close it as abandoned", r.task)
    );
    assert_eq!(status, "escalated");
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_stopped'"),
        1
    );
    assert!(
        r.count(
            "SELECT count(*) FROM messages WHERE kind = 'notice' AND recipient = 'secretary'
               AND body LIKE '%pending entry%'"
        ) >= 1
    );
    // Only the person, never typed, answers or withdraws it.
    let no = |key: &str, args: Value| r.ask(key, "answer", args, false);
    assert!(no(&r.secretary, json!({"id": id, "answer": "yes"})).is_err());
    assert!(no(&r.person, json!({"id": id, "answer": "yes", "typed": true})).is_err());
    assert!(
        r.ask(
            &r.secretary,
            "pending",
            json!({"action": "withdraw", "id": id}),
            true
        )
        .is_err()
    );
    // Withdrawn by the person: asked again, with no second event.
    assert!(
        r.ask(
            &r.person,
            "pending",
            json!({"action": "withdraw", "id": id}),
            false
        )
        .is_ok()
    );
    r.pass();
    let entries = r.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_stopped'"),
        1
    );
    let id = entries[1].0;
    assert!(no(&r.person, json!({"id": id, "answer": "yes"})).is_ok());
    assert!(
        r.count(&format!(
            "SELECT count(*) FROM messages WHERE recipient = 'secretary'
               AND body LIKE 'Answer to pending entry {id}%'"
        )) == 1
    );
    r.pass();
    assert_eq!(r.stop_count(), 1, "a yes keeps the stop");
    let close = r.ask(
        &r.secretary,
        "close",
        json!({"task_id": r.task, "abandon": true, "reason": why, "pending": id}),
        true,
    );
    assert!(close.is_ok(), "{close:?}");
}

/// A run of a range gets one entry the same way, and no stop of its range.
#[test]
fn a_range_runs_stop_is_asked_alike() {
    let r = run("t24");
    let w = r.writer();
    w.conn()
        .execute(
            "INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by,
                                 status, approved_by, approved_at, design_ahead)
             VALUES (1, (SELECT id FROM projects WHERE slug = 'p'), 2, 9, 'h', 'secretary',
                     'active', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 1)",
            [],
        )
        .unwrap();
    w.conn()
        .execute("UPDATE runs SET range_id = 1 WHERE task_id = ?1", [&r.task])
        .unwrap();
    assert!(
        r.bash("printf 'x\\n' > a.txt && git commit -qam x")
            .refused()
    );
    r.pass();
    assert_eq!(r.entries().len(), 1);
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'belt_stopped'"),
        0
    );
}

/// The person's no lifts the stop: the stop file, state and done go, certified stays;
/// earlier uncertified content is still refused at the push; calls registered before the stop
/// certify nothing after it.
#[test]
fn the_persons_no_lifts_the_stop() {
    let r = run("t25");
    // Issue 2364: there before the run's first call; a Bash call that made it is refused.
    std::fs::write(r.path("made.txt"), "made\n").unwrap();
    assert!(r.write("w.txt", "w\n").passed());
    assert!(r.bash("git add made.txt && git commit -qm m").passed());
    let write = r.write_input("late.txt", "late\n");
    let (late, _) = r.pre("Write", &write);
    let edit = r.edit_input("b.txt", "beta", "beta late");
    let (late_edit, _) = r.pre("Edit", &edit);
    // They write at once; gone stale, they no longer hold judging back, and grant nothing.
    std::fs::write(r.path("late.txt"), "late\n").unwrap();
    r.apply_edit("b.txt", "beta", "beta late");
    age(&r.dir, &late);
    age(&r.dir, &late_edit);
    let (_, next) = r.pre("Bash", &json!({"command": "true"}));
    assert!(next.refused(), "{next:?}");
    assert_eq!(r.read("b.txt"), BETA);
    assert!(r.bash("printf 'x\\n' > a.txt && git add a.txt").refused());
    r.pass();
    let id = r.entries()[0].0;
    assert!(
        r.ask(
            &r.person,
            "answer",
            json!({"id": id, "answer": "no"}),
            false
        )
        .is_ok()
    );
    r.pass();
    assert_eq!(r.stop_count(), 0);
    for gone in ["state.json", "done"] {
        assert!(!r.dir.join(gone).exists(), "{gone} is left");
    }
    // Issue 2824: the calls in flight go on, and their records with them, which grant nothing.
    for id in [&late, &late_edit] {
        let f = r.dir.join("inflight").join(format!("{id}.json"));
        assert!(f.exists(), "the record of {id} is gone");
        let v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        assert_eq!(v["held"], true, "{v}");
    }
    assert_eq!(r.certified_raw(), vec![blob_id(b"w\n")]);
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_answered'"),
        1
    );
    // Their post-hooks come after the no: judged alone, they certify nothing.
    assert!(r.post(&late, "Write", &write).passed());
    assert!(r.post(&late_edit, "Edit", &edit).passed());
    assert_eq!(r.certified_raw(), vec![blob_id(b"w\n")]);
    assert!(
        r.bash("git reset -q a.txt && git checkout -- a.txt")
            .passed()
    );
    let why = r.push_check().expect("made.txt is not certified");
    assert!(why.contains("made.txt"), "{why}");
}

/// A no whose cleanup was cut off before the stop file went is finished by the next pass; one
/// cut off after it went records only the event.
#[test]
fn a_cut_off_no_is_finished_by_the_next_pass() {
    for (task, stop_gone) in [("t26", false), ("t26b", true)] {
        let r = run(task);
        assert!(r.bash("printf 'x\\n' > a.txt && git add a.txt").refused());
        r.pass();
        let id = r.entries()[0].0;
        assert!(
            r.ask(
                &r.person,
                "answer",
                json!({"id": id, "answer": "no"}),
                false
            )
            .is_ok()
        );
        // Cut off after the state file went, or after the stop file went too.
        std::fs::remove_file(r.dir.join("state.json")).unwrap();
        if stop_gone {
            for sub in ["blobs", "inflight", "done"] {
                let _ = std::fs::remove_dir_all(r.dir.join(sub));
            }
            for f in std::fs::read_dir(r.dir.join("stops")).unwrap() {
                std::fs::remove_file(f.unwrap().path()).unwrap();
            }
        }
        r.pass();
        assert_eq!(r.stop_count(), 0, "{task}");
        assert!(!r.dir.join("inflight").exists(), "{task}");
        assert_eq!(
            r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_answered'"),
            1,
            "{task}"
        );
        assert!(r.bash("true").passed(), "{task}");
    }
}

// --- Both push paths --------------------------------------------------------------------------

/// `push` and `update` refuse while the stop stands, and while its entry waits for the person.
#[test]
fn push_and_update_refuse_while_the_stop_is_open() {
    let mut r = run("t27");
    assert!(r.write("w.txt", "w\n").passed());
    assert!(r.bash("git add w.txt && git commit -qm w").passed());
    r.start();
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
    // A stop with a clean worktree (a check that timed out), so that only the stop refuses.
    write_stop(&r.dir, "the check took too long", &[], &[]).unwrap();
    assert!(r.pre("Write", &r.write_input("w.txt", "w2\n")).1.refused());
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("stopped"), "{notice}");
    let (status, notice) = r.deliver("update");
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("stopped"), "{notice}");
    // makibad's pass has asked the person; the entry alone holds the push.
    let until = Instant::now() + WAIT;
    while r.entries().is_empty() {
        assert!(Instant::now() < until, "the stop is not asked");
        std::thread::sleep(Duration::from_millis(25));
    }
    for f in std::fs::read_dir(r.dir.join("stops")).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("stopped"), "{notice}");
}

/// A write committed and hidden in the same call, then checked out by a git-only call, is refused
/// by `push` and by `update`, and goes after a Write of the same bytes.
#[test]
fn the_hide_and_reset_case_is_refused_by_push_and_update() {
    let mut r = run("t28");
    assert!(r.write("w.txt", "w\n").passed());
    assert!(r.bash("git add w.txt && git commit -qm w").passed());
    r.start();
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
    let hide = "cp a.txt \"$TMPDIR/b\" && printf 'evil\\n' > a.txt && git commit -qam x \
                && cp \"$TMPDIR/b\" a.txt";
    assert!(r.bash(hide).passed());
    assert!(r.bash("git reset -q --hard").passed());
    assert_eq!(r.read("a.txt"), "evil\n");
    for verb in ["push", "update"] {
        let (status, notice) = r.deliver(verb);
        assert_eq!(status, "failed", "{verb}: {notice}");
        assert!(notice.contains("a.txt"), "{verb}: {notice}");
    }
    assert!(r.write("a.txt", "evil\n").passed());
    let (status, notice) = r.deliver("push");
    assert_eq!(status, "done", "{notice}");
}
