//! What makibad is told is open when it ends a run's terminal (step S-27): every call the check after
//! a call was asked of and whose end it did not see, each counted for itself, until the check after
//! the next call.
//!
//! The built hook is driven with the payloads an agent's CLI sends.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{calls_ended, open_calls};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    /// Removed when the run is dropped.
    root: tempfile::TempDir,
}

impl Run {
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        Run {
            gitdir,
            tree,
            dir,
            root,
        }
    }

    /// The hook on the Bash call `id` that runs `command`; it must let the call go on.
    fn bash(&self, event: &str, command: &str, id: &str) {
        let (code, err) = self.hook(event, "Bash", json!({"command": command}), id);
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    /// A Write of `a.txt` that fails with other bytes there: its end's exit code, and what is there
    /// after the check.
    fn failed_write(&self, id: &str) -> (i32, String) {
        let file = self.tree.join("a.txt");
        let input = json!({"file_path": file, "content": "asked\n"});
        let (code, err) = self.hook("PreToolUse", "Write", input.clone(), id);
        assert_eq!(code, 0, "{err}");
        std::fs::write(&file, "other\n").unwrap();
        let (code, _) = self.hook("PostToolUseFailure", "Write", input, id);
        (code, std::fs::read_to_string(&file).unwrap())
    }

    fn hook(&self, event: &str, tool: &str, input: Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", self.root.path())
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code().unwrap(), err)
    }

    fn open(&self) -> usize {
        open_calls(&self.dir).len()
    }
}

/// A call in the list counts as a command that runs: what a failed call left is put back. Its
/// terminal's end takes it off the list, after one more check.
#[test]
fn a_call_in_the_list_counts_as_a_command() {
    let r = Run::new();
    r.bash("PreToolUse", "true", "toolu_first");
    r.bash("PostToolUse", "true", "toolu_first");
    let list = r.dir.join("lost");
    std::fs::create_dir_all(&list).unwrap();
    std::fs::write(list.join("l1.json"), r#"{"tool": "Bash"}"#).unwrap();
    assert_eq!(r.failed_write("toolu_a"), (2, "one\n".to_string()));
    calls_ended(&r.dir, &open_calls(&r.dir)).unwrap();
    r.bash("PreToolUse", "true", "toolu_next");
    r.bash("PostToolUse", "true", "toolu_next");
    assert_eq!(r.failed_write("toolu_b"), (0, "other\n".to_string()));
}

/// Two calls begin, and neither end is seen: both are open, whatever their ids, and a relaunch ends
/// both. The check after the next call is the last that counts them.
#[test]
fn each_call_is_open_until_its_terminal_ends() {
    for ids in [["toolu_a", "toolu_b"], ["toolu_a", "toolu_a"]] {
        let r = Run::new();
        r.bash("PreToolUse", "sleep 1", ids[0]);
        r.bash("PreToolUse", "sleep 2", ids[1]);
        assert_eq!(r.open(), 2, "{ids:?}: both calls are open");
        calls_ended(&r.dir, &open_calls(&r.dir)).unwrap();
        r.bash("PreToolUse", "true", "toolu_next");
        r.bash("PostToolUse", "true", "toolu_next");
        assert_eq!(r.open(), 0, "{ids:?}: nothing is open any more");
    }
}
