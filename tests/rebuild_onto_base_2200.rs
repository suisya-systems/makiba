//! Issue 2200 (follow-up of Issue 2188, step S-27): a worker rebuilds a branch it never pushed onto
//! a newer base, test commit first, in the one way its rules name, and the tracked-files hook and
//! deny-dangerous-git accept every step, also when a call another hook refused holds the hook's
//! judging back.
//!
//! The stop of the incident: Claude Code runs a matcher's PreToolUse hooks side by side, so the
//! tracked-files pre-hook records a call another hook refuses, and that call never posts. Until
//! the record goes stale (60 s) every later call is judged in one batch, where a file tool's
//! record used to hide the later git steps on its path. The `refused` helper sends such a
//! pre-hook with no post; `age` moves it past the stale limit, so the held batch is judged at the
//! next call, as the run's next call did.
//!
//! The harness is a small copy of tests/take_change_out_2140.rs's: the built hook is driven with
//! the payloads Claude Code sends, a Bash line runs by `bash -c` in the worktree, a file tool's call
//! writes the bytes its input determines, and the push check runs in this process. Each project
//! here has a repository of its own, so that one test moving its main moves no other's.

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

const README: &str = "readme\n";
const NOTES: &str = "one\ntwo\nthree\nfour\nfive\n";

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

/// The root of the folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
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

/// A project `name` with `files` on main, pushed to an origin of its own: its clone.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = root();
    let repo = root.join("repos").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (rel, text) in files {
        if let Some(dir) = Path::new(rel).parent() {
            std::fs::create_dir_all(repo.join(dir)).unwrap();
        }
        std::fs::write(repo.join(rel), text).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    repo
}

/// main of `repo` moves on: `change` writes files in the clone (`None` removes one), committed
/// and pushed, and fetched by the clone, where a run's fetch reads it.
fn main_moves(repo: &Path, change: &[(&str, Option<&str>)]) {
    for (rel, text) in change {
        match text {
            Some(t) => std::fs::write(repo.join(rel), t).unwrap(),
            None => {
                git(repo, &["rm", "-q", rel]);
            }
        }
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "main moves"]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["fetch", "-q", "origin"]);
}

/// What a hook said: its exit code and standard error.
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
    ids: AtomicU64,
}

/// A run of `task` on `makiba/<task>` made from the main of `repo`, with its tracked-files folder.
fn run(repo: &Path, task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(repo, &gitdir, &tree, &branch, "main", &hooks).unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = root.join(format!("tmp-{task}"));
    std::fs::create_dir_all(&tmp).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    Run {
        task: task.into(),
        branch,
        hooks,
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

    fn bytes(&self, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(rel)).ok()
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    /// The built `makiba hook <name>` on `payload`.
    fn run_hook(&self, name: &str, payload: &Value) -> Out {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", name])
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

    fn hook(&self, payload: &Value) -> Out {
        self.run_hook("tracked-files", payload)
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    fn next_id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    fn call<F: FnOnce()>(&self, tool: &str, input: &Value, act: F) -> Out {
        let id = self.next_id();
        let pre = self.hook(&self.payload("PreToolUse", tool, input, &id));
        assert!(pre.passed(), "the pre-hook of {tool} {input}: {pre:?}");
        act();
        self.hook(&self.payload("PostToolUse", tool, input, &id))
    }

    /// A Bash call deny-dangerous-git refuses: the tracked-files pre-hook ran beside it, and no
    /// post follows. Its id.
    fn refused(&self, command: &str) -> String {
        let id = self.next_id();
        let input = json!({"command": command});
        let deny = self.run_hook(
            "deny-dangerous-git",
            &self.payload("PreToolUse", "Bash", &input, &id),
        );
        assert!(deny.refused(), "deny-dangerous-git lets {command:?} run");
        let pre = self.hook(&self.payload("PreToolUse", "Bash", &input, &id));
        assert!(pre.passed(), "the pre-hook of {command:?}: {pre:?}");
        id
    }

    /// The record of the call `id` made older than the stale limit.
    fn age(&self, id: &str) {
        let f = self.dir.join("inflight").join(format!("{id}.json"));
        let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// The records in `inflight/` and `done/`: each file with its JSON.
    fn records(&self) -> Vec<(PathBuf, Value)> {
        let mut out = Vec::new();
        for sub in ["inflight", "done"] {
            for f in std::fs::read_dir(self.dir.join(sub)).into_iter().flatten() {
                let f = f.unwrap().path();
                if f.extension().is_some_and(|x| x == "json") {
                    let v = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
                    out.push((f, v));
                }
            }
        }
        out
    }

    /// Issue 2209: the records as the hook wrote them when the wall clock stepped back before the
    /// call numbered `from`, far enough that every time of that call and the later ones reads
    /// earlier than every time of the calls before it.
    fn clock_back(&self, from: u64) {
        let number = |v: &Value| -> u64 {
            v["id"]
                .as_str()
                .and_then(|id| id.strip_prefix("toolu_"))
                .and_then(|n| n.parse().ok())
                .unwrap()
        };
        let times = |v: &Value| -> Vec<u64> {
            ["at_ms", "posted_ms"]
                .iter()
                .filter_map(|k| v[*k].as_u64())
                .collect()
        };
        let records = self.records();
        let (later, earlier): (Vec<_>, Vec<_>) =
            records.into_iter().partition(|(_, v)| number(v) >= from);
        assert!(
            !later.is_empty() && !earlier.is_empty(),
            "calls on both sides of {from}"
        );
        let first = earlier.iter().flat_map(|(_, v)| times(v)).min().unwrap();
        let last = later.iter().flat_map(|(_, v)| times(v)).max().unwrap();
        let step = last - first + 1_000;
        for (f, mut v) in later {
            for k in ["at_ms", "posted_ms"] {
                if let Some(t) = v[k].as_u64() {
                    v[k] = json!(t - step);
                }
            }
            std::fs::write(&f, v.to_string()).unwrap();
        }
        let records = self.records();
        let latest_later = records
            .iter()
            .filter(|(_, v)| number(v) >= from)
            .flat_map(|(_, v)| times(v))
            .max();
        let earliest_earlier = records
            .iter()
            .filter(|(_, v)| number(v) < from)
            .flat_map(|(_, v)| times(v))
            .min();
        assert!(
            latest_later < earliest_earlier,
            "the times of call {from} on read before the earlier calls'"
        );
    }

    /// Issue 2209: the records as a hook before the call counter wrote them: no `at_seq` and no
    /// `posted_seq`.
    fn as_older_binary(&self) {
        for (f, mut v) in self.records() {
            let o = v.as_object_mut().unwrap();
            o.remove("at_seq");
            o.remove("posted_seq");
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// The pre-hook of a harmless next call: where the held batch is judged.
    fn next_pre(&self) -> Out {
        let id = self.next_id();
        self.hook(&self.payload("PreToolUse", "Bash", &json!({"command": "git status"}), &id))
    }

    /// A Bash line run in the worktree as the worker's Bash runs it: its exit code and stdout.
    fn sh(&self, command: &str) -> (i32, String) {
        let out = Command::new("bash")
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
            .stderr(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// A whole Bash call that deny-dangerous-git lets run and whose line exits 0: its standard
    /// output, after the post-hook passed.
    fn bash(&self, command: &str) -> String {
        let input = json!({"command": command});
        let deny = self.run_hook(
            "deny-dangerous-git",
            &self.payload("PreToolUse", "Bash", &input, "toolu_deny"),
        );
        assert!(deny.passed(), "deny-dangerous-git on {command:?}: {deny:?}");
        let mut stdout = String::new();
        let post = self.call("Bash", &input, || {
            let (code, out) = self.sh(command);
            assert_eq!(code, 0, "the exit of {command:?}");
            stdout = out;
        });
        assert!(post.passed(), "the post-hook of {command:?}: {post:?}");
        stdout
    }

    /// A whole Edit call: the first `old` replaced by `new`.
    fn edit(&self, rel: &str, old: &str, new: &str) {
        let input = json!({"file_path": self.path(rel), "old_string": old, "new_string": new});
        let out = self.call("Edit", &input, || {
            let text = self.read(rel);
            assert!(text.contains(old), "{rel} holds no {old:?}");
            std::fs::write(self.path(rel), text.replacen(old, new, 1)).unwrap();
        });
        assert!(out.passed(), "the Edit of {rel}: {out:?}");
    }

    /// A whole Write call.
    fn write(&self, rel: &str, content: &str) {
        let input = json!({"file_path": self.path(rel), "content": content});
        let out = self.call("Write", &input, || {
            if let Some(dir) = self.path(rel).parent() {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(self.path(rel), content).unwrap();
        });
        assert!(out.passed(), "the Write of {rel}: {out:?}");
    }

    fn origin_main(&self) -> String {
        git(&self.tree, &["rev-parse", "origin/main"])
    }

    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.origin_main(),
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }

    fn no_stop(&self) {
        assert!(
            stops(&self.dir).is_empty(),
            "a stop stands: {:?}",
            stops(&self.dir)
        );
    }

    /// The rules' rebuild, its lines as written with this run's names: the id it kept, and the
    /// files the base changed.
    fn rebuild(&self) -> (String, Vec<String>) {
        let id = self.bash("git rev-parse HEAD").trim().to_string();
        let listed: Vec<String> = self
            .bash("git diff --name-only --no-renames HEAD...origin/main")
            .lines()
            .map(str::to_string)
            .collect();
        let excludes: Vec<String> = listed
            .iter()
            .map(|p| format!("':(top,literal,exclude){p}'"))
            .collect();
        self.bash(&format!(
            "git diff --binary --no-renames origin/main...HEAD -- . {} > .makiba-keep/rebuild.patch",
            excludes.join(" ")
        ));
        self.bash(&format!("git switch -C {} origin/main", self.branch));
        let empty = self
            .bytes(".makiba-keep/rebuild.patch")
            .is_none_or(|b| b.is_empty());
        if !empty {
            self.bash("git apply .makiba-keep/rebuild.patch");
        }
        assert_eq!(
            git(&self.tree, &["rev-parse", "HEAD"]),
            self.origin_main(),
            "the branch is at the base"
        );
        (id, listed)
    }

    /// The rules' take-out of the change at `change` (`new` its new files), then the test commit
    /// of `test`.
    fn test_commit(&self, change: &str, new: &str, test: &str) {
        self.bash(&format!("git reset -q -- {change}"));
        if !new.is_empty() {
            self.bash(&format!("git add -N {new}"));
        }
        self.bash(&format!(
            "git diff --binary -- {change} > .makiba-keep/change.patch"
        ));
        self.bash("git apply -R .makiba-keep/change.patch");
        if !new.is_empty() {
            self.bash(&format!("git reset -q -- {new}"));
        }
        self.bash(&format!("git add {test}"));
        self.bash("git commit -qm test");
    }

    /// The change put back and committed, then the branch checked: the first commit on the base
    /// holds `test` alone, and the push lets the branch through.
    fn finish(&self, change: &str, test: &str) {
        self.bash("git apply .makiba-keep/change.patch");
        self.bash(&format!("git add {change}"));
        self.bash("git commit -qm change");
        self.no_stop();
        let base = self.origin_main();
        assert_eq!(
            git(&self.tree, &["rev-parse", "HEAD~2"]),
            base,
            "two commits on the base"
        );
        assert_eq!(
            git(&self.tree, &["diff", "--name-only", &base, "HEAD~1"]),
            test,
            "the first commit holds the test alone"
        );
        assert_eq!(self.push_check(), None, "the push lets the branch through");
    }
}

/// The installed rules name the rebuild, each step as a call of its own.
#[test]
fn the_installed_rules_name_the_rebuild() {
    root();
    write_rules(Role::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(Role::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "To rebuild a branch that was never pushed onto a newer base",
        "`git rev-parse HEAD`, and keep the id it prints",
        "`git diff --name-only --no-renames HEAD...origin/<base>`",
        "`git diff --binary --no-renames origin/<base>...HEAD -- . ':(top,literal,exclude)<path>' > .makiba-keep/rebuild.patch`",
        "`git switch -C makiba/<task> origin/<base>`",
        "when rebuild.patch is not empty, `git apply .makiba-keep/rebuild.patch`",
        "make your change again with the Edit tool",
        "with the Write tool where the base removed the file",
        "For a binary file both sides changed, report blocked",
        "Make no other branch, and no `git reset --hard` or `git checkout <rev> -- <path>`",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}

/// The incident's case: the base changed a file on the branch's line and another apart from it; a
/// refused call holds judging through the rebuild and the test commit. No call is refused and no
/// stop stands, and the branch ends test first and pushable.
#[test]
fn the_rebuild_reaches_a_test_commit_with_no_stop() {
    let repo = project("p2", &[("README.md", README), ("notes.txt", NOTES)]);
    let r = run(&repo, "t2");
    r.edit("README.md", "readme\n", "readme branch\n");
    r.edit("notes.txt", "one\n", "one branch\n");
    r.write("pc/a.py", "print(1)\n");
    r.bash("git add README.md notes.txt pc/a.py");
    r.bash("git commit -qm work");
    main_moves(
        &repo,
        &[
            ("README.md", Some("readme main\n")),
            ("notes.txt", Some("one\ntwo\nthree\nfour\nfive main\n")),
        ],
    );
    r.bash("git fetch -q origin");
    let held = r.refused("git reset --hard origin/main");

    let (id, listed) = r.rebuild();
    assert_eq!(listed, ["README.md", "notes.txt"]);
    assert_eq!(r.read("pc/a.py"), "print(1)\n");
    assert_eq!(r.read("README.md"), "readme main\n");
    // Each listed file's change made again, read from the kept id.
    assert_eq!(
        git(&r.tree, &["show", &format!("{id}:README.md")]),
        "readme branch"
    );
    r.edit("README.md", "readme main\n", "readme branch and main\n");
    r.edit("notes.txt", "one\n", "one branch\n");
    r.write("tests/t.py", "def test(): pass\n");
    r.test_commit("README.md notes.txt pc/a.py", "pc/a.py", "tests/t.py");

    r.age(&held);
    let out = r.next_pre();
    assert!(out.passed(), "the held batch is judged: {out:?}");
    r.no_stop();
    assert_eq!(r.read("README.md"), "readme main\n");

    r.finish("README.md notes.txt pc/a.py", "tests/t.py");
    assert_eq!(r.read("README.md"), "readme branch and main\n");
    assert_eq!(
        r.read("notes.txt"),
        "one branch\ntwo\nthree\nfour\nfive main\n"
    );
}

/// Only files both sides changed: the rebuild patch is empty and no apply runs.
#[test]
fn a_rebuild_of_overlapping_files_only() {
    let repo = project("p3", &[("README.md", README)]);
    let r = run(&repo, "t3");
    r.edit("README.md", "readme\n", "readme branch\n");
    r.bash("git add README.md");
    r.bash("git commit -qm work");
    main_moves(&repo, &[("README.md", Some("readme main\n"))]);
    r.bash("git fetch -q origin");
    let held = r.refused("git reset --hard origin/main");

    let (_, listed) = r.rebuild();
    assert_eq!(listed, ["README.md"]);
    assert_eq!(r.bytes(".makiba-keep/rebuild.patch"), Some(Vec::new()));
    r.edit("README.md", "readme main\n", "readme branch and main\n");
    r.write("tests/t.py", "def test(): pass\n");
    r.test_commit("README.md", "", "tests/t.py");

    r.age(&held);
    let out = r.next_pre();
    assert!(out.passed(), "the held batch is judged: {out:?}");
    r.no_stop();
    r.finish("README.md", "tests/t.py");
}

/// Issue 2209: the wall clock steps back between the rebuild and the change made again, so the
/// rebuild's `git switch` reads as later than the Edit by its times. The held batch is judged in
/// the order the calls ran, and no stop stands.
#[test]
fn a_rebuild_survives_a_step_back_of_the_clock() {
    let repo = project("p9", &[("README.md", README)]);
    let r = run(&repo, "t9");
    r.edit("README.md", "readme\n", "readme branch\n");
    r.bash("git add README.md");
    r.bash("git commit -qm work");
    main_moves(&repo, &[("README.md", Some("readme main\n"))]);
    r.bash("git fetch -q origin");
    let held = r.refused("git reset --hard origin/main");

    let (_, listed) = r.rebuild();
    assert_eq!(listed, ["README.md"]);
    let after_rebuild = r.ids.load(Ordering::SeqCst);
    r.edit("README.md", "readme main\n", "readme branch and main\n");
    r.write("tests/t.py", "def test(): pass\n");
    r.test_commit("README.md", "", "tests/t.py");

    r.clock_back(after_rebuild);
    r.age(&held);
    let out = r.next_pre();
    assert!(out.passed(), "the held batch is judged: {out:?}");
    r.no_stop();
    r.finish("README.md", "tests/t.py");
}

/// Issue 2209: records a hook before the call counter wrote are still read in their times'
/// order: the Edit stays the last file-tool call of its path, and a Bash write after the git step
/// is still undone.
#[test]
fn a_batch_of_an_older_binary_still_restores_a_bash_write() {
    let repo = project("p10", &[("a.txt", "alpha\n")]);
    let r = run(&repo, "t10");
    let held = r.refused("git reset --hard origin/main");
    r.edit("a.txt", "alpha", "alpha edited");
    r.bash("git reset -q -- a.txt");
    r.bash("printf 'alpha\\n' > a.txt");
    r.as_older_binary();
    r.age(&held);
    let out = r.next_pre();
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("a.txt"), "{}", out.err);
    assert_eq!(r.read("a.txt"), "alpha edited\n");
}

/// The base renamed a file the branch changed: both names are listed and left out of the patch,
/// and the change is made again on the new name.
#[test]
fn a_file_the_base_renamed_is_left_out_by_both_names() {
    let repo = project("p7", &[("README.md", README), ("notes.txt", NOTES)]);
    let r = run(&repo, "t7");
    r.edit("notes.txt", "one\n", "one branch\n");
    r.write("pc/a.py", "print(1)\n");
    r.bash("git add notes.txt pc/a.py");
    r.bash("git commit -qm work");
    git(&repo, &["mv", "notes.txt", "renamed.txt"]);
    main_moves(&repo, &[]);
    r.bash("git fetch -q origin");
    let held = r.refused("git reset --hard origin/main");

    let (_, listed) = r.rebuild();
    assert_eq!(listed, ["notes.txt", "renamed.txt"]);
    assert_eq!(r.bytes("notes.txt"), None);
    assert_eq!(r.read("pc/a.py"), "print(1)\n");
    r.edit("renamed.txt", "one\n", "one branch\n");
    r.write("tests/t.py", "def test(): pass\n");
    r.test_commit("renamed.txt pc/a.py", "pc/a.py", "tests/t.py");

    r.age(&held);
    assert!(r.next_pre().passed());
    r.no_stop();
    r.finish("renamed.txt pc/a.py", "tests/t.py");
    assert_eq!(
        r.read("renamed.txt"),
        "one branch\ntwo\nthree\nfour\nfive\n"
    );
}

/// A listed name that reads as a pattern leaves out that file alone: the branch's change of a
/// file the pattern would match stays in the patch.
#[test]
fn a_listed_name_is_left_out_literally() {
    let repo = project(
        "p8",
        &[
            ("README.md", README),
            ("a1.txt", "a1\n"),
            ("a[1].txt", "a\n"),
        ],
    );
    let r = run(&repo, "t8");
    r.edit("a1.txt", "a1\n", "a1 branch\n");
    r.bash("git add a1.txt");
    r.bash("git commit -qm work");
    main_moves(&repo, &[("a[1].txt", Some("a main\n"))]);
    r.bash("git fetch -q origin");

    let (_, listed) = r.rebuild();
    assert_eq!(listed, ["a[1].txt"]);
    assert_eq!(
        r.read("a1.txt"),
        "a1 branch\n",
        "the branch's change was applied"
    );
    assert_eq!(r.read("a[1].txt"), "a main\n");
    r.write("tests/t.py", "def test(): pass\n");
    r.test_commit("a1.txt", "", "tests/t.py");
    r.finish("a1.txt", "tests/t.py");
}

/// In a held batch, a Bash write after a git step that left the file is still undone.
#[test]
fn a_write_after_the_git_step_is_still_restored() {
    let repo = project("p4", &[("a.txt", "alpha\n")]);
    let r = run(&repo, "t4");
    let held = r.refused("git reset --hard origin/main");
    r.edit("a.txt", "alpha", "alpha edited");
    r.bash("git reset -q -- a.txt");
    r.bash("printf 'alpha\\n' > a.txt");
    r.age(&held);
    let out = r.next_pre();
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("a.txt"), "{}", out.err);
    assert_eq!(r.read("a.txt"), "alpha edited\n");
}

/// In a held batch, a Bash write before a git step that leaves the file as it is is still undone.
#[test]
fn a_write_before_the_git_step_is_still_restored() {
    let repo = project("p5", &[("a.txt", "alpha\n")]);
    let r = run(&repo, "t5");
    let held = r.refused("git reset --hard origin/main");
    r.edit("a.txt", "alpha", "alpha edited");
    r.bash("printf 'alpha\\n' > a.txt");
    r.bash("git reset -q -- a.txt");
    r.age(&held);
    let out = r.next_pre();
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("a.txt"), "{}", out.err);
    assert_eq!(r.read("a.txt"), "alpha edited\n");
}

/// In a held batch, a git step before the Edit accepts nothing for a later Bash write.
#[test]
fn a_git_step_before_the_edit_accepts_nothing_for_it() {
    let repo = project("p6", &[("a.txt", "alpha\n")]);
    let r = run(&repo, "t6");
    std::fs::write(
        r.path(".makiba-keep/p.patch"),
        "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-other\n+alpha\n",
    )
    .unwrap();
    let held = r.refused("git reset --hard origin/main");
    r.bash("git apply -R .makiba-keep/p.patch");
    assert_eq!(r.read("a.txt"), "other\n");
    r.edit("a.txt", "other", "other edited");
    r.bash("printf 'written\\n' > a.txt");
    r.age(&held);
    let out = r.next_pre();
    assert!(out.refused(), "{out:?}");
    assert!(out.err.contains("a.txt"), "{}", out.err);
    assert_eq!(r.read("a.txt"), "other edited\n");
}
