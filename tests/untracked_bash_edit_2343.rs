//! Issue 2343: a worker's Bash call that changes a new file git does not track yet, which a file
//! tool wrote, is refused by the check after the call (`makiba hook tracked-files`) and the file
//! put back, as a Bash change of a tracked file is; the same Bash calls on a file in the keep folder,
//! or on one git ignores, still run.
//!
//! The harness is a small copy of tests/file_tool_stale_bash_2204.rs's: the built hook driven with
//! the payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree,
//! or the bytes a file tool writes.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// The project: one tracked file, an ignore line for `ignored/`, and a submodule entry `mod`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/ignored/\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        // A gitlink, as a submodule leaves in the index; any commit id serves.
        let first = git(&repo, &["rev-parse", "HEAD"]);
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{first},mod"),
            ],
        );
        git(&repo, &["commit", "-q", "-m", "submodule"]);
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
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

struct Run {
    task: String,
    branch: String,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    ids: AtomicU64,
}

fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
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
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"]);
    Run {
        task: task.into(),
        branch,
        hooks,
        gitdir,
        tree,
        dir,
        home,
        base,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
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

    /// A whole Write call of `content` to `rel`; its folder is made first, as the tool does.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let id = self.id();
        let pre = self.hook(&self.payload("PreToolUse", "Write", &input, &id));
        assert_eq!(pre.code, 0, "the pre-hook of the Write of {rel}: {pre:?}");
        let path = self.tree.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        self.hook(&self.payload("PostToolUse", "Write", &input, &id))
    }

    /// A whole Bash call: its pre-hook (which must pass), the line run in the worktree, its
    /// post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let input = json!({"command": command});
        let id = self.id();
        let pre = self.hook(&self.payload("PreToolUse", "Bash", &input, &id));
        assert_eq!(pre.code, 0, "the pre-hook of {command:?}: {pre:?}");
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
        self.hook(&self.payload("PostToolUse", "Bash", &input, &id))
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.tree.join(rel)).unwrap()
    }

    /// What the push says of the branch's head: `None` when it lets it through.
    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }

    /// Whether a stop of the run stands.
    fn stopped(&self) -> bool {
        !makiba::hooks::tracked_files::stops(&self.dir).is_empty()
    }
}

/// An in-place `sed`: GNU's `-i` takes no suffix word, macOS's `-i` takes one (here empty).
const SED: &str = if cfg!(target_os = "macos") {
    "sed -i '' 's/one/two/' "
} else {
    "sed -i 's/one/two/' "
};

fn python_upper(rel: &str) -> String {
    format!("python3 -c \"p='{rel}'; t=open(p).read(); open(p,'w').write(t.upper())\"")
}

#[test]
fn a_bash_sed_of_a_new_file_the_write_tool_made_is_refused() {
    let r = run("sed");
    let w = r.write("new.txt", "one\n");
    assert_eq!(w.code, 0, "the Write: {w:?}");
    assert!(
        git(&r.tree, &["ls-files", "new.txt"]).is_empty(),
        "untracked"
    );
    let out = r.bash(&format!("{SED}new.txt"));
    assert_eq!(out.code, 2, "the sed is refused: {out:?}");
    assert!(out.err.contains("new.txt"), "{out:?}");
    assert_eq!(r.read("new.txt"), "one\n", "the Write's bytes are back");
    assert!(!r.stopped(), "a refusal, not a stop");
}

#[test]
fn a_python_rewrite_of_a_new_file_the_write_tool_made_is_refused() {
    let r = run("python");
    assert_eq!(r.write("new2.txt", "one\n").code, 0);
    let out = r.bash(&python_upper("new2.txt"));
    assert_eq!(out.code, 2, "the python rewrite is refused: {out:?}");
    assert!(out.err.contains("new2.txt"), "{out:?}");
    assert_eq!(r.read("new2.txt"), "one\n", "the Write's bytes are back");
}

#[test]
fn the_same_bash_edits_of_a_kept_file_run() {
    let r = run("kept");
    let rel = ".makiba-keep/k.txt";
    assert_eq!(r.write(rel, "one\n").code, 0);
    let out = r.bash(&format!("{SED}{rel}"));
    assert_eq!(out.code, 0, "the sed of a kept file runs: {out:?}");
    assert_eq!(r.read(rel), "two\n");
    let out = r.bash(&python_upper(rel));
    assert_eq!(
        out.code, 0,
        "the python rewrite of a kept file runs: {out:?}"
    );
    assert_eq!(r.read(rel), "TWO\n");
}

#[test]
fn a_bash_edit_of_an_ignored_file_the_write_tool_made_runs() {
    let r = run("ignored");
    let rel = "ignored/x.txt";
    assert_eq!(r.write(rel, "one\n").code, 0);
    let out = r.bash(&format!("{SED}{rel}"));
    assert_eq!(out.code, 0, "the sed of an ignored file runs: {out:?}");
    assert_eq!(r.read(rel), "two\n");
}

#[test]
fn a_write_inside_a_submodule_neither_stops_nor_refuses() {
    let r = run("submodule");
    let rel = "mod/x.txt";
    let w = r.write(rel, "one\n");
    assert_eq!(w.code, 0, "the Write: {w:?}");
    let out = r.bash(&format!("{SED}{rel}"));
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!r.stopped(), "no stop of the run");
}

/// Issue 2364: a file made again by Bash once gone is a new file no file tool wrote: refused, and
/// removed.
#[test]
fn a_new_file_removed_and_made_again_by_bash_is_refused() {
    let r = run("again");
    assert_eq!(r.write("gone.txt", "one\n").code, 0);
    let out = r.bash("rm -f gone.txt");
    assert_eq!(out.code, 0, "a removal is accepted: {out:?}");
    let out = r.bash("printf 'made\\n' > gone.txt");
    assert_eq!(
        out.code, 2,
        "a file made again once gone is refused: {out:?}"
    );
    assert!(out.err.contains("gone.txt"), "{out:?}");
    assert!(!r.tree.join("gone.txt").exists(), "and removed");
}

/// An untracked file that was there before the run's first call, which Bash rewrites, is not
/// judged at the call: the push still refuses its bytes.
#[test]
fn a_new_file_bash_made_and_rewrote_is_refused_at_the_push() {
    let r = run("bashmade");
    std::fs::write(r.tree.join("made.txt"), "one\n").unwrap();
    assert_eq!(r.bash(&format!("{SED}made.txt")).code, 0);
    assert_eq!(r.read("made.txt"), "two\n");
    assert_eq!(r.bash("git add made.txt").code, 0);
    assert_eq!(r.bash("git commit -qm made").code, 0);
    let why = r
        .push_check()
        .expect("bytes no file tool wrote are refused at the push");
    assert!(why.contains("made.txt"), "{why}");
}
