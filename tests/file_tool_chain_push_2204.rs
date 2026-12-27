//! Issue 2204: every content a file tool produced for a path in a run (each Write and each Edit
//! result) passes the push in any commit that holds it, while content a Bash write made is still
//! refused.
//!
//! The harness is a small copy of tests/take_change_out_2140.rs's: the built hook is driven with
//! the payloads Claude Code sends, a Bash line runs by `bash -c` in the worktree, a file tool's
//! call writes the bytes its input determines, and the push check runs in this process.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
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

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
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

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    /// The hook's exit code.
    fn hook(&self, payload: &Value) -> i32 {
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
        child
            .wait_with_output()
            .unwrap()
            .status
            .code()
            .unwrap_or(-1)
    }

    fn call<F: FnOnce()>(&self, tool: &str, input: &Value, act: F) -> i32 {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let payload = |event: &str| {
            json!({
                "hook_event_name": event, "tool_name": tool, "tool_input": input,
                "tool_use_id": id, "cwd": self.tree, "session_id": "s",
            })
        };
        assert_eq!(self.hook(&payload("PreToolUse")), 0, "pre-hook of {tool}");
        act();
        self.hook(&payload("PostToolUse"))
    }

    fn sh(&self, command: &str) {
        let code = Command::new("bash")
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
            .code();
        assert_eq!(code, Some(0), "{command}");
    }

    /// A whole Bash call: the post-hook's exit code.
    fn bash(&self, command: &str) -> i32 {
        self.call("Bash", &json!({"command": command}), || self.sh(command))
    }

    fn edit(&self, rel: &str, old: &str, new: &str) -> i32 {
        let input = json!({"file_path": self.path(rel), "old_string": old, "new_string": new});
        self.call("Edit", &input, || {
            let text = self.read(rel);
            assert!(text.contains(old), "{rel} holds no {old:?}");
            std::fs::write(self.path(rel), text.replacen(old, new, 1)).unwrap();
        })
    }

    fn write(&self, rel: &str, content: &str) -> i32 {
        let input = json!({"file_path": self.path(rel), "content": content});
        self.call("Write", &input, || {
            std::fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
            std::fs::write(self.path(rel), content).unwrap();
        })
    }

    fn commit(&self, msg: &str) {
        assert_eq!(
            self.bash(&format!("git add docs/notes.md && git commit -qm {msg}")),
            0
        );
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

/// A file written with Write, edited with Edit, committed, edited again and committed again
/// pushes: each commit's bytes are a file tool's result.
#[test]
fn a_file_committed_between_edits_pushes() {
    let r = run("c1");
    assert_eq!(r.write("docs/notes.md", "one\ntwo\nthree\n"), 0);
    assert_eq!(r.edit("docs/notes.md", "two", "TWO"), 0);
    assert_eq!(r.edit("docs/notes.md", "three", "THREE"), 0);
    r.commit("first");
    assert_eq!(r.edit("docs/notes.md", "one", "ONE"), 0);
    r.commit("second");
    assert_eq!(r.edit("docs/notes.md", "ONE", "1"), 0);
    r.commit("third");
    assert_eq!(r.push_check(), None);
}

/// A Bash call refused after the tracked-files pre-hook ran has no post-hook; the chain still pushes.
#[test]
fn a_bash_call_that_never_posted_does_not_break_the_chain() {
    let r = run("c3");
    assert_eq!(r.write("docs/notes.md", "one\ntwo\nthree\n"), 0);
    assert_eq!(r.edit("docs/notes.md", "two", "TWO"), 0);
    let pre = json!({
        "hook_event_name": "PreToolUse", "tool_name": "Bash",
        "tool_input": {"command": "cat > docs/notes.md <<'EOF'\nx\nEOF"},
        "tool_use_id": "toolu_orphan", "cwd": r.tree, "session_id": "s",
    });
    assert_eq!(r.hook(&pre), 0);
    assert_eq!(r.edit("docs/notes.md", "three", "THREE"), 0);
    r.commit("first");
    assert_eq!(r.edit("docs/notes.md", "one", "ONE"), 0);
    r.commit("second");
    assert_eq!(r.push_check(), None);
}

/// An Edit whose result is not the bytes its input determines, with no Bash call near it: the push
/// refuses a later Edit that starts from them, and lets it through once the whole file is written.
#[test]
fn an_edit_whose_bytes_differ_from_its_input_with_no_bash() {
    for (task, whole) in [("c4", false), ("c5", true)] {
        let r = run(task);
        assert_eq!(r.write("docs/notes.md", "one\ntwo\nthree\n"), 0);
        let input =
            json!({"file_path": r.path("docs/notes.md"), "old_string": "two", "new_string": "TWO"});
        let code = r.call("Edit", &input, || {
            std::fs::write(r.path("docs/notes.md"), "one\nTWO!\nthree\n").unwrap();
        });
        assert_eq!(code, 2, "the hook says that the bytes are not certified");
        if whole {
            assert_eq!(r.write("docs/notes.md", "one\nTWO\nthree\n"), 0);
        }
        assert_eq!(r.edit("docs/notes.md", "three", "THREE"), 0);
        r.commit("first");
        let why = r.push_check();
        assert_eq!(why.is_none(), whole, "{why:?}");
        assert!(why.is_none_or(|w| w.contains("docs/notes.md")));
    }
}

/// A file a Bash call wrote, committed between a file tool's commits, is still refused, and the
/// file tool's own file stays through.
#[test]
fn a_bash_write_between_the_commits_is_refused() {
    let r = run("c2");
    // A file whose bytes are no file tool's, there (untracked) before the run's first call
    // (Issue 2364: a Bash call that made it would be refused).
    std::fs::create_dir_all(r.path("docs")).unwrap();
    std::fs::write(r.path("docs/other.md"), "from bash\n").unwrap();
    assert_eq!(r.write("docs/notes.md", "one\ntwo\n"), 0);
    r.commit("first");
    assert_eq!(r.bash("git add docs/other.md && git commit -qm second"), 0);
    assert_eq!(r.edit("docs/notes.md", "two", "TWO"), 0);
    r.commit("third");
    let why = r.push_check().expect("bash bytes are refused");
    assert!(why.contains("docs/other.md"), "{why}");
    assert!(!why.contains("docs/notes.md"), "{why}");
}
