//! Issue 2140 (follow-up of Issue 2006, step S-27): a worker takes its uncommitted change out of
//! the tree, and formats its work, with the forms its rules name, and the tracked-files hook and
//! the push's check of content accept them.
//!
//! The hook grants a Bash call that changes tracked files only when the line runs nothing but
//! git's accepted forms (`git_only` in `hooks::tracked_files`), so the rules name the take-out as
//! calls of their own, and a formatter in its check form with the changes it shows made by the
//! Edit tool. This test reads those forms from the rules as the worker reads them (`write_rules`
//! into a share folder of the test's own), then runs them as written.
//!
//! The harness is a small copy of tests/tracked_files_after_2006.rs's: the built hook is driven
//! with the payloads Claude Code sends (a `PreToolUse`, the call made by this test, its
//! `PostToolUse`), a Bash line runs by `bash -c` in the worktree, a file tool's call writes the
//! bytes its input determines, and the push check runs in this process.

use makiba::agents::{Role, rules_path, write_rules};
use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const ALPHA: &str = "alpha\n";
const BETA: &str = "beta\n";
const LIB: &str = "mod old;\n";
/// The rules' take-out, with this test's paths for the placeholders.
const CHANGE: &str = "a.txt b.txt src/new.rs blob.bin";
const NEW: &str = "src/new.rs blob.bin";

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

/// The root of the folders and the project `p`, a small Rust package, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), ALPHA).unwrap();
        std::fs::write(repo.join("b.txt"), BETA).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/lib.rs"), LIB).unwrap();
        std::fs::write(repo.join("src/old.rs"), "pub fn old() {}\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/Cargo.lock\n/target/\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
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

/// What the hook said: its exit code and standard error.
#[derive(Debug)]
struct Out {
    code: i32,
    err: String,
}

impl Out {
    fn passed(&self) -> bool {
        self.code == 0
    }
    fn refused(&self) -> bool {
        self.code == 2
    }
}

struct Run {
    task: String,
    branch: String,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    home: PathBuf,
    base: String,
    ids: AtomicU64,
}

/// A run of `task` on `makiba/<task>` made from `main`, with its tracked-files folder.
fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &tree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = root.join(format!("tmp-{task}"));
    std::fs::create_dir_all(&tmp).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"]);
    Run {
        task: task.into(),
        branch,
        hooks,
        gitdir,
        tree,
        dir,
        tmp,
        home,
        base,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn bytes(&self, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(rel)).ok()
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    fn hook(&self, payload: &Value) -> Out {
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

    fn call<F: FnOnce()>(&self, tool: &str, input: &Value, act: F) -> Out {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let payload = |event: &str| {
            json!({
                "hook_event_name": event, "tool_name": tool, "tool_input": input,
                "tool_use_id": id, "cwd": self.tree, "session_id": "s",
            })
        };
        let pre = self.hook(&payload("PreToolUse"));
        assert!(pre.passed(), "the pre-hook of {tool} {input}: {pre:?}");
        act();
        self.hook(&payload("PostToolUse"))
    }

    /// A Bash line run in the worktree as the worker's Bash runs it: its exit code.
    fn sh(&self, command: &str) -> i32 {
        Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("TMPDIR", &self.tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    /// A whole Bash call whose line exits `code`: the post-hook's answer.
    fn bash_exit(&self, command: &str, code: i32) -> Out {
        self.call("Bash", &json!({"command": command}), || {
            assert_eq!(self.sh(command), code, "the exit of {command:?}");
        })
    }

    fn bash(&self, command: &str) -> Out {
        self.bash_exit(command, 0)
    }

    /// A whole Edit call: the first `old` replaced by `new`.
    fn edit(&self, rel: &str, old: &str, new: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "old_string": old, "new_string": new});
        self.call("Edit", &input, || {
            let text = self.read(rel);
            assert!(text.contains(old), "{rel} holds no {old:?}");
            std::fs::write(self.path(rel), text.replacen(old, new, 1)).unwrap();
        })
    }

    /// A whole Write call.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "content": content});
        self.call("Write", &input, || {
            std::fs::write(self.path(rel), content).unwrap();
        })
    }

    fn status(&self) -> String {
        run_repo::status(&self.gitdir, &self.tree, false).unwrap()
    }

    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }
}

/// The rules name the take-out as calls of their own and the formatter's check form. That each
/// change it shows is made with Edit, the hook's refusal says (Issue 2874).
#[test]
fn the_installed_rules_name_both_forms() {
    root();
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "take it out in Bash calls of their own, in this order: \
         `git reset -q -- <the change's paths>`",
        "`git add -N <path>` for each new file of the change",
        "call `keep` with the change's paths, and makibad writes `.makiba-keep/change.patch`",
        "then `git apply -R .makiba-keep/change.patch` with nothing else in the call",
        "then `git reset -q -- <path>` for each new file of the change",
        "Put the change back with `git apply .makiba-keep/change.patch`, alone",
        "Run a formatter only in its check form (`cargo fmt --all -- --check`",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}

/// The rules' take-out, on a partially staged, a staged, a staged new and an untracked binary new
/// file, leaves the tree at the commit with no refusal; the test file stays; putting it back gives
/// every byte again, and that is pushable.
#[test]
fn the_rules_take_out_leaves_the_tree_at_the_commit() {
    let r = run("t1");
    assert!(r.edit("a.txt", "alpha", "alpha one").passed());
    assert!(r.bash("git add a.txt").passed());
    assert!(r.edit("a.txt", "alpha one", "alpha two").passed());
    assert!(r.edit("b.txt", "beta", "beta staged").passed());
    assert!(r.bash("git add b.txt").passed());
    assert!(r.write("src/new.rs", "pub fn new() {}\n").passed());
    assert!(r.bash("git add src/new.rs").passed());
    let bin = "bin\u{0}ary\n";
    assert!(r.write("blob.bin", bin).passed());
    std::fs::create_dir_all(r.path("tests")).unwrap();
    assert!(r.write("tests/t.rs", "#[test]\nfn t() {}\n").passed());
    let changed: Vec<(&str, Vec<u8>)> = ["a.txt", "b.txt", "src/new.rs", "blob.bin"]
        .into_iter()
        .map(|p| (p, r.bytes(p).unwrap()))
        .collect();

    for line in [
        format!("git reset -q -- {CHANGE}"),
        format!("git add -N {NEW}"),
    ] {
        let out = r.bash(&line);
        assert!(out.passed(), "{line}: {out:?}");
    }
    // Issue 2368: the patch is written by makibad's `keep`, not by a Bash call of the worker; a
    // stand-in writes the same `git diff --binary` of the change's paths into the kept folder.
    let mut diff = run_repo::git(&r.gitdir, &r.tree);
    diff.args(["diff", "--binary", "--"])
        .args(CHANGE.split(' '));
    let patch = diff.output().unwrap();
    assert!(patch.status.success(), "{patch:?}");
    std::fs::write(r.path(".makiba-keep/change.patch"), &patch.stdout).unwrap();
    for line in [
        "git apply -R .makiba-keep/change.patch".to_string(),
        format!("git reset -q -- {NEW}"),
    ] {
        let out = r.bash(&line);
        assert!(out.passed(), "{line}: {out:?}");
    }
    assert_eq!(r.status(), "", "the tree is at the commit");
    assert_eq!(r.read("a.txt"), ALPHA);
    assert_eq!(r.read("b.txt"), BETA);
    assert_eq!(r.bytes("src/new.rs"), None);
    assert_eq!(r.bytes("blob.bin"), None);
    assert_eq!(r.read("tests/t.rs"), "#[test]\nfn t() {}\n");
    assert!(stops(&r.dir).is_empty());

    let out = r.bash("git apply .makiba-keep/change.patch");
    assert!(out.passed(), "{out:?}");
    for (p, b) in &changed {
        assert_eq!(r.bytes(p).as_ref(), Some(b), "{p} put back");
    }
    assert!(
        r.bash(&format!(
            "git add {CHANGE} tests/t.rs && git commit -qm change"
        ))
        .passed()
    );
    assert_eq!(r.push_check(), None);
    assert!(stops(&r.dir).is_empty());
}

/// A kept patch whose reverse writes bytes no file tool wrote passes the hook in the worktree
/// (Issue 2006 puts the content boundary at the push) and is refused at the push.
#[test]
fn a_kept_patch_of_other_bytes_is_refused_at_the_push() {
    let r = run("t2");
    std::fs::write(
        r.path(".makiba-keep/change.patch"),
        "--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-other\n+beta\n",
    )
    .unwrap();
    let out = r.bash("git apply -R .makiba-keep/change.patch");
    assert!(out.passed(), "{out:?}");
    assert_eq!(r.read("b.txt"), "other\n");
    assert!(r.bash("git commit -qam other").passed());
    let why = r
        .push_check()
        .expect("bytes no file tool wrote are refused");
    assert!(why.contains("b.txt"), "{why}");
}

/// Badly formatted work in a tracked file (an Edit) and a new one (a Write).
fn unformatted(r: &Run) {
    assert!(
        r.edit(
            "src/lib.rs",
            "mod old;\n",
            "mod new;\nmod old;\n\npub fn  bad( ){}\n"
        )
        .passed()
    );
    assert!(r.write("src/new.rs", "pub fn  f( ){}\n").passed());
}

/// The formatter's check form writes nothing; the Edits of what it shows are pushable.
#[test]
fn the_formatter_check_form_then_edit_is_pushable() {
    let r = run("t3");
    unformatted(&r);
    let (lib, new) = (r.read("src/lib.rs"), r.read("src/new.rs"));
    let out = r.bash_exit("cargo fmt --all -- --check", 1);
    assert!(out.passed(), "{out:?}");
    assert_eq!((r.read("src/lib.rs"), r.read("src/new.rs")), (lib, new));
    assert!(r.edit("src/lib.rs", "fn  bad( ){}", "fn bad() {}").passed());
    assert!(r.edit("src/new.rs", "fn  f( ){}", "fn f() {}").passed());
    assert!(r.bash("cargo fmt --all -- --check").passed());
    assert!(
        r.bash("git add src/lib.rs src/new.rs && git commit -qm formatted")
            .passed()
    );
    assert_eq!(r.push_check(), None);
    assert!(stops(&r.dir).is_empty());
}

/// A formatter run through Bash is undone in a tracked file and in a new one a file tool wrote
/// (Issue 2343); what is left is the file tools' bytes, which the push lets through.
#[test]
fn a_formatter_run_through_bash_is_undone_or_refused() {
    let r = run("t4");
    unformatted(&r);
    let lib = r.read("src/lib.rs");
    let out = r.bash("cargo fmt --all");
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("src/lib.rs"), "{}", out.err);
    assert!(out.err.contains("src/new.rs"), "{}", out.err);
    assert_eq!(r.read("src/lib.rs"), lib);
    assert_eq!(r.read("src/new.rs"), "pub fn  f( ){}\n");
    assert!(
        r.bash("git add src/new.rs && git commit -qm unformatted")
            .passed()
    );
    assert_eq!(r.push_check(), None);
    assert!(stops(&r.dir).is_empty());
}
