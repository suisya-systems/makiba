//! Issue 2453: a worker's Bash call that makes a new file in its worktree and stages it, with no
//! commit, is undone whole by the check after the call (`makiba hook tracked-files`, step S-27):
//! the file leaves the worktree and the index, the call is refused naming the Write tool, the run
//! is not stopped and the person is asked nothing; makibad records the undo as the event
//! `tracked_write_undone` and tells the secretary. A commit of such a file, or a staged change of
//! a tracked file beside it, still stops the run as before.
//!
//! The harness is a cut of tests/tracked_files_after_2006.rs's: the built hook driven with the
//! payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree, or
//! the bytes a file tool writes; makibad's pass runs in this process.

use makiba::daemon::tracked_files::TrackedFiles;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::stops;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const ALPHA: &str = "alpha\n";

/// The Bash line of the sighting: a new test file written by a here-document, then staged.
const MAKE_AND_STAGE: &str = "mkdir -p tests && cat > tests/kind.rs <<'EOF'\n#[test]\nfn kind() {}\nEOF\ngit add tests/kind.rs";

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

/// The root of the organization's folders and the project `p`, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), ALPHA).unwrap();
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
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    home: PathBuf,
    ids: AtomicU64,
}

/// An `in_use` code run of `task` on `makiba/<task>` made from `main`, with its tracked-files
/// folder as prepare makes it.
fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(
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
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("in_use"),
        branch: Some(&branch),
        ..Default::default()
    })
    .unwrap();
    Run {
        state,
        gitdir,
        tree,
        dir,
        tmp,
        home,
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    /// The hook run with `payload`, its variables given to its child alone.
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

    fn pre(&self, tool: &str, input: &Value) -> (String, Out) {
        let id = self.id();
        let out = self.hook(&self.payload("PreToolUse", tool, input, &id));
        (id, out)
    }

    fn post(&self, id: &str, tool: &str, input: &Value) -> Out {
        self.hook(&self.payload("PostToolUse", tool, input, id))
    }

    /// A whole Bash call: its pre-hook (which must pass), the line run in the worktree as the
    /// worker's Bash runs it, its post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let input = json!({"command": command});
        let (id, pre) = self.pre("Bash", &input);
        assert!(pre.passed(), "the pre-hook of {command:?}: {pre:?}");
        let status = Command::new("bash")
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
            .unwrap();
        assert!(status.success(), "{command} failed");
        self.post(&id, "Bash", &input)
    }

    /// A whole Write call; its folder is made first, as the tool does.
    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "content": content});
        let (id, pre) = self.pre("Write", &input);
        assert!(pre.passed(), "the pre-hook of the Write of {rel}: {pre:?}");
        std::fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
        std::fs::write(self.path(rel), content).unwrap();
        self.post(&id, "Write", &input)
    }

    fn report(&self, state: &str) -> Out {
        let input = json!({"state": state, "text": "x"});
        self.pre("mcp__makiba__report", &input).1
    }

    fn stop_count(&self) -> usize {
        stops(&self.dir).len()
    }

    /// The names in the hook's folder of undo records.
    fn undo_records(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.join("undone"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// What git says of the worktree and its index.
    fn git_view(&self) -> (String, String) {
        (
            git(
                &self.tree,
                &["status", "--porcelain", "--untracked-files=all"],
            ),
            git(&self.tree, &["ls-files", "-s"]),
        )
    }

    fn pass(&self) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        TrackedFiles::new(&self.state).pass(&w).unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn strings(&self, sql: &str) -> Vec<String> {
        let c = self.conn();
        let mut q = c.prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The sighting of the Issue: the file is gone from the worktree and the index, the call is
/// refused naming the Write tool, no stop and no pending entry; makibad records the undo once and
/// tells the secretary; the run goes on.
#[test]
fn a_new_file_made_and_staged_by_bash_is_undone_and_the_run_goes_on() {
    let r = run("u1");
    let before = r.git_view();

    let out = r.bash(MAKE_AND_STAGE);
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("tests/kind.rs"), "{out:?}");
    assert!(out.err.contains("Write tool"), "{out:?}");
    assert!(out.err.contains("taken out of the index"), "{out:?}");
    assert!(!out.err.contains("the run is stopped"), "{out:?}");
    assert_eq!(r.stop_count(), 0, "no stop is written");
    assert!(!r.path("tests/kind.rs").exists(), "the file is removed");
    assert_eq!(
        r.git_view(),
        before,
        "the worktree and the index are as before the call"
    );
    assert_eq!(r.undo_records().len(), 1, "{:?}", r.undo_records());

    r.pass();
    assert_eq!(
        r.strings(
            "SELECT json_extract(payload_json, '$.paths') FROM events
              WHERE kind = 'tracked_write_undone'"
        ),
        vec![r#"["tests/kind.rs"]"#.to_string()]
    );
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_stopped'"),
        0
    );
    assert_eq!(
        r.count("SELECT count(*) FROM pending"),
        0,
        "no pending entry"
    );
    let notices = r.strings(
        "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
            AND recipient = 'secretary'",
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("tests/kind.rs"), "{notices:?}");
    assert!(notices[0].contains("the run goes on"), "{notices:?}");
    assert!(r.undo_records().is_empty(), "{:?}", r.undo_records());

    // A second pass records nothing more.
    r.pass();
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_undone'"),
        1
    );
    assert_eq!(
        r.count("SELECT count(*) FROM messages WHERE kind = 'notice' AND sender = 'makibad'"),
        1
    );

    // The run goes on: the file written with the Write tool is staged, and a done report passes.
    assert!(r.write("tests/kind.rs", "#[test]\nfn kind() {}\n").passed());
    let add = r.bash("git add tests/kind.rs");
    assert!(add.passed(), "{add:?}");
    assert!(
        git(&r.tree, &["ls-files", "--", "tests/kind.rs"]).contains("tests/kind.rs"),
        "the Write tool's file is staged"
    );
    assert!(r.report("done").passed());
    assert_eq!(r.stop_count(), 0);
}

/// The same file committed in the same call: the stop and the person's entry stay as they were.
#[test]
fn the_same_with_a_commit_still_stops_the_run() {
    let r = run("u2");
    let out = r.bash(&format!("{MAKE_AND_STAGE} && git commit -qm x"));
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("the run is stopped"), "{out:?}");
    assert_eq!(r.stop_count(), 1);
    assert!(r.undo_records().is_empty(), "{:?}", r.undo_records());
    assert!(r.report("done").refused());
    r.pass();
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_stopped'"),
        1
    );
    assert_eq!(
        r.count("SELECT count(*) FROM events WHERE kind = 'tracked_write_undone'"),
        0
    );
    assert_eq!(r.count("SELECT count(*) FROM pending"), 1);
}

/// A new file staged beside a staged Bash change of a tracked file: the stop stays, and the hook
/// takes nothing out of the index.
#[test]
fn a_new_file_staged_beside_a_staged_tracked_change_still_stops() {
    let r = run("u3");
    let out = r.bash("printf 'x\\n' > a.txt && printf 'n\\n' > new.txt && git add a.txt new.txt");
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("the run is stopped"), "{out:?}");
    assert_eq!(r.stop_count(), 1);
    assert!(r.undo_records().is_empty(), "{:?}", r.undo_records());
    assert!(
        git(&r.tree, &["ls-files", "--", "new.txt"]).contains("new.txt"),
        "the new file's index entry is left to the person's answer"
    );
}
