//! Issue 2365, diff review round 1: a declared generator keeps and certifies only files it may
//! have written. Files that were already in the worktree inside an untracked nested repository
//! (which git lists as one opaque entry, `sub/`) and that a declared generator exposes by removing
//! the nested `.git` are not certified: they are judged as before (removed, the call refused).
//!
//! The harness is a short copy of tests/generator_new_file_2365.rs's: the built hook driven with
//! the payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree.

use makiba::daemon::run_repo;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The declared generator: it removes the nested repository's `.git` and writes nothing else.
const EXPOSE: &str = "sh expose.sh";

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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Run {
    dir: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    home: PathBuf,
}

fn run() -> Run {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(repo.join("expose.sh"), "rm -rf sub/.git\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let state = root.join("state");
    let tree = root.join("workers/p/t");
    let gitdir = run_repo::dir(&state.join("settings"), "t");
    let hooks = state.join("git-hooks");
    run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
    std::fs::create_dir_all(&dir).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    Run {
        dir,
        gitdir,
        tree,
        home,
    }
}

impl Run {
    fn hook(&self, payload: &Value) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("MAKIBA_GENERATORS", json!([EXPOSE]).to_string())
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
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
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn bash(&self, id: &str, command: &str) -> (i32, String) {
        let payload = |event: &str| {
            json!({
                "hook_event_name": event, "tool_name": "Bash",
                "tool_input": {"command": command},
                "tool_use_id": id, "cwd": self.tree, "session_id": "s",
            })
        };
        let pre = self.hook(&payload("PreToolUse"));
        assert_eq!(pre.0, 0, "the pre-hook of {command:?}: {pre:?}");
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{command} failed");
        self.hook(&payload("PostToolUse"))
    }
}

#[test]
fn files_a_generator_exposes_from_a_nested_repository_are_not_certified() {
    let r = run();
    // There before the run's first call: an untracked nested repository holding a file.
    let sub = r.tree.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q"]);
    std::fs::write(sub.join("old.txt"), "old\n").unwrap();
    let out = r.bash("toolu_0", "true");
    assert_eq!(out.0, 0, "{out:?}");

    let out = r.bash("toolu_1", EXPOSE);
    let id = makiba::hooks::tracked_files::blob_id(b"old\n");
    assert!(
        !makiba::hooks::tracked_files::certified(&r.dir)
            .iter()
            .any(|c| c.raw == id || c.clean == id),
        "bytes the generator did not write are not certified: {out:?}"
    );
    assert_eq!(out.0, 2, "judged as before: refused: {out:?}");
    assert!(out.1.contains("sub/old.txt"), "{out:?}");
}
