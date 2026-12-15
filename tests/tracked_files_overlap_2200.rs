//! Issue 2200, diff review round 1: in a batch a refused call holds, a git-only step is credited
//! with a path's bytes only when no other Bash call ran while it ran. A Bash write made between
//! the git step's pre-hook and its post-hook, which the step's own record would show as its
//! result, is still undone.
//!
//! The built hook is driven with the payloads Claude Code sends, the calls' pre- and post-hooks
//! interleaved as two calls running side by side would have them.

use makiba::daemon::run_repo;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
}

impl Run {
    fn new() -> Run {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Run {
            gitdir,
            tree,
            dir,
            home,
        }
    }

    /// The tracked-files hook on one event of the call `id`: its exit code and standard error.
    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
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

    fn passes(&self, event: &str, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(event, tool, input, id);
        assert_eq!(code, 0, "{event} of {tool} {input}: {err}");
    }

    fn sh(&self, command: &str) {
        let ok = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "{command:?} failed");
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.tree.join("a.txt")).unwrap()
    }
}

#[test]
fn a_write_while_the_git_step_runs_is_still_restored() {
    let r = Run::new();
    // A call another hook refused: its pre-hook ran, no post follows; it holds judging.
    let refused = json!({"command": "git reset --hard origin/main"});
    r.passes("PreToolUse", "Bash", &refused, "toolu_refused");

    let edit = json!({"file_path": r.tree.join("a.txt"), "old_string": "alpha",
                      "new_string": "alpha edited"});
    r.passes("PreToolUse", "Edit", &edit, "toolu_edit");
    std::fs::write(r.tree.join("a.txt"), "alpha edited\n").unwrap();
    r.passes("PostToolUse", "Edit", &edit, "toolu_edit");

    // A git-only step and a Bash write running side by side: the write lands between the git
    // step's pre-hook and its post-hook, and puts back HEAD's bytes, which the git step accepts.
    let reset = json!({"command": "git reset -q -- a.txt"});
    let write = json!({"command": "printf 'alpha\\n' > a.txt"});
    r.passes("PreToolUse", "Bash", &reset, "toolu_reset");
    r.passes("PreToolUse", "Bash", &write, "toolu_write");
    r.sh("printf 'alpha\\n' > a.txt");
    r.sh("git reset -q -- a.txt");
    r.passes("PostToolUse", "Bash", &write, "toolu_write");
    r.passes("PostToolUse", "Bash", &reset, "toolu_reset");

    // The refused call's record goes stale, and the next call judges the batch.
    let f = r.dir.join("inflight/toolu_refused.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
    std::fs::write(&f, v.to_string()).unwrap();
    let (code, err) = r.hook(
        "PreToolUse",
        "Bash",
        &json!({"command": "git status"}),
        "toolu_next",
    );
    assert_eq!(code, 2, "the write is refused: {err}");
    assert!(err.contains("a.txt"), "{err}");
    assert_eq!(r.read(), "alpha edited\n", "the Edit's bytes are put back");
}
