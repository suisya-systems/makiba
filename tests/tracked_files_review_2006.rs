//! Issue 2006, after the diff review of layer 2: what the text check lets a worker's Bash call do
//! with a kept patch, the check after the call keeps; a file tool's path is read byte for byte;
//! and a document run, which has no repository, runs Bash lines the text check would pass.
//!
//! - `git apply` of a patch in the keep folder, forward or with `-R`, is a git-only call: the
//!   paths its headers name are not put back, and the bytes it brings back are those an Edit
//!   wrote, already certified, so the push lets them through. The patch may be named by any
//!   path into the keep folder, and a header's name is read as git wrote it (quoted, or ended
//!   by a tab with its spaces kept).
//! - An Edit of a tracked file whose name ends in a newline is judged on that name, not on the
//!   name without it.
//! - With `MAKIBA_TRACKED=off` (a document run), `worker-boundary` reads no tracked files from
//!   git, and still refuses a Bash call that makes the missing keep folder.
//!
//! Each hook runs as its own child with its variables given to it alone, in a git repository of
//! the test's own, whose git folder lies outside its worktree as the run's does.

use makiba::hooks::tracked_files::{blob_id, certified, let_through, stops};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const NL_NAME: &str = "n\n";
const SPACED: &str = "t ";
const BINARY: &str = "b in";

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

#[derive(Debug)]
struct Out {
    code: i32,
    err: String,
}

impl Out {
    fn passed(&self) -> bool {
        self.code == 0
    }
}

fn hook_out(mut c: Command, payload: &Value) -> Out {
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

/// A worktree with `a.txt`, `n` and a file whose name is `n` and a newline, committed; its
/// tracked-files folder, `TMPDIR` and `HOME` beside it.
struct Run {
    _dirs: Vec<tempfile::TempDir>,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    home: PathBuf,
    ids: AtomicU64,
}

fn run() -> Run {
    let dirs: Vec<tempfile::TempDir> = (0..5).map(|_| tempfile::tempdir().unwrap()).collect();
    let canon = |d: &tempfile::TempDir| d.path().canonicalize().unwrap();
    let [tree, dir, tmp, home, outside] = [0, 1, 2, 3, 4].map(|i| canon(&dirs[i]));
    // The run's repository lies outside its worktree, as `run_repo` makes it.
    let gitdir = outside.join("git");
    let separate = format!("--separate-git-dir={}", gitdir.display());
    git(&tree, &["init", "-q", "-b", "main", &separate]);
    std::fs::write(tree.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(tree.join("n"), "plain\n").unwrap();
    std::fs::write(tree.join(NL_NAME), "newline\n").unwrap();
    std::fs::write(tree.join(SPACED), "spaced\n").unwrap();
    std::fs::write(tree.join(BINARY), "bin\0one\n").unwrap();
    git(&tree, &["add", "-A"]);
    git(&tree, &["commit", "-q", "-m", "first"]);
    std::fs::create_dir(tree.join(".makiba-keep")).unwrap();
    std::fs::write(gitdir.join("info/exclude"), ".makiba-keep/\n").unwrap();
    Run {
        _dirs: dirs,
        gitdir,
        tree,
        dir,
        tmp,
        home,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> Out {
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
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        hook_out(c, &payload)
    }

    /// A whole call: its pre-hook (which must pass), `act`, its post-hook's answer.
    fn call(&self, tool: &str, input: &Value, act: impl FnOnce()) -> Out {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let pre = self.hook("PreToolUse", tool, input, &id);
        assert!(pre.passed(), "the pre-hook of {tool} {input}: {pre:?}");
        act();
        self.hook("PostToolUse", tool, input, &id)
    }

    fn bash(&self, command: &str) -> Out {
        self.call("Bash", &json!({"command": command}), || {
            let status = Command::new("bash")
                .args(["-c", command])
                .current_dir(&self.tree)
                .env("TMPDIR", &self.tmp)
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

    /// A whole Edit call: the first `old` replaced by `new`.
    fn edit(&self, rel: &str, old: &str, new: &str) -> Out {
        let input = json!({
            "file_path": self.path(rel), "old_string": old, "new_string": new,
        });
        self.call("Edit", &input, || {
            let text = self.read(rel).replacen(old, new, 1);
            std::fs::write(self.path(rel), text).unwrap();
        })
    }

    /// Whether the bytes at `rel`, which no commit holds, are among those the push lets through:
    /// the first commit's blobs, and the certificates that chain to them.
    fn certified(&self, rel: &str) -> bool {
        let bytes = std::fs::read(self.path(rel)).unwrap();
        let id = blob_id(&bytes);
        let trusted: BTreeSet<String> = git(&self.tree, &["ls-tree", "-r", "-z", "HEAD"])
            .split('\0')
            .filter_map(|l| l.split('\t').next()?.split(' ').nth(2).map(str::to_string))
            .collect();
        assert!(!trusted.contains(&id), "{rel} is committed as it is");
        let_through(&certified(&self.dir), &trusted).contains(&id)
    }
}

impl Run {
    /// The kept-patch round trip on `rel`: an Edit of `old` to `new`, its patch kept, taken out
    /// with `-R` and put back forward, the patch named as `word`; nothing is undone and the
    /// bytes put back are certified.
    fn round_trip(&self, rel: &str, old: &str, new: &str, word: &str) {
        self.round_trip_of(rel, || self.edit(rel, old, new), word);
    }

    /// The round trip after the file-tool call `change` of `rel`, its patch made by
    /// `git diff --binary`.
    fn round_trip_of(&self, rel: &str, change: impl FnOnce() -> Out, word: &str) {
        let before = self.read(rel);
        let out = change();
        assert!(out.passed(), "{out:?}");
        let after = self.read(rel);
        let patch = git(&self.tree, &["diff", "--binary", "--", rel]);
        std::fs::write(self.path(".makiba-keep/change.patch"), patch).unwrap();
        let out = self.bash(&format!("git apply -R {word}"));
        assert!(out.passed(), "{word}: {out:?}");
        assert_eq!(self.read(rel), before);
        let out = self.bash(&format!("git apply {word}"));
        assert!(out.passed(), "{word}: {out:?}");
        assert_eq!(self.read(rel), after);
        assert!(self.certified(rel));
        assert!(stops(&self.dir).is_empty());
    }
}

#[test]
fn a_kept_patch_taken_out_and_applied_again_is_kept() {
    let r = run();
    r.round_trip("a.txt", "alpha", "alpha edit", ".makiba-keep/change.patch");
}

/// The text check reads the patch's path with `.` and `..` applied and from the call's folder;
/// so does the check after the call.
#[test]
fn a_kept_patch_named_another_way_is_kept() {
    let r = run();
    r.round_trip("a.txt", "alpha", "alpha one", "./.makiba-keep/change.patch");
    let absolute = r.path(".makiba-keep/change.patch");
    let word = format!("'{}'", absolute.display());
    r.round_trip("n", "plain", "plain two", &word);
}

/// git quotes a name with a newline in the patch's headers, and ends a name with a trailing
/// space by a tab; both names are read as git wrote them.
#[test]
fn a_kept_patch_of_a_quoted_or_spaced_name_is_kept() {
    let r = run();
    let word = ".makiba-keep/change.patch";
    r.round_trip(NL_NAME, "newline", "newline two", word);
    r.round_trip(SPACED, "spaced", "spaced two", word);
}

/// A binary file's patch names it only on its `diff --git` line.
#[test]
fn a_kept_binary_patch_is_kept() {
    let r = run();
    let content = "bin\0two\n";
    let input = json!({"file_path": r.path(BINARY), "content": content});
    let write = || {
        r.call("Write", &input, || {
            std::fs::write(r.path(BINARY), content).unwrap();
        })
    };
    r.round_trip_of(BINARY, write, ".makiba-keep/change.patch");
    let patch = std::fs::read_to_string(r.path(".makiba-keep/change.patch")).unwrap();
    assert!(patch.contains("GIT binary patch"), "{patch}");
    assert!(!patch.contains("\n--- "), "{patch}");
}

/// An Edit of the file named `n` and a newline is that file's Edit: kept and certified, and the
/// file named `n` is untouched.
#[test]
fn an_edit_of_a_name_ending_in_a_newline_is_judged_on_that_name() {
    let r = run();
    let out = r.edit(NL_NAME, "newline", "newline edit");
    assert!(out.passed(), "{out:?}");
    assert_eq!(r.read(NL_NAME), "newline edit\n");
    assert_eq!(r.read("n"), "plain\n");
    assert!(r.certified(NL_NAME));
    assert!(stops(&r.dir).is_empty());
}

/// A document run's folder is no repository: with `MAKIBA_TRACKED=off`, inline code runs, and
/// making the missing keep folder is still refused.
#[test]
fn a_document_run_reads_no_tracked_files() {
    let dirs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let canon = |d: &tempfile::TempDir| d.path().canonicalize().unwrap();
    let (root, home, tmp) = (canon(&dirs[0]), canon(&dirs[1]), canon(&dirs[2]));
    std::fs::write(root.join("notes.md"), "notes\n").unwrap();
    let bash = |command: &str| {
        let payload = json!({
            "tool_name": "Bash", "cwd": root, "tool_input": {"command": command},
        });
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "worker-boundary"])
            .env("CLAUDE_PROJECT_DIR", &root)
            .env("MAKIBA_TRACKED", "off")
            .env("HOME", &home)
            .env("TMPDIR", &tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .env_remove("CLAUDE_CODE_TMPDIR")
            .env_remove("CDPATH")
            .current_dir(&root);
        hook_out(c, &payload)
    };
    for line in [
        "python3 -c 'print(1)'",
        "sed -i s/notes/more/ notes.md",
        "echo x > notes.md",
    ] {
        let out = bash(line);
        assert!(out.passed(), "{line}: {out:?}");
    }
    let out = bash("mkdir .makiba-keep");
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.err.contains(".makiba-keep"), "{}", out.err);
}
