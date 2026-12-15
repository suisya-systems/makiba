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
        self.run_hook("tracked-files", event, tool, input, id)
    }

    /// The built `makiba hook <name>` on one event of the call `id`, with the run's variables.
    fn run_hook(
        &self,
        name: &str,
        event: &str,
        tool: &str,
        input: &Value,
        id: &str,
    ) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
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

    /// The record of the call `id` made older than the stale limit.
    fn age(&self, id: &str) {
        let f = self.dir.join("inflight").join(format!("{id}.json"));
        let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// The pre-hook of a harmless next call, where a held batch is judged.
    fn next(&self) -> (i32, String) {
        self.hook(
            "PreToolUse",
            "Bash",
            &json!({"command": "git status"}),
            "toolu_next",
        )
    }

    /// An Edit of a.txt from `old` to `new`, whole.
    fn edit(&self, old: &str, new: &str) {
        let edit = json!({"file_path": self.tree.join("a.txt"), "old_string": old,
                          "new_string": new});
        self.passes("PreToolUse", "Edit", &edit, "toolu_edit");
        let text = self.read().replacen(old, new, 1);
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
        self.passes("PostToolUse", "Edit", &edit, "toolu_edit");
    }

    /// A whole Bash call of `command`, run in the worktree.
    fn bash(&self, command: &str, id: &str) {
        let input = json!({"command": command});
        self.passes("PreToolUse", "Bash", &input, id);
        self.sh(command);
        self.passes("PostToolUse", "Bash", &input, id);
    }
}

/// Diff review round 2: a call that started before the git step and has not posted, with no mark
/// that a hook refused it, may still be running and writing; the git step is not credited.
#[test]
fn an_unfinished_call_from_before_the_git_step_is_not_credited() {
    let r = Run::new();
    // A call still running: its pre-hook ran, it is not marked refused, and it has not posted.
    let running = json!({"command": "sleep 600"});
    r.passes("PreToolUse", "Bash", &running, "toolu_running");
    r.edit("alpha", "alpha edited");
    // The running call writes HEAD's bytes while the git step runs.
    let reset = json!({"command": "git reset -q -- a.txt"});
    r.passes("PreToolUse", "Bash", &reset, "toolu_reset");
    std::fs::write(r.tree.join("a.txt"), "alpha\n").unwrap();
    r.sh("git reset -q -- a.txt");
    r.passes("PostToolUse", "Bash", &reset, "toolu_reset");
    r.age("toolu_running");
    let (code, err) = r.next();
    assert_eq!(code, 2, "the write is refused: {err}");
    assert!(err.contains("a.txt"), "{err}");
    assert_eq!(r.read(), "alpha edited\n", "the Edit's bytes are put back");
}

/// A call another hook refused is marked by that hook's refusal, and its record is then no call
/// that may have written: a git step after it is credited, and the batch it held ends with no
/// refusal.
#[test]
fn a_call_a_hook_refused_is_marked_and_not_counted() {
    let r = Run::new();
    std::fs::write(
        r.tree.join(".makiba-keep/p.patch"),
        "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-alpha\n+alpha edited\n",
    )
    .unwrap();
    let refused = json!({"command": "git reset --hard origin/main"});
    let (code, _) = r.run_hook(
        "deny-dangerous-git",
        "PreToolUse",
        "Bash",
        &refused,
        "toolu_refused",
    );
    assert_eq!(code, 2, "deny-dangerous-git refuses the call");
    assert!(
        r.dir.join("refused/toolu_refused").exists(),
        "the refusal marks the call"
    );
    r.passes("PreToolUse", "Bash", &refused, "toolu_refused");
    r.edit("alpha", "alpha edited");
    r.bash("git apply -R .makiba-keep/p.patch", "toolu_apply");
    assert_eq!(r.read(), "alpha\n");
    r.age("toolu_refused");
    let (code, err) = r.next();
    assert_eq!(code, 0, "the held batch passes: {err}");
    assert_eq!(r.read(), "alpha\n");
}

/// A call auto mode refused is marked by the worker's PermissionDenied hook.
#[test]
fn a_call_auto_mode_refused_is_marked() {
    let r = Run::new();
    let (code, _) = r.run_hook(
        "auto-refused",
        "PermissionDenied",
        "Bash",
        &json!({"command": "git status"}),
        "toolu_auto",
    );
    assert_eq!(code, 0);
    assert!(r.dir.join("refused/toolu_auto").exists());
}

/// A refusal after a call ran (a post-hook's) marks nothing: the call did run.
#[test]
fn a_refusal_after_the_call_marks_nothing() {
    let r = Run::new();
    let write = json!({"command": "printf 'x\\n' > a.txt"});
    r.passes("PreToolUse", "Bash", &write, "toolu_write");
    r.sh("printf 'x\\n' > a.txt");
    let (code, _) = r.hook("PostToolUse", "Bash", &write, "toolu_write");
    assert_eq!(code, 2, "the write is refused");
    assert!(!r.dir.join("refused/toolu_write").exists());
    assert_eq!(r.read(), "alpha\n");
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

/// Diff review round 3: a call still running, whose stale record an earlier batch already
/// judged, still counts beside a git step of a later batch.
#[test]
fn a_call_still_running_from_an_earlier_batch_is_not_credited() {
    let r = Run::new();
    let running = json!({"command": "sleep 600"});
    r.passes("PreToolUse", "Bash", &running, "toolu_running");
    r.age("toolu_running");
    // A batch is judged with the running call stale in it.
    let (code, err) = r.next();
    assert_eq!(code, 0, "{err}");
    r.passes(
        "PostToolUse",
        "Bash",
        &json!({"command": "git status"}),
        "toolu_next",
    );
    let judged: Value =
        serde_json::from_slice(&std::fs::read(r.dir.join("inflight/toolu_running.json")).unwrap())
            .unwrap();
    assert_eq!(judged["judged"], json!(true), "an earlier batch judged it");
    // A call deny-dangerous-git refused holds the next batch.
    let refused = json!({"command": "git reset --hard origin/main"});
    let (code, _) = r.run_hook(
        "deny-dangerous-git",
        "PreToolUse",
        "Bash",
        &refused,
        "toolu_refused",
    );
    assert_eq!(code, 2);
    r.passes("PreToolUse", "Bash", &refused, "toolu_refused");
    r.edit("alpha", "alpha edited");
    let reset = json!({"command": "git reset -q -- a.txt"});
    r.passes("PreToolUse", "Bash", &reset, "toolu_reset");
    std::fs::write(r.tree.join("a.txt"), "alpha\n").unwrap();
    r.sh("git reset -q -- a.txt");
    r.passes("PostToolUse", "Bash", &reset, "toolu_reset");
    r.age("toolu_refused");
    let (code, err) = r.hook(
        "PreToolUse",
        "Bash",
        &json!({"command": "git status"}),
        "toolu_last",
    );
    assert_eq!(code, 2, "the write is refused: {err}");
    assert!(err.contains("a.txt"), "{err}");
    assert_eq!(r.read(), "alpha edited\n", "the Edit's bytes are put back");
}

/// Diff review round 3: an exec bit alone set between the Edit and a git step, or after it, does
/// not break the chain: the kept patch's bytes stand.
#[test]
fn an_exec_bit_beside_the_git_step_keeps_the_chain() {
    for chmod_first in [true, false] {
        let r = Run::new();
        std::fs::write(
            r.tree.join(".makiba-keep/p.patch"),
            "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-alpha\n+alpha edited\n",
        )
        .unwrap();
        let refused = json!({"command": "git reset --hard origin/main"});
        let (code, _) = r.run_hook(
            "deny-dangerous-git",
            "PreToolUse",
            "Bash",
            &refused,
            "toolu_refused",
        );
        assert_eq!(code, 2);
        r.passes("PreToolUse", "Bash", &refused, "toolu_refused");
        r.edit("alpha", "alpha edited");
        if chmod_first {
            r.bash("chmod +x a.txt", "toolu_chmod");
        }
        r.bash("git apply -R .makiba-keep/p.patch", "toolu_apply");
        if !chmod_first {
            r.bash("chmod +x a.txt", "toolu_chmod");
        }
        r.age("toolu_refused");
        let (code, err) = r.next();
        assert_eq!(code, 0, "chmod first {chmod_first}: {err}");
        assert_eq!(r.read(), "alpha\n", "chmod first {chmod_first}");
    }
}
