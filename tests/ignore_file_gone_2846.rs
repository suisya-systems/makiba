//! Issue 2846: a call that takes away or changes an ignore file no commit holds shows the build
//! files git ignored until then. The check after the call (`makiba hook tracked-files`, step S-27)
//! leaves them in place, unread, unjudged and with no certificate, and the run goes on with no
//! question to the person; the push refuses them, a symbolic link among them too. What the loss of
//! that file does not account for still stops the run: a shown file that is staged, a folder
//! another rule hid, a nested repository, a change of a committed ignore file.
//!
//! The harness is a cut of tests/tracked_unstage_2453.rs's: the built hook driven with the
//! payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree, or
//! the bytes a file tool writes; makibad's pass and the push's check run in this process.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, TrackedFiles, push_refusal};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::{certified, stops};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The build files of the large case.
const MANY: usize = 3000;

fn git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_env(dir, args, &[])
}

/// The root of the organization's folders and the project `p`, made once per process: a file, a
/// link to it, and an ignore file of its own in `lib/`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("lib")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("lib/.gitignore"), "/out/\n").unwrap();
        std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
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
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    ids: AtomicU64,
}

/// An `in_use` code run of `task` on `makiba/<task>` made from `main`, with its tracked-files
/// folder and its keep folder as prepare makes them. No call of it has run yet.
fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    let repo = root.join("repos/p");
    run_repo::create(&repo, &gitdir, &tree, &branch, "main", &hooks).unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    let home = root.join(format!("home-{task}"));
    for d in [&dir, &home, &tree.join(".makiba-keep")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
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
        task: task.into(),
        state,
        gitdir,
        tree,
        dir,
        home,
        base: git(&repo, &["rev-parse", "main"]),
        ids: AtomicU64::new(0),
    }
}

impl Run {
    /// A run whose Write made the uncommitted `.gitignore` that hides `build/`.
    fn with_ignore_file(task: &str) -> Run {
        let r = run(task);
        assert_eq!(r.write(".gitignore", "/build/\n").code, 0);
        r
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    /// A file a build would make: put there by the test, outside every call.
    fn put(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> Out {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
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
        Out {
            code: out.status.code().unwrap_or(-1),
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// A whole call: its pre-hook, which must pass, `act`, and its post-hook's answer.
    fn call(&self, tool: &str, input: &Value, act: impl FnOnce()) -> Out {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let pre = self.hook("PreToolUse", tool, input, &id);
        assert_eq!(pre.code, 0, "the pre-hook of {input}: {:.400}", pre.err);
        act();
        self.hook("PostToolUse", tool, input, &id)
    }

    fn write(&self, rel: &str, content: &str) -> Out {
        let input = json!({"file_path": self.path(rel), "content": content});
        self.call("Write", &input, || self.put(rel, content))
    }

    fn bash(&self, command: &str) -> Out {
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

    /// The call passed and the run goes on: no stop, and the next call passes.
    fn goes_on(&self, out: &Out, what: &str) {
        assert_eq!(out.code, 0, "{what}: {:.400}", out.err);
        assert_eq!(self.stopped().len(), 0, "{what}: no stop");
        let next = self.bash("true");
        assert_eq!(next.code, 0, "{what}, the next call: {:.400}", next.err);
    }

    /// makibad's pass over the run's folder, then how many entries wait for the person.
    fn entries(&self) -> i64 {
        let db = self.state.join("state.db");
        TrackedFiles::new(&self.state)
            .pass(&StateWriter::open(&db).unwrap())
            .unwrap();
        Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    /// Everything git shows committed by the test, outside every call.
    fn commit_all(&self) {
        git(&self.tree, &["add", "-A"]);
        git(&self.tree, &["commit", "-q", "--no-verify", "-m", "x"]);
    }

    /// What the push says of the branch's head over `base`: `None` when it lets it through.
    fn push_over(&self, base: &str) -> Option<String> {
        push_refusal(
            &self.state.join("git-hooks"),
            &self.gitdir,
            &self.task,
            &format!("makiba/{}", self.task),
            base,
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }

    fn push(&self) -> Option<String> {
        self.push_over(&self.base)
    }
}

/// The sighting: thousands of build files, and a Bash call that takes the new ignore file away.
#[test]
fn thousands_of_files_shown_by_the_loss_of_a_new_ignore_file_do_not_stop_the_run() {
    let r = Run::with_ignore_file("many");
    for i in 0..MANY {
        r.put(&format!("build/deps/unit-{i}.o"), &format!("{i}\n"));
    }
    let certs = certified(&r.dir).len();

    let out = r.bash("rm -f .gitignore");
    r.goes_on(&out, "the ignore file taken away");
    assert_eq!(r.entries(), 0, "the person is asked nothing");
    let left = std::fs::read_dir(r.path("build/deps")).unwrap().count();
    assert_eq!(left, MANY, "no build file is removed");
    assert_eq!(certified(&r.dir).len(), certs, "none is certified");

    // One is enough for the push, which asks git about each file it refuses.
    for i in 1..MANY {
        std::fs::remove_file(r.path(&format!("build/deps/unit-{i}.o"))).unwrap();
    }
    r.commit_all();
    let why = r.push().expect("the push refuses a build file");
    assert!(why.contains("build/deps/unit-0.o"), "{why}");
}

/// The ignore file counts as uncommitted when it is only marked in the index, and when it was
/// there before the run's first call and is changed in place.
#[test]
fn an_ignore_file_only_marked_or_older_than_the_run_counts_too() {
    let marked = Run::with_ignore_file("marked");
    marked.put("build/a.o", "a\n");
    assert_eq!(marked.bash("git add -N .gitignore").code, 0);
    let out = marked.bash("rm -f .gitignore");
    marked.goes_on(&out, "marked with add -N");
    assert!(marked.path("build/a.o").exists());

    let older = run("older");
    older.put(".gitignore", "/build/\n");
    older.put("build/a.o", "a\n");
    assert_eq!(older.bash("true").code, 0);
    let out = older.bash("printf '/other/\\n' > .gitignore");
    older.goes_on(&out, "there before the first call, rewritten");
    assert!(older.path("build/a.o").exists());
}

/// Bash changes the ignore file a Write made: that change is undone as any other, with no stop.
#[test]
fn a_bash_change_of_a_written_ignore_file_is_undone_and_the_run_goes_on() {
    let r = Run::with_ignore_file("rewritten");
    r.put("build/a.o", "a\n");
    let out = r.bash("printf '/other/\\n' > .gitignore");
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.err.contains(".gitignore"), "{out:?}");
    assert_eq!(r.stopped(), Vec::<String>::new());
    let now = std::fs::read_to_string(r.path(".gitignore")).unwrap();
    assert_eq!(now, "/build/\n", "the Write's bytes are back");
    assert!(r.path("build/a.o").exists());
    assert_eq!(r.bash("true").code, 0);
}

/// A file left unjudged is not read, so one that cannot be opened stops nothing.
#[test]
fn a_shown_file_is_not_read() {
    let closed = |r: &Run| {
        r.put("build/closed.o", "c\n");
        let mode = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(r.path("build/closed.o"), mode).unwrap();
    };
    let removed = Run::with_ignore_file("closed-rm");
    closed(&removed);
    let out = removed.bash("rm -f .gitignore");
    removed.goes_on(&out, "rm");

    let applied = Run::with_ignore_file("closed-apply");
    closed(&applied);
    assert_eq!(applied.bash("git add -N .gitignore").code, 0);
    let patch = git(&applied.tree, &["diff", "--binary"]);
    applied.put(".makiba-keep/change.patch", &format!("{patch}\n"));
    let out = applied.bash("git apply -R .makiba-keep/change.patch");
    assert!(!applied.path(".gitignore").exists());
    applied.goes_on(&out, "git apply -R alone");
}

/// Each shown folder is answered for by the rule that hid it: the loss of one ignore file says
/// nothing of a folder another source hid, nor of anything once a committed ignore file changed.
#[test]
fn only_the_folders_the_lost_ignore_file_hid_are_left() {
    let r = run("two-sources");
    let exclude = r.gitdir.join("info/exclude");
    std::fs::write(&exclude, "/.makiba-keep/\n/build/\n").unwrap();
    assert_eq!(r.write("sub/.gitignore", "/deep/\n").code, 0);
    r.put("sub/deep/mine.o", "m\n");
    r.put("build/other.o", "o\n");
    let out = r.bash(&format!(
        "rm -f sub/.gitignore && printf '/.makiba-keep/\\n' > '{}'",
        exclude.display()
    ));
    assert_eq!(out.code, 2, "the folder of info/exclude stops the run");
    let causes = r.stopped();
    assert_eq!(causes.len(), 1, "{causes:?}");
    assert!(causes[0].contains("build/other.o"), "{causes:?}");
    assert!(!causes[0].contains("sub/deep/mine.o"), "{causes:?}");

    // A committed ignore file out of the index before the first call: unchanged, then changed.
    for (task, change) in [
        ("committed-kept", ""),
        ("committed-changed", "lib/.gitignore"),
    ] {
        let r = run(task);
        git(&r.tree, &["rm", "-q", "--cached", "lib/.gitignore"]);
        assert_eq!(r.write(".gitignore", "/build/\n").code, 0);
        r.put("build/a.o", "a\n");
        if change.is_empty() {
            let out = r.bash("rm -f .gitignore");
            r.goes_on(&out, "the committed ignore file as it was");
        } else {
            let out = r.bash(&format!("rm -f .gitignore && printf '' > {change}"));
            assert_eq!(out.code, 2, "{out:?}");
            assert_eq!(r.stopped().len(), 1, "a committed ignore file changed");
        }
    }
}

/// A shown file that is staged still stops the run, as does a nested repository under the folder,
/// beside plain files that alone would not.
#[test]
fn a_staged_file_and_a_nested_repository_still_stop() {
    for (task, before, line) in [
        ("plain", "true", "rm -f .gitignore"),
        ("staged", "true", "rm -f .gitignore && git add build/a.o"),
        (
            "nested",
            "git init -q build/repo && printf 'x\\n' > build/repo/f",
            "rm -f .gitignore",
        ),
    ] {
        let r = Run::with_ignore_file(task);
        r.put("build/a.o", "a\n");
        assert_eq!(r.bash(before).code, 0, "{task}");
        let out = r.bash(line);
        if task == "plain" {
            r.goes_on(&out, task);
        } else {
            assert_eq!(out.code, 2, "{task}: {out:?}");
            assert_eq!(r.stopped().len(), 1, "{task}");
            assert_eq!(r.entries(), 1, "{task}: the person is asked");
        }
    }
}

/// No file tool writes a symbolic link: the push refuses one that no trusted commit holds as a
/// link, however it came, and whatever regular file has the bytes of its target.
#[test]
fn the_push_refuses_a_link_no_trusted_commit_holds() {
    // Shown by the loss of the ignore file.
    let r = Run::with_ignore_file("link-shown");
    std::fs::create_dir_all(r.path("build")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", r.path("build/l")).unwrap();
    let out = r.bash("rm -f .gitignore");
    r.goes_on(&out, "a link shown");
    r.commit_all();
    let why = r.push().expect("the push refuses the link");
    assert!(why.contains("build/l"), "{why}");

    // Put later in the place of a file left unjudged.
    let r = Run::with_ignore_file("link-later");
    r.put("build/f", "f\n");
    assert_eq!(r.bash("rm -f .gitignore").code, 0);
    let out = r.bash("rm -f build/f && ln -s ../a.txt build/f");
    r.goes_on(&out, "a file replaced by a link");
    r.commit_all();
    let why = r.push().expect("the push refuses the later link");
    assert!(why.contains("build/f"), "{why}");

    // Its target's bytes are a certified regular file's, or a trusted one's.
    let r = Run::with_ignore_file("link-certified");
    std::fs::create_dir_all(r.path("build")).unwrap();
    std::os::unix::fs::symlink("some/target", r.path("build/l")).unwrap();
    std::os::unix::fs::symlink("alpha\n", r.path("build/m")).unwrap();
    assert_eq!(r.write("n.txt", "some/target").code, 0);
    assert_eq!(r.bash("rm -f .gitignore").code, 0);
    r.commit_all();
    let why = r.push().expect("the push refuses both links");
    assert!(why.contains("build/l in commit"), "{why}");
    assert!(why.contains("build/m in commit"), "{why}");
    assert!(!why.contains("n.txt in commit"), "{why}");
}

/// A link the base holds passes, also once the base has moved on and holds another in its place;
/// so does the Write's file beside it.
#[test]
fn the_push_still_sends_a_branch_over_the_links_of_its_base() {
    let r = Run::with_ignore_file("link-base");
    r.put("build/a.o", "a\n");
    assert_eq!(r.write("n.txt", "new\n").code, 0);
    let out = r.bash("rm -f .gitignore");
    r.goes_on(&out, "beside a written file");
    std::fs::remove_dir_all(r.path("build")).unwrap();
    r.commit_all();
    assert_eq!(r.push(), None);

    // The base's next commit points the link elsewhere; the branch still holds the old one.
    r.put(".makiba-keep/target", "lib/.gitignore");
    let target = r.path(".makiba-keep/target");
    let blob = git(
        &r.tree,
        &[
            "hash-object",
            "-w",
            "--no-filters",
            &target.to_string_lossy(),
        ],
    );
    let index = r.state.join("base-index");
    let env = [("GIT_INDEX_FILE", index.to_str().unwrap())];
    git_env(&r.tree, &["read-tree", &r.base], &env);
    let entry = format!("120000,{blob},link");
    git_env(&r.tree, &["update-index", "--cacheinfo", &entry], &env);
    let tree = git_env(&r.tree, &["write-tree"], &env);
    let moved = git(
        &r.tree,
        &["commit-tree", &tree, "-p", &r.base, "-m", "moved"],
    );
    assert_eq!(r.push_over(&moved), None);
}
