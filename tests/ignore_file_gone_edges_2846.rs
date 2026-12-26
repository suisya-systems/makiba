//! Issue 2846, beside tests/ignore_file_gone_2846.rs: what the review of the change found. The
//! files shown by the loss of an ignore file are left only when the calls added nothing to git;
//! with anything new in the index or a branch, by whatever way, the run stops as it did before. An
//! ignore file shown under the folder stops nothing, whether or not it can be read, nor does its
//! own loss later. The push says what clears a symbolic link it refuses.
//!
//! The harness is a cut of that test's: the built hook driven around a Bash line this test runs.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_judged, push_refusal};
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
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

/// A commit in a Bash line, which has no name of its own to commit by.
const COMMIT: &str = "git -c user.name=t -c user.email=t@e commit -q --no-verify -m x";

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
        let r = Run::bare(task);
        r.write(".gitignore", "/build/\n");
        r
    }

    /// A run with no call yet.
    fn bare(task: &str) -> Run {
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

    fn write(&self, rel: &str, content: &str) {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let (code, err) = self.call("Write", &input, || self.put(rel, content));
        assert_eq!(code, 0, "{err}");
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

    /// `command` run in the worktree, outside the hook.
    fn sh(&self, command: &str) {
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
    }

    fn bash(&self, command: &str) -> (i32, String) {
        self.call("Bash", &json!({"command": command}), || self.sh(command))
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

    /// What is in the index committed by the test, outside every call.
    fn commit(&self) {
        git(&self.tree, &["commit", "-q", "--no-verify", "-m", "x"]);
    }

    /// What the push says of `rev` once no stop stands: the content check alone.
    fn refusal(&self, rev: &str) -> String {
        let stops = self.dir.join("stops");
        if stops.exists() {
            std::fs::remove_dir_all(stops).unwrap();
        }
        let task = self.dir.file_name().unwrap().to_str().unwrap();
        push_refusal(
            &self.root.path().join("git-hooks"),
            &self.gitdir,
            task,
            &format!("makiba/{task}"),
            &git(&self.root.path().join("repo"), &["rev-parse", "main"]),
            &git(&self.tree, &["rev-parse", rev]),
            &Ledger::default(),
        )
        .unwrap()
        .expect("the push refuses it")
    }

    /// The call stopped the run over `build/b.o`, the file no call staged or committed.
    fn stops_over_b(&self, (code, err): (i32, String), what: &str) {
        assert_eq!(code, 2, "{what}: {err:.400}");
        let causes = self.stopped();
        assert_eq!(causes.len(), 1, "{what}: {causes:?}");
        assert!(causes[0].contains("build/b.o"), "{what}: {causes:?}");
    }

    /// The causes of the stops that stand.
    fn stopped(&self) -> Vec<String> {
        stops(&self.dir)
            .into_iter()
            .map(|(_, v)| v.unwrap()["cause"].as_str().unwrap().to_string())
            .collect()
    }
}

/// What only leaves the index adds nothing to git: the files shown are left.
#[test]
fn an_ignore_file_taken_out_of_the_index_with_its_loss_stops_nothing() {
    let r = Run::new("unstaged");
    r.put("build/b.o", "b\n");
    assert_eq!(r.bash("git add .gitignore").0, 0);
    let (code, err) = r.overlapped("git reset -q -- .gitignore", "rm -f .gitignore");
    assert_eq!(code, 0, "{err:.400}");
    assert_eq!(r.bash("true").0, 0);
    assert_eq!(r.stopped(), Vec::<String>::new());
    assert!(r.tree.join("build/b.o").exists());
}

/// The index holds a shown file, though the worktree no longer does.
#[test]
fn a_shown_file_staged_and_then_removed_still_stops() {
    let r = Run::new("staged");
    r.put("build/a.o", "a\n");
    r.put("build/b.o", "b\n");
    let out = r.bash("rm -f .gitignore && git add build/a.o && rm -f build/a.o");
    r.stops_over_b(out, "staged, then removed");
}

/// A file only marked with `git add -N` is in the index with an empty file's id; staged as an empty
/// file it has the same line there, and is content no file tool wrote.
#[test]
fn a_marked_file_staged_empty_in_the_call_still_stops() {
    let r = Run::new("marked");
    r.put("build/b.o", "b\n");
    assert_eq!(r.bash("git add -N .gitignore").0, 0);
    let out = r.bash(": > .gitignore && git add .gitignore && rm -f .gitignore");
    r.stops_over_b(out, "marked, then staged empty");
}

/// The same of an empty file HEAD holds: staged again, it does not differ from HEAD.
#[test]
fn an_empty_file_of_head_marked_and_staged_in_the_call_still_stops() {
    let r = Run::bare("marked-head");
    r.put("empty", "");
    git(&r.tree, &["add", "-A"]);
    r.commit();
    git(&r.tree, &["rm", "-q", "--cached", "empty"]);
    git(&r.tree, &["add", "-N", "empty"]);
    r.write(".gitignore", "/build/\n");
    r.put("build/b.o", "b\n");
    let out = r.bash("git add empty && rm -f .gitignore");
    r.stops_over_b(out, "marked, then staged as HEAD holds it");
}

/// Where a filesystem takes `.GITIGNORE` for `.gitignore`, git reads its rules from a file HEAD
/// holds by the other name. Elsewhere the two are two files, and the loss of both stops too.
#[test]
fn a_committed_ignore_file_named_in_capitals_still_stops() {
    let r = Run::bare("capitals");
    r.put(".GITIGNORE", "/build/\n");
    git(&r.tree, &["add", "-A"]);
    r.commit();
    r.write(".gitignore", "/build/\n");
    r.put("build/b.o", "b\n");
    let out = r.bash("rm -f .GITIGNORE .gitignore");
    r.stops_over_b(out, "HEAD holds the ignore file by another name");
}

/// So may a file shown be one git holds by another name. The hook tells it by the file the held
/// path leads to, and compares no names: a hard link stands for two names of one file here, which
/// is what they are to every filesystem.
#[test]
fn a_shown_file_git_holds_by_another_name_still_stops() {
    for task in ["in-index", "in-head"] {
        let r = Run::new(task);
        if task == "in-head" {
            git(&r.tree, &["rm", "-q", "--cached", "a.txt"]);
        }
        std::fs::create_dir(r.tree.join("build")).unwrap();
        std::fs::hard_link(r.tree.join("a.txt"), r.tree.join("build/b.o")).unwrap();
        let out = r.bash("rm -f .gitignore");
        r.stops_over_b(out, task);
    }
}

/// The names themselves, where the filesystem takes them for one: another letter case, and a
/// letter in its other Unicode spelling, in the file's name or in a folder's above it. The disk is
/// asked for each pair: one that tells the names apart, as some do letter case, holds two files,
/// and the one shown is left.
#[cfg(target_os = "macos")]
#[test]
fn the_other_names_of_a_file_head_holds_still_stop() {
    for (task, held, shown) in [
        ("case", "Build/B.o", "build/b.o"),
        ("file", "build/b.oe\u{301}", "build/b.o\u{e9}"),
        ("folder", "cafe\u{301}/build/b.o", "caf\u{e9}/build/b.o"),
        ("kana", "\u{304b}\u{3099}/build/b.o", "\u{304c}/build/b.o"),
    ] {
        let r = Run::bare(task);
        r.put(held, "old\n");
        // As a system that leaves names alone commits it.
        let as_named = "core.precomposeunicode=false";
        git(&r.tree, &["-c", as_named, "add", "-A"]);
        r.commit();
        let one_file = r.tree.join(shown).exists();
        git(&r.tree, &["-c", as_named, "rm", "-q", "--", held]);
        r.write(".gitignore", "build/\n");
        r.put(shown, "new\n");
        let out = r.bash("rm -f .gitignore");
        if one_file {
            r.stops_over_b(out, task);
        } else {
            assert_eq!(out.0, 0, "{task}: {:.400}", out.1);
            assert_eq!(r.stopped(), Vec::<String>::new(), "{task}");
            assert!(r.tree.join(shown).exists(), "{task}");
        }
    }
}

/// Two index names that are not UTF-8 are shown alike, and are not one.
#[test]
fn a_name_staged_beside_one_shown_alike_still_stops() {
    let r = Run::new("alike");
    r.put("build/b.o", "b\n");
    let stage = |byte: &str| {
        let blob = git(&r.tree, &["rev-parse", "HEAD:a.txt"]);
        format!("git update-index --add --cacheinfo 100644,{blob},$'x\\{byte}'")
    };
    r.sh(&stage("xff"));
    assert_eq!(r.bash("true").0, 0);
    let out = r.bash(&format!("rm -f .gitignore && {}", stage("xfe")));
    r.stops_over_b(out, "another name shown alike");
}

/// A branch's name is compared as it is, to its last character.
#[test]
fn a_switch_to_a_branch_named_almost_alike_still_stops() {
    let r = Run::new("alike-branch");
    let other = "topic\u{a0}";
    git(&r.tree, &["branch", other]);
    git(&r.tree, &["switch", "-q", "-c", "topic"]);
    r.put("build/b.o", "b\n");
    let out = r.overlapped(&format!("git switch -q '{other}'"), "rm -f .gitignore");
    r.stops_over_b(out, "a branch named almost alike");
}

/// Files a git-only step shows by taking a committed ignore file away are read, as before: one
/// that cannot be opened stops the run.
#[test]
fn an_unreadable_file_a_switch_of_branch_shows_still_stops() {
    let r = Run::bare("switch-shows");
    git(&r.tree, &["branch", "without"]);
    r.put(".gitignore", "/build/\n");
    git(&r.tree, &["add", "-A"]);
    r.commit();
    r.put("build/closed.o", "c\n");
    let mode = std::fs::Permissions::from_mode(0o000);
    std::fs::set_permissions(r.tree.join("build/closed.o"), mode).unwrap();
    assert_eq!(r.bash("true").0, 0);
    let (code, err) = r.bash("git switch -q without");
    assert_eq!(code, 2, "{err:.400}");
    assert_eq!(r.stopped().len(), 1);
}

/// The same of a file a Write made before the ignore file hid it, replaced by the call.
#[test]
fn a_written_file_replaced_and_staged_in_the_call_still_stops() {
    let r = Run::bare("written");
    r.write("build/w.o", "w\n");
    r.write(".gitignore", "/build/\n");
    r.put("build/b.o", "b\n");
    let out = r
        .bash("rm -f .gitignore && echo other > build/w.o && git add build/w.o && rm -f build/w.o");
    r.stops_over_b(out, "a written file");
    r.commit();
    let why = r.refusal("HEAD");
    assert!(why.contains("build/w.o in commit"), "{why}");
}

/// A git-only call beside the one that stages the file vouches for nothing it did not do.
#[test]
fn a_shown_file_staged_beside_a_git_only_call_still_stops() {
    let r = Run::new("beside-git");
    r.put("build/a.o", "a\n");
    r.put("build/b.o", "b\n");
    let out = r.overlapped(
        "git checkout -- a.txt",
        "rm -f .gitignore && git add build/a.o",
    );
    r.stops_over_b(out, "beside git checkout");
    r.commit();
    let why = r.refusal("HEAD");
    assert!(why.contains("build/a.o in commit"), "{why}");
}

/// A shown file the call committed is in the branch, also when neither the index, the worktree nor
/// HEAD's tree names it any more.
#[test]
fn a_shown_file_committed_in_the_call_still_stops() {
    let first = format!("rm -f .gitignore && git add build/a.o && {COMMIT}");
    let removed = format!("{first} && git rm -q build/a.o");
    let twice = format!("{removed} && {COMMIT}");
    for (task, line) in [("committed", first), ("removed", removed), ("twice", twice)] {
        let r = Run::new(task);
        r.put("build/a.o", "a\n");
        r.put("build/b.o", "b\n");
        r.stops_over_b(r.bash(&line), task);
    }
}

/// The run's branch holds the file while HEAD is on another branch, at the commit it was at.
#[test]
fn a_shown_file_committed_before_a_switch_of_branch_still_stops() {
    let r = Run::new("switched");
    git(&r.tree, &["branch", "other"]);
    r.put("build/a.o", "a\n");
    r.put("build/b.o", "b\n");
    let out = r.overlapped(
        "git switch -q other",
        &format!("rm -f .gitignore && git add build/a.o && {COMMIT}"),
    );
    r.stops_over_b(out, "HEAD back at its commit");
    let why = r.refusal("refs/heads/makiba/switched");
    assert!(why.contains("build/a.o in commit"), "{why}");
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
    let out = r.bash("rm -f .gitignore && git add build/repo");
    r.stops_over_b(out, "a gitlink");
}

/// The way out for a file, to write it again with Write, clears no link: the refusal says so, and
/// says nothing of links when it refuses none.
#[test]
fn the_push_says_what_clears_a_link() {
    let r = Run::bare("link");
    let refusal = || {
        git(&r.tree, &["add", "-A"]);
        r.commit();
        r.refusal("HEAD")
    };
    r.put("made.txt", "m\n");
    let why = refusal();
    assert!(!why.contains("Symbolic links"), "{why}");
    std::os::unix::fs::symlink("/etc/hosts", r.tree.join("l")).unwrap();
    let why = refusal();
    assert!(why.contains("Symbolic links among them: l;"), "{why}");
    assert!(why.contains("does not clear a link"), "{why}");
}

/// A file and a link of the same bytes, by two names that are not UTF-8 and are shown alike: the
/// record of the refusal marks each as the push judged it. The commit is made in the index alone,
/// as not every filesystem takes such a name.
#[test]
fn a_refused_file_shown_like_a_link_is_not_marked_as_one() {
    let r = Run::bare("marks");
    r.put("bytes", "elsewhere");
    let blob = git(&r.tree, &["hash-object", "-w", "bytes"]);
    for (mode, byte) in [("100644", "xfe"), ("120000", "xff")] {
        r.sh(&format!(
            "git update-index --add --cacheinfo {mode},{blob},$'x\\{byte}'"
        ));
    }
    r.commit();
    let (_, files) = push_judged(
        &r.root.path().join("git-hooks"),
        &r.gitdir,
        "marks",
        "makiba/marks",
        &git(&r.root.path().join("repo"), &["rev-parse", "main"]),
        &git(&r.tree, &["rev-parse", "HEAD"]),
        &Ledger::default(),
    )
    .unwrap();
    let marks: Vec<(&str, &Value)> = files
        .iter()
        .map(|f| (f["path"].as_str().unwrap(), &f["link"]))
        .collect();
    let shown = "x\u{fffd}";
    assert_eq!(marks, [(shown, &Value::Null), (shown, &json!(true))]);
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
