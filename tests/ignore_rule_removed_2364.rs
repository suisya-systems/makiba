//! Issue 2364 (diff review): files git ignored before a file tool removed their ignore rule were
//! there before the batch, not made by it: the check after the call (`makiba hook tracked-files`)
//! leaves them in place, and still removes a file a Bash call makes afterwards; what it cannot
//! tell (such a folder beside a Bash call, a new name that is not UTF-8) stops the run.
//!
//! The harness is a short copy of tests/bash_new_file_apply_2364.rs's: the built hook driven with
//! the payloads Claude Code sends, around a Bash line run by `bash -c` in the worktree, or the
//! bytes a file tool writes.

use makiba::daemon::run_repo;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

fn git(dir: &Path, args: &[&str]) {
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
}

/// The project: one tracked file and ignore lines for `ignored/` and `build/`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/ignored/\n/build/\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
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

#[derive(Debug)]
struct Out {
    code: i32,
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    ids: AtomicU64,
}

fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &tree,
        &format!("makiba/{task}"),
        "main",
        &hooks,
    )
    .unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    Run {
        gitdir,
        tree,
        dir,
        home,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> Out {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        Out {
            code: child.wait().unwrap().code().unwrap_or(-1),
        }
    }

    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    /// A whole Write call of `content` to `rel`.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let id = self.id();
        assert_eq!(self.hook("PreToolUse", "Write", &input, &id).code, 0);
        std::fs::write(self.tree.join(rel), content).unwrap();
        self.hook("PostToolUse", "Write", &input, &id)
    }

    /// A whole Bash call run in the worktree.
    fn bash(&self, command: &str) -> Out {
        let input = json!({"command": command});
        let id = self.id();
        assert_eq!(self.hook("PreToolUse", "Bash", &input, &id).code, 0);
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{command} failed");
        self.hook("PostToolUse", "Bash", &input, &id)
    }

    fn exists(&self, rel: &str) -> bool {
        self.tree.join(rel).exists()
    }

    fn stopped(&self) -> bool {
        !makiba::hooks::tracked_files::stops(&self.dir).is_empty()
    }
}

/// A new file whose name is not UTF-8 cannot be probed or removed by its name: the run stops.
#[test]
fn a_new_file_named_in_other_bytes_stops_the_run() {
    let r = run("oddname");
    assert_eq!(r.bash("true").code, 0);
    let out = r.bash("printf 'x\\n' > $'odd\\xff.txt'");
    assert_eq!(out.code, 2, "{out:?}");
    assert!(r.stopped(), "the run stops");
}

/// A Write that removes an ignore rule while a Bash call runs beside it: a file under the folder
/// git ignored whole may be the call's, or older; nothing is removed, and the run stops.
#[test]
fn a_bash_call_beside_the_removal_of_an_ignore_rule_stops_the_run() {
    let r = run("beside");
    std::fs::create_dir_all(r.tree.join("build")).unwrap();
    std::fs::write(r.tree.join("build/old.o"), "obj\n").unwrap();
    assert_eq!(r.bash("true").code, 0);

    let write = json!({"file_path": r.tree.join(".gitignore"), "content": ""});
    let bash = json!({"command": "printf 'x\\n' > build/new.rs"});
    let (w, b) = (r.id(), r.id());
    assert_eq!(r.hook("PreToolUse", "Write", &write, &w).code, 0);
    assert_eq!(r.hook("PreToolUse", "Bash", &bash, &b).code, 0);
    std::fs::write(r.tree.join(".gitignore"), "").unwrap();
    std::fs::write(r.tree.join("build/new.rs"), "x\n").unwrap();
    r.hook("PostToolUse", "Bash", &bash, &b);
    r.hook("PostToolUse", "Write", &write, &w);
    assert!(r.stopped(), "the run stops");
    assert!(r.exists("build/old.o"), "nothing older is removed");
}

#[test]
fn files_ignored_before_a_write_removed_their_rule_are_kept() {
    let r = run("unignore");
    // There before the run's first call, under ignore rules: a file and a whole folder.
    std::fs::create_dir_all(r.tree.join("ignored")).unwrap();
    std::fs::write(r.tree.join("ignored/old.txt"), "old\n").unwrap();
    std::fs::create_dir_all(r.tree.join("build/deep")).unwrap();
    std::fs::write(r.tree.join("build/deep/out.o"), "obj\n").unwrap();
    assert_eq!(r.bash("true").code, 0);

    let out = r.write(".gitignore", "");
    assert_eq!(out.code, 0, "the Write of the ignore file: {out:?}");
    assert!(r.exists("ignored/old.txt"), "a file ignored before is kept");
    assert!(
        r.exists("build/deep/out.o"),
        "a folder ignored before is kept"
    );
    assert_eq!(r.bash("true").code, 0);
    assert!(r.exists("ignored/old.txt"));
    assert!(r.exists("build/deep/out.o"));

    // A file a Bash call makes now is still removed.
    let out = r.bash("printf 'x\\n' > fresh.txt");
    assert_eq!(out.code, 2, "{out:?}");
    assert!(!r.exists("fresh.txt"));
    assert!(r.exists("ignored/old.txt"));
}
