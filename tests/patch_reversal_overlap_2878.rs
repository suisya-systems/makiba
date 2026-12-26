//! Issue 2878 (line S-27): beside the reversal of a kept patch (`git apply -R`), the check after
//! the call takes at a path the patch names only what the reversal leaves there, or bytes git or a
//! file tool gave. What another Bash call writes there is put back, whichever call ends first. The
//! reversal alone, and beside a call that writes nothing tracked, stays accepted, also on a file
//! with other changes than the patch's. The declared push check refuses such bytes in a commit.
//!
//! The harness is a cut of that of tests/raw_names_2867.rs: the built hook driven around a Bash
//! line this test runs.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// Ten lines, so that a change of the first and one of the last are hunks of their own.
const LINES: &str = "one\n2\n3\n4\n5\n6\n7\n8\n9\nten\n";
/// A name that is a pattern where git reads one.
const ODD: &str = "o[1]*.txt";
const BACK: &str = "git apply -R .makiba-keep/change.patch";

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
    root: tempfile::TempDir,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    base: String,
    ids: AtomicU64,
}

impl Run {
    /// A run with no call yet, over a commit that holds `a.txt` and `ODD`, both `LINES`.
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(root.path()).unwrap();
        let repo = top.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for name in ["a.txt", ODD] {
            std::fs::write(repo.join(name), LINES).unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let tree = top.join("tree/t");
        let gitdir = run_repo::dir(&top.join("settings"), "t");
        let hooks = top.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        for d in [&dir, &top.join("home"), &tree.join(".makiba-keep")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        Run {
            root,
            hooks,
            gitdir,
            tree,
            dir,
            base,
            ids: AtomicU64::new(0),
        }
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

    /// The pre-hook of a call, which must pass; the call's id.
    fn starts(&self, tool: &str, input: &Value) -> String {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let (code, err) = self.hook("PreToolUse", tool, input, &id);
        assert_eq!(code, 0, "the pre-hook of {input}: {err:.400}");
        id
    }

    /// A whole Write call, which must pass.
    fn write(&self, rel: &str, content: &str) {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let id = self.starts("Write", &input);
        std::fs::write(self.tree.join(rel), content).unwrap();
        let (code, err) = self.hook("PostToolUse", "Write", &input, &id);
        assert_eq!(code, 0, "the Write of {rel}: {err:.400}");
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

    /// The reversal with the call `other` beside it.
    fn beside(&self, other: &str, reversal_ends_first: bool, ran: impl FnOnce()) -> (i32, String) {
        self.both(other, BACK, reversal_ends_first, ran)
    }

    /// The git step `step` with the call `other` beside it: both start, `ran` runs their commands,
    /// both end, the step first or last. The answer after the last one, which judges both.
    fn both(
        &self,
        other: &str,
        step: &str,
        step_ends_first: bool,
        ran: impl FnOnce(),
    ) -> (i32, String) {
        let input = |command: &str| json!({"command": command});
        let o = self.starts("Bash", &input(other));
        let b = self.starts("Bash", &input(step));
        ran();
        let mut ends = [(step, b), (other, o)];
        if !step_ends_first {
            ends.reverse();
        }
        let [(first, id), (last, last_id)] = ends;
        let (code, err) = self.hook("PostToolUse", "Bash", &input(first), &id);
        assert_eq!(code, 0, "the first to end: {err:.400}");
        self.hook("PostToolUse", "Bash", &input(last), &last_id)
    }

    /// The reversal alone.
    fn back(&self) -> (i32, String) {
        let input = json!({"command": BACK});
        let id = self.starts("Bash", &input);
        self.sh(BACK);
        self.hook("PostToolUse", "Bash", &input, &id)
    }

    /// `git diff --binary` of the worktree kept as the patch, as makibad's `keep` writes it.
    fn keep(&self) {
        let patch = git(&self.tree, &["diff", "--binary"]);
        std::fs::write(self.tree.join(".makiba-keep/change.patch"), patch).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.tree.join(rel)).unwrap()
    }

    /// The check refused the call over `rel`, put `content` back there, and the run goes on.
    fn undone(&self, (code, err): (i32, String), rel: &str, content: &str, what: &str) {
        assert_eq!(code, 2, "{what}: the write is refused: {err:.400}");
        assert!(err.contains(rel), "{what}: {err}");
        assert_eq!(self.read(rel), content, "{what}");
        assert!(stops(&self.dir).is_empty(), "{what}: no stop");
    }

    fn passed(&self, (code, err): (i32, String), what: &str) {
        assert_eq!(code, 0, "{what}: {err}");
        assert!(stops(&self.dir).is_empty(), "{what}: no stop");
    }
}

fn first(text: &str) -> String {
    text.replacen("one", "ONE", 1)
}

fn last(text: &str) -> String {
    text.replacen("ten", "TEN", 1)
}

/// The other call writes the file after the patch was taken out of it.
#[test]
fn a_write_after_the_reversal_is_put_back() {
    for reversal_ends_first in [true, false] {
        let r = Run::new();
        r.write("a.txt", &first(LINES));
        r.keep();
        let other = "echo other > a.txt";
        let out = r.beside(other, reversal_ends_first, || {
            r.sh(BACK);
            r.sh(other);
        });
        let what = format!("the reversal ends first: {reversal_ends_first}");
        r.undone(out, "a.txt", &first(LINES), &what);
    }
}

/// The file holds a change the patch does not, so that the reversal leaves bytes neither git nor a
/// file tool gave: they are told from another call's all the same.
#[test]
fn a_write_beside_the_reversal_on_a_file_with_other_changes_is_put_back() {
    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    r.write("a.txt", &last(&first(LINES)));
    let other = "echo other >> a.txt";
    let out = r.beside(other, true, || {
        r.sh(BACK);
        r.sh(other);
    });
    r.undone(out, "a.txt", &last(&first(LINES)), "after");
}

/// The reversal applies to what the other call wrote just before it.
#[test]
fn a_write_the_reversal_applied_to_is_put_back() {
    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    let other = "echo other >> a.txt";
    let out = r.beside(other, true, || {
        r.sh(other);
        r.sh(BACK);
    });
    r.undone(out, "a.txt", &first(LINES), "before");
}

/// The reversal takes a new file away, and the other call makes it again.
#[test]
fn a_file_made_again_beside_the_reversal_that_removes_it_is_put_back() {
    let r = Run::new();
    r.write("n.txt", "new\n");
    r.sh("git add -N n.txt");
    r.keep();
    r.sh("git reset -q -- n.txt");
    let other = "echo other > n.txt";
    let out = r.beside(other, true, || {
        r.sh(BACK);
        r.sh(other);
    });
    r.undone(out, "n.txt", "new\n", "made again");
}

/// A link is not the regular file whose bytes are its target's text: not the bytes the reversal
/// leaves, nor bytes a file tool wrote, whichever way round the patch is applied.
#[test]
fn a_link_put_there_beside_a_kept_patch_is_put_back() {
    let link = |target: &str| format!("rm -f a.txt && ln -s $'{}' a.txt", target.escape_default());
    for (what, target) in [
        ("what the reversal leaves", last(LINES)),
        ("a file tool's bytes", first(LINES)),
    ] {
        let r = Run::new();
        r.write("a.txt", &first(LINES));
        r.keep();
        r.write("a.txt", &last(&first(LINES)));
        let other = link(&target);
        let out = r.beside(&other, true, || {
            r.sh(BACK);
            r.sh(&other);
        });
        r.undone(out, "a.txt", &last(&first(LINES)), what);
    }

    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    r.passed(r.back(), "out");
    let forward = "git apply .makiba-keep/change.patch";
    let other = link(&first(LINES));
    let out = r.both(&other, forward, true, || {
        r.sh(forward);
        r.sh(&other);
    });
    r.undone(out, "a.txt", LINES, "put back forward");
}

/// Nor is a regular file the link a reversal makes, though it holds the link's target.
#[test]
fn a_file_put_there_beside_a_reversal_that_makes_a_link_is_removed() {
    let r = Run::new();
    let patch = "diff --git a/l b/l\n\
                 deleted file mode 120000\n\
                 --- a/l\n\
                 +++ /dev/null\n\
                 @@ -1 +0,0 @@\n\
                 -a.txt\n\
                 \\ No newline at end of file\n";
    std::fs::write(r.tree.join(".makiba-keep/change.patch"), patch).unwrap();
    let other = "rm -f l && printf a.txt > l";
    let (code, err) = r.beside(other, true, || {
        r.sh(BACK);
        r.sh(other);
    });
    assert_eq!(code, 2, "the write is refused: {err:.400}");
    assert!(!r.tree.join("l").exists(), "the new file is removed");
    assert!(stops(&r.dir).is_empty(), "no stop");
}

/// What one of two reversals leaves is not what both leave: in one line, and in two calls judged
/// together.
#[test]
fn what_one_of_two_reversals_leaves_is_not_accepted() {
    let two = "git apply -R .makiba-keep/two.patch";
    let line = format!("{BACK} && {two}");
    for in_one_line in [true, false] {
        let r = Run::new();
        // One patch per hunk, and a change of the line between them that neither holds.
        r.write("a.txt", &last(LINES));
        r.keep();
        let kept = r.tree.join(".makiba-keep");
        std::fs::rename(kept.join("change.patch"), kept.join("two.patch")).unwrap();
        r.write("a.txt", &first(LINES));
        r.keep();
        let whole = last(&first(LINES)).replace("5", "FIVE");
        r.write("a.txt", &whole);
        let one = LINES.replace("5", "FIVE").replace("ten", "TEN");
        let other = format!("printf %s $'{}' > a.txt", one.escape_default());
        let ran = || {
            r.sh(BACK);
            r.sh(two);
            assert_eq!(r.read("a.txt"), LINES.replace("5", "FIVE"));
            r.sh(&other);
        };
        let out = if in_one_line {
            r.both(&other, &line, true, ran)
        } else {
            let input = json!({"command": two});
            let id = r.starts("Bash", &input);
            let (code, err) = r.beside(&other, true, ran);
            assert_eq!(code, 0, "the second reversal has not ended: {err:.400}");
            r.hook("PostToolUse", "Bash", &input, &id)
        };
        r.undone(out, "a.txt", &whole, &format!("in one line: {in_one_line}"));
    }
}

/// After a file tool's write, two reversals one after the other, judged together: what both leave is
/// accepted, and what only the first leaves, written back by a later call, is not. A Write of another
/// file, still in flight, holds the judging back.
#[test]
fn two_reversals_after_a_file_tools_write_leave_what_both_leave() {
    let two = "git apply -R .makiba-keep/two.patch";
    for written_back in [false, true] {
        let r = Run::new();
        r.write("a.txt", &last(LINES));
        r.keep();
        let kept = r.tree.join(".makiba-keep");
        std::fs::rename(kept.join("change.patch"), kept.join("two.patch")).unwrap();
        r.write("a.txt", &first(LINES));
        r.keep();

        let held = json!({"file_path": r.tree.join("held.txt"), "content": "held\n"});
        let id = r.starts("Write", &held);
        let whole = last(&first(LINES)).replace("5", "FIVE");
        r.write("a.txt", &whole);
        let one = LINES.replace("5", "FIVE").replace("ten", "TEN");
        let back = format!("printf %s $'{}' > a.txt", one.escape_default());
        let lines = [BACK, two, &back];
        for line in &lines[..if written_back { 3 } else { 2 }] {
            let input = json!({"command": line});
            let id = r.starts("Bash", &input);
            r.sh(line);
            r.passed(r.hook("PostToolUse", "Bash", &input, &id), line);
        }
        std::fs::write(r.tree.join("held.txt"), "held\n").unwrap();
        let out = r.hook("PostToolUse", "Write", &held, &id);
        if written_back {
            r.undone(out, "a.txt", &whole, "written back");
        } else {
            r.passed(out, "both");
            assert_eq!(r.read("a.txt"), LINES.replace("5", "FIVE"));
        }
    }
}

/// The other call rewrites the kept patch too, so that its reversal would give the bytes it wrote.
#[test]
fn a_patch_rewritten_beside_its_reversal_vouches_for_nothing() {
    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    let other = "sed 's/^-one$/-other/' .makiba-keep/change.patch > .makiba-keep/x && \
                 cat .makiba-keep/x > .makiba-keep/change.patch && \
                 sed 's/^one$/other/' a.txt > .makiba-keep/x && cat .makiba-keep/x > a.txt";
    let out = r.beside(other, true, || {
        r.sh(BACK);
        r.sh(other);
        assert_eq!(r.read("a.txt"), LINES.replacen("one", "other", 1));
    });
    r.undone(out, "a.txt", &first(LINES), "rewritten");
}

/// The accepted uses, on files with other changes than the patch's: what the reversal leaves was
/// never written whole by a file tool.
#[test]
fn a_reversal_alone_or_beside_a_call_that_writes_nothing_is_accepted() {
    for alone in [true, false] {
        let r = Run::new();
        for name in ["a.txt", ODD] {
            r.write(name, &first(LINES));
        }
        r.keep();
        for name in ["a.txt", ODD] {
            r.write(name, &last(&first(LINES)));
        }
        let out = if alone {
            r.back()
        } else {
            r.beside("true", false, || r.sh(BACK))
        };
        r.passed(out, &format!("alone: {alone}"));
        for name in ["a.txt", ODD] {
            assert_eq!(r.read(name), last(LINES), "{name}, alone: {alone}");
        }
        assert!(!r.dir.join("reversal").exists(), "nothing is left behind");
    }
}

/// What the check would have let stay does not leave the run.
#[test]
fn the_push_refuses_bytes_another_call_wrote_beside_a_reversal() {
    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    r.sh(BACK);
    r.sh("echo other > a.txt");
    git(&r.tree, &["commit", "-q", "--no-verify", "-am", "other"]);
    let head = git(&r.tree, &["rev-parse", "HEAD"]);
    let why = push_refusal(
        &r.hooks,
        &r.gitdir,
        "t",
        "makiba/t",
        &r.base,
        head.trim(),
        &Ledger::default(),
    )
    .unwrap()
    .expect("bytes no file tool wrote are refused");
    assert!(why.contains("a.txt"), "{why}");
}
