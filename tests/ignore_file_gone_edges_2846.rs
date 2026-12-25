//! Issue 2846, beside tests/ignore_file_gone_2846.rs: what the review of the change found. A file
//! shown by the loss of an ignore file, staged and then removed from the worktree in the same
//! call, still stops the run; an ignore file shown under the folder stops nothing, whether or not
//! it can be read, nor does its own loss later.
//!
//! The harness is a cut of that test's: the built hook driven around a Bash line this test runs.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

struct Run {
    root: tempfile::TempDir,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    ids: AtomicU64,
}

impl Run {
    /// A run whose Write made the uncommitted `.gitignore` that hides `build/`.
    fn new(task: &str) -> Run {
        let root = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(root.path()).unwrap();
        let repo = top.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let tree = top.join("tree").join(task);
        let gitdir = run_repo::dir(&top.join("settings"), task);
        let hooks = top.join("git-hooks");
        let branch = format!("makiba/{task}");
        run_repo::create(&repo, &gitdir, &tree, &branch, "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, task);
        for d in [&dir, &top.join("home"), &tree.join(".makiba-keep")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        let r = Run {
            root,
            gitdir,
            tree,
            dir,
            ids: AtomicU64::new(0),
        };
        let input = json!({"file_path": r.tree.join(".gitignore"), "content": "/build/\n"});
        let (code, err) = r.call("Write", &input, || r.put(".gitignore", "/build/\n"));
        assert_eq!(code, 0, "{err}");
        r
    }

    fn put(&self, rel: &str, content: &str) {
        let path = self.tree.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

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
            .env("HOME", self.root.path().join("home"))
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

    /// A whole call: its pre-hook, which must pass, `act`, and its post-hook's answer.
    fn call(&self, tool: &str, input: &Value, act: impl FnOnce()) -> (i32, String) {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let (code, err) = self.hook("PreToolUse", tool, input, &id);
        assert_eq!(code, 0, "the pre-hook of {input}: {err:.400}");
        act();
        self.hook("PostToolUse", tool, input, &id)
    }

    fn bash(&self, command: &str) -> (i32, String) {
        self.call("Bash", &json!({"command": command}), || {
            let status = Command::new("bash")
                .args(["-c", command])
                .current_dir(&self.tree)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{command} failed");
        })
    }

    /// The causes of the stops that stand.
    fn stopped(&self) -> Vec<String> {
        stops(&self.dir)
            .into_iter()
            .map(|(_, v)| v.unwrap()["cause"].as_str().unwrap().to_string())
            .collect()
    }
}

/// The index still holds the file, with or without another shown beside it.
#[test]
fn a_shown_file_staged_and_then_removed_still_stops() {
    for (task, beside) in [("alone", false), ("beside", true)] {
        let r = Run::new(task);
        r.put("build/a.o", "a\n");
        if beside {
            r.put("build/b.o", "b\n");
        }
        let (code, err) = r.bash("rm -f .gitignore && git add build/a.o && rm -f build/a.o");
        assert_eq!(code, 2, "{task}: {err:.400}");
        let causes = r.stopped();
        assert_eq!(causes.len(), 1, "{task}: {causes:?}");
        assert!(causes[0].contains("build/a.o"), "{task}: {causes:?}");
        assert!(!causes[0].contains("build/b.o"), "{task}: {causes:?}");
    }
}

/// A shown file the call committed is in the branch, also when neither the index, the worktree nor
/// HEAD's tree names it any more; the file shown beside it stops the run, as it did before.
#[test]
fn a_shown_file_committed_in_the_call_still_stops() {
    let commit = "git -c user.name=t -c user.email=t@e commit -q --no-verify -m x";
    let first = format!("rm -f .gitignore && git add build/a.o && {commit}");
    let removed = format!("{first} && git rm -q build/a.o");
    let twice = format!("{removed} && {commit}");
    for (task, line) in [("committed", first), ("removed", removed), ("twice", twice)] {
        let r = Run::new(task);
        r.put("build/a.o", "a\n");
        r.put("build/b.o", "b\n");
        let (code, err) = r.bash(&line);
        assert_eq!(code, 2, "{task}: {err:.400}");
        assert_eq!(r.stopped().len(), 1, "{task}");
    }
}

/// A nested repository the call staged is a gitlink, which is no new file; the file shown beside
/// it stops the run, as it did before.
#[test]
fn a_nested_repository_staged_in_the_call_still_stops() {
    let r = Run::new("gitlink");
    r.put("build/b.o", "b\n");
    r.put("build/repo/f", "f\n");
    let nested = r.tree.join("build/repo");
    git(&nested, &["init", "-q", "-b", "main"]);
    git(&nested, &["add", "-A"]);
    git(&nested, &["commit", "-q", "-m", "first"]);
    let (code, err) = r.bash("rm -f .gitignore && git add build/repo");
    assert_eq!(code, 2, "{err:.400}");
    assert_eq!(r.stopped().len(), 1);
}

/// An ignore file under the folder comes to hide a folder of its own once it is shown.
#[test]
fn an_ignore_file_shown_under_the_folder_stops_nothing() {
    for (task, closed) in [("readable", false), ("closed", true)] {
        let r = Run::new(task);
        r.put("build/.gitignore", "/deps/\n");
        r.put("build/deps/x.o", "x\n");
        if closed {
            let mode = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(r.tree.join("build/.gitignore"), mode).unwrap();
        }
        for line in ["rm -f .gitignore", "true", "rm -f build/.gitignore", "true"] {
            let (code, err) = r.bash(line);
            assert_eq!(code, 0, "{task}, {line}: {err:.400}");
            assert_eq!(r.stopped(), Vec::<String>::new(), "{task}, {line}");
        }
        assert!(r.tree.join("build/deps/x.o").exists(), "{task}");
    }
}
