//! Issue 2364: a worker's Bash call that makes a new file of its worktree (a heredoc), or that
//! puts back with `git apply` bytes no file tool wrote, is refused by the check after the call
//! (`makiba hook tracked-files`) and undone, with words naming the Write tool, not only at the
//! push; a Write of the same file passes, and a kept patch that gives back a file tool's bytes is
//! still put back.
//!
//! The harness is a copy of tests/untracked_bash_edit_2343.rs's: the built hook driven with the
//! payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree, or
//! the bytes a file tool writes.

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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The project: one tracked file and an ignore line for `ignored/`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/ignored/\n").unwrap();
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

struct Run {
    task: String,
    branch: String,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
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
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"])
        .trim()
        .to_string();
    Run {
        task: task.into(),
        branch,
        hooks,
        gitdir,
        tree,
        dir,
        home,
        base,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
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

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    /// A whole Write call of `content` to `rel`; its folder is made first, as the tool does.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let id = self.id();
        let pre = self.hook(&self.payload("PreToolUse", "Write", &input, &id));
        assert_eq!(pre.code, 0, "the pre-hook of the Write of {rel}: {pre:?}");
        let path = self.tree.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        self.hook(&self.payload("PostToolUse", "Write", &input, &id))
    }

    /// A whole Bash call: its pre-hook (which must pass), the line run in the worktree, its
    /// post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let input = json!({"command": command});
        let id = self.id();
        let pre = self.hook(&self.payload("PreToolUse", "Bash", &input, &id));
        assert_eq!(pre.code, 0, "the pre-hook of {command:?}: {pre:?}");
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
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
            .unwrap();
        assert!(status.success(), "{command} failed");
        self.hook(&self.payload("PostToolUse", "Bash", &input, &id))
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    /// The kept patch `.makiba-keep/change.patch` with `text`, as a worker's earlier step left it.
    fn keep_patch(&self, text: &str) {
        let keep = self.path(".makiba-keep");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("change.patch"), text).unwrap();
    }

    /// What the push says of the branch's head: `None` when it lets it through.
    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            git(&self.tree, &["rev-parse", "HEAD"]).trim(),
            &Ledger::default(),
        )
        .unwrap()
    }

    /// Whether a stop of the run stands.
    fn stopped(&self) -> bool {
        !makiba::hooks::tracked_files::stops(&self.dir).is_empty()
    }
}

const BODY: &str = "#[test]\nfn x() {}\n";

/// A patch that changes the tracked a.txt to bytes no file tool wrote.
const OTHER_A: &str =
    "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-alpha\n+alpha other\n";

/// A patch that makes the new file `rel` with the one line `line`.
fn new_file_patch(rel: &str, line: &str) -> String {
    format!(
        "diff --git a/{rel} b/{rel}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1 @@\n+{line}\n"
    )
}

#[test]
fn a_heredoc_that_makes_a_new_file_is_refused_and_a_write_of_it_passes() {
    let r = run("heredoc");
    let out = r.bash("mkdir -p tests && cat > tests/x.rs <<'EOF'\n#[test]\nfn x() {}\nEOF");
    assert_eq!(out.code, 2, "the heredoc is refused at the call: {out:?}");
    assert!(out.err.contains("tests/x.rs"), "{out:?}");
    assert!(out.err.contains("Write tool"), "{out:?}");
    assert!(!r.path("tests/x.rs").exists(), "the new file is removed");
    assert!(!r.stopped(), "a refusal, not a stop");

    let w = r.write("tests/x.rs", BODY);
    assert_eq!(w.code, 0, "a Write of the same file passes: {w:?}");
    assert_eq!(r.read("tests/x.rs"), BODY);
    let out = r.bash("git add tests/x.rs && git commit -qm x");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        r.push_check(),
        None,
        "the push lets the Write's file through"
    );
}

#[test]
fn heredocs_into_the_keep_folder_or_an_ignored_folder_run() {
    let r = run("keepheredoc");
    std::fs::create_dir_all(r.path(".makiba-keep")).unwrap();
    let out = r.bash("cat > .makiba-keep/n.txt <<'EOF'\nkept\nEOF");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(r.read(".makiba-keep/n.txt"), "kept\n");
    let out = r.bash("mkdir -p ignored && cat > ignored/n.txt <<'EOF'\nignored\nEOF");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(r.read("ignored/n.txt"), "ignored\n");
    assert!(!r.stopped());
}

#[test]
fn a_git_apply_of_bytes_no_file_tool_wrote_onto_a_tracked_file_is_refused() {
    let r = run("applyother");
    r.keep_patch(OTHER_A);
    let out = r.bash("git apply .makiba-keep/change.patch");
    assert_eq!(out.code, 2, "the apply is refused at the call: {out:?}");
    assert!(out.err.contains("a.txt"), "{out:?}");
    assert!(out.err.contains("Write tool"), "{out:?}");
    assert_eq!(
        r.read("a.txt"),
        "alpha\n",
        "a.txt is back at its committed bytes"
    );
    assert!(!r.stopped(), "a refusal, not a stop");
}

#[test]
fn a_kept_patch_of_a_writes_bytes_goes_out_and_back() {
    let r = run("applywrite");
    assert_eq!(r.write("a.txt", "alpha written\n").code, 0);
    let patch = git(&r.tree, &["diff", "--binary", "--", "a.txt"]);
    r.keep_patch(&patch);
    let out = r.bash("git apply -R .makiba-keep/change.patch");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(r.read("a.txt"), "alpha\n");
    let out = r.bash("git apply .makiba-keep/change.patch");
    assert_eq!(out.code, 0, "the Write's bytes are put back: {out:?}");
    assert_eq!(r.read("a.txt"), "alpha written\n");
    assert!(!r.stopped());
}

#[test]
fn a_git_apply_that_makes_a_new_file_passes_only_with_a_file_tools_bytes() {
    let r = run("applynew");
    r.keep_patch(&new_file_patch("n.txt", "other"));
    let out = r.bash("git apply .makiba-keep/change.patch");
    assert_eq!(out.code, 2, "bytes no file tool wrote are refused: {out:?}");
    assert!(out.err.contains("n.txt"), "{out:?}");
    assert!(out.err.contains("Write tool"), "{out:?}");
    assert!(!r.path("n.txt").exists(), "the new file is removed");

    assert_eq!(r.write("m.txt", "made\n").code, 0);
    assert_eq!(r.bash("rm -f m.txt").code, 0);
    r.keep_patch(&new_file_patch("m.txt", "made"));
    let out = r.bash("git apply .makiba-keep/change.patch");
    assert_eq!(out.code, 0, "the Write's bytes are put back: {out:?}");
    assert_eq!(r.read("m.txt"), "made\n");
    // Put back from a file tool's bytes, it is held as a file the Write tool made.
    // GNU's `-i` takes no suffix word, macOS's takes one (here empty).
    let sed = if cfg!(target_os = "macos") {
        "sed -i '' 's/made/sed/' m.txt"
    } else {
        "sed -i 's/made/sed/' m.txt"
    };
    let out = r.bash(sed);
    assert_eq!(out.code, 2, "a later Bash change of it is refused: {out:?}");
    assert_eq!(r.read("m.txt"), "made\n");
    assert!(!r.stopped());
}

#[test]
fn a_new_file_made_and_staged_in_one_call_is_undone_without_a_stop() {
    let r = run("staged");
    let out = r.bash("printf 'y\\n' > y.txt && git add y.txt");
    assert_eq!(out.code, 2, "{out:?}");
    // Issue 2453: staged only, with no commit: taken out of the index too; the run goes on.
    assert!(
        !r.stopped(),
        "an index-only new file is undone without a stop"
    );
    assert!(!r.tree.join("y.txt").exists());
    assert!(git(&r.tree, &["ls-files", "--", "y.txt"]).is_empty());
}
