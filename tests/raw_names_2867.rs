//! Issue 2867 (line S-27): a file shown by the loss of an ignore file no commit holds is left only
//! when the check after the call can tell that git does not hold it. A name that is not UTF-8, or
//! whose shown form may be another's, stops the run, inside the ignored folder too; the names git
//! holds are looked up by their own bytes; and a lookup that fails stops the run as well. A file
//! the check compares already, tracked earlier in the run and out of the index since, is left, and
//! a Bash change of it is put back.
//!
//! macOS takes no name that is not UTF-8, so the cases that put one on disk run on Linux; the
//! others hold such a name in the index alone. The harness is a cut of that of
//! tests/ignore_file_gone_edges_2846.rs: the built hook driven around a Bash line this test runs.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

struct Run {
    root: tempfile::TempDir,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    ids: AtomicU64,
}

impl Run {
    /// A run with no call yet, over a commit that holds `a.txt`.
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
        Run {
            root,
            gitdir,
            tree,
            dir,
            ids: AtomicU64::new(0),
        }
    }

    /// A Write makes the uncommitted ignore file.
    fn ignore(&self, rules: &str) {
        let input = json!({"file_path": self.tree.join(".gitignore"), "content": rules});
        let (code, err) = self.call("Write", &input, || self.put(".gitignore", rules));
        assert_eq!(code, 0, "{err}");
    }

    fn put(&self, rel: &str, content: &str) {
        let path = self.tree.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Everything in the worktree committed by the test, outside every call.
    fn commit_all(&self) {
        git(&self.tree, &["add", "-A"]);
        git(&self.tree, &["commit", "-q", "--no-verify", "-m", "x"]);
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

    /// `command` run in the worktree, outside the hook.
    fn sh(&self, command: &str) {
        let out = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{command} failed: {out:?}");
    }

    fn bash(&self, command: &str) -> (i32, String) {
        self.call("Bash", &json!({"command": command}), || self.sh(command))
    }

    /// A Bash call the check lets pass.
    fn passes(&self, command: &str) {
        let (code, err) = self.bash(command);
        assert_eq!(code, 0, "{command}: {err:.400}");
        assert_eq!(self.stopped(), Vec::<String>::new(), "{command}");
    }

    /// Two Bash calls at once: `outer` starts first and ends last, and its command runs once
    /// `inner`'s has. The answer after the last one, which judges both.
    fn overlapped(&self, outer: &str, inner: &str) -> (i32, String) {
        let input = |command: &str| json!({"command": command});
        for (id, command) in [("outer", outer), ("inner", inner)] {
            let (code, err) = self.hook("PreToolUse", "Bash", &input(command), id);
            assert_eq!(code, 0, "the pre-hook of {command}: {err:.400}");
        }
        self.sh(inner);
        self.sh(outer);
        let (code, err) = self.hook("PostToolUse", "Bash", &input(inner), "inner");
        assert_eq!(code, 0, "the first to end: {err:.400}");
        self.hook("PostToolUse", "Bash", &input(outer), "outer")
    }

    /// The causes of the stops that stand.
    fn stopped(&self) -> Vec<String> {
        stops(&self.dir)
            .into_iter()
            .map(|(_, v)| v.unwrap()["cause"].as_str().unwrap().to_string())
            .collect()
    }

    /// The call stopped the run over `shown`, and over nothing else that stands.
    fn stops_over(&self, (code, err): (i32, String), shown: &str, what: &str) {
        assert_eq!(code, 2, "{what}: {err:.400}");
        let causes = self.stopped();
        assert_eq!(causes.len(), 1, "{what}: {causes:?}");
        assert!(causes[0].contains(shown), "{what}: {causes:?}");
    }

    /// `git update-index` puts `name`, a Bash word, into the index with the bytes of `a.txt`.
    fn stage(&self, name: &str) {
        let blob = git(&self.tree, &["rev-parse", "HEAD:a.txt"]);
        self.sh(&format!(
            "git update-index --add --cacheinfo 100644,{blob},{name}"
        ));
    }
}

/// A shown name that is not UTF-8 stops the run, whether or not git holds its file.
#[cfg(target_os = "linux")]
#[test]
fn a_shown_name_that_is_not_utf8_stops() {
    for (task, make) in [
        ("linked", "mkdir build && ln a.txt $'build/x\\xff'"),
        ("plain", "mkdir build && echo b > $'build/x\\xff'"),
    ] {
        let r = Run::new(task);
        r.ignore("/build/\n");
        r.sh(make);
        let out = r.bash("rm -f .gitignore");
        r.stops_over(out, "build/x\u{fffd}", task);
    }
}

/// A shown file is git's when git holds it by a name that is not UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn a_shown_file_git_holds_by_a_name_that_is_not_utf8_stops() {
    for task in ["in-index", "in-head"] {
        let r = Run::new(task);
        r.sh("echo held > $'x\\xff'");
        r.commit_all();
        if task == "in-head" {
            r.sh("git rm -q --cached $'x\\xff'");
        }
        r.ignore("/build/\n");
        r.sh("mkdir build && ln $'x\\xff' build/b.o");
        let out = r.bash("rm -f .gitignore");
        r.stops_over(out, "build/b.o", task);
    }
}

/// HEAD holds the shown file itself, and an earlier call took it out of the index: the check knows
/// it by its shown form alone, by which it cannot compare it.
#[cfg(target_os = "linux")]
#[test]
fn a_file_of_head_not_utf8_and_out_of_the_index_stops() {
    let r = Run::new("out-of-index");
    r.sh("mkdir build && echo held > $'build/x\\xff'");
    r.commit_all();
    r.passes("true");
    r.passes("git rm -q --cached $'build/x\\xff'");
    r.ignore("/build/\n");
    let out = r.bash("rm -f .gitignore");
    r.stops_over(out, "build/x\u{fffd}", "out of the index");
}

/// A UTF-8 name that holds the character a bad byte is shown with may be taken for another name,
/// one the check still knows from the index among them; in a folder's name too.
#[test]
fn a_shown_name_that_may_be_another_s_stops() {
    let r = Run::new("alone");
    r.ignore("/build/\n");
    r.put("build/x\u{fffd}", "x\n");
    let out = r.bash("rm -f .gitignore");
    r.stops_over(out, "build/x\u{fffd}", "alone");

    for (task, held, shown) in [
        ("file", "$'build/x\\xff'", "build/x\u{fffd}"),
        ("folder", "$'b\\xff/f'", "b\u{fffd}/f"),
    ] {
        let r = Run::new(task);
        r.put(shown, "x\n");
        r.stage(held);
        r.passes("true");
        r.passes(&format!("git update-index --force-remove {held}"));
        r.ignore("/b*/\n");
        let out = r.bash("rm -f .gitignore");
        r.stops_over(out, shown, task);
    }
}

/// A path of HEAD that cannot be looked up may lead to any shown file.
#[test]
fn a_held_path_that_cannot_be_looked_up_stops() {
    let run = |task: &str| {
        let r = Run::new(task);
        r.put("closed/h", "h\n");
        r.put("build/a.o", "a\n");
        r.commit_all();
        git(&r.tree, &["rm", "-q", "--cached", "closed/h", "build/a.o"]);
        r.ignore("/build/\n");
        r.sh("chmod 000 closed");
        r
    };
    let r = run("closed");
    std::fs::remove_file(r.tree.join("build/a.o")).unwrap();
    r.put("build/b.o", "b\n");
    let out = r.bash("rm -f .gitignore");
    r.sh("chmod 755 closed");
    r.stops_over(out, "build/b.o", "closed");

    // Beside a git-only step, which accepts a file that is as HEAD holds it.
    let r = run("beside-git");
    let out = r.overlapped("git checkout -- a.txt", "rm -f .gitignore");
    r.sh("chmod 755 closed");
    r.stops_over(out, "build/a.o", "beside git checkout");
}

/// A kept patch that names a shown file makes the git-only step accept it, which says nothing of
/// the other name git holds the file by.
#[test]
fn a_shown_file_git_holds_stops_beside_a_kept_patch_that_names_it() {
    let r = Run::new("patch");
    r.ignore("/build/\n");
    r.put("build/keep.o", "k\n");
    let patch = "diff --git a/build/l b/build/l\n\
                 deleted file mode 100644\n\
                 --- a/build/l\n\
                 +++ /dev/null\n\
                 @@ -1 +0,0 @@\n\
                 -made\n";
    r.put(".makiba-keep/change.patch", patch);
    let out = r.overlapped(
        "rm -f .gitignore && ln -f a.txt build/l",
        "git apply -R .makiba-keep/change.patch",
    );
    r.stops_over(out, "build/l", "a kept patch");
}

/// The shown file itself cannot be looked up: its folder can be listed and not entered. The stop
/// names the folder, and the file in it where git lists one it cannot look at.
#[test]
fn a_shown_file_that_cannot_be_looked_up_stops() {
    let r = Run::new("listed");
    r.ignore("/build/\n");
    r.put("build/b.o", "b\n");
    r.sh("chmod 444 build");
    let out = r.bash("rm -f .gitignore");
    r.sh("chmod 755 build");
    r.stops_over(out, "build/", "listed");
}

/// The one shown file of git's that is left: tracked earlier in the run and out of the index since,
/// it is compared after each call, and what a Bash call made of it is put back.
#[test]
fn a_file_tracked_earlier_in_the_run_is_left_and_still_put_back() {
    let change = "echo other > build/a.o";
    let lost = "rm -f .gitignore";
    let both = format!("{lost} && {change}");
    for (task, first) in [("after", Some(lost)), ("in-the-same-call", None)] {
        let r = Run::new(task);
        r.put("build/a.o", "a\n");
        r.commit_all();
        r.passes("true");
        r.passes("git rm -q --cached build/a.o");
        r.ignore("/build/\n");
        let line = match first {
            Some(lost) => {
                r.passes(lost);
                change
            }
            None => &both,
        };
        let (code, err) = r.bash(line);
        assert_eq!(code, 2, "{task}: {err:.400}");
        assert!(err.contains("build/a.o"), "{task}: {err:.400}");
        assert_eq!(r.stopped(), Vec::<String>::new(), "{task}");
        let now = std::fs::read_to_string(r.tree.join("build/a.o")).unwrap();
        assert_eq!(now, "a\n", "{task}: the bytes are back");
        r.passes("true");
    }
}
