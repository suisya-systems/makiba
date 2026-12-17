//! Issue 2312: makibad rebuilds a refused worker branch itself, so no worker runs a git step that
//! moves its branch (`git switch -C`, `git apply` of a rebuild patch).
//!
//! - A test commit the push refuses (it deletes an existing test it does not declare) is not sent;
//!   the notice names `rebuild`. The secretary's `rebuild` keeping `tests/adds.rs` parks the idle
//!   run, and makibad makes its workplace again from origin/main: the old head is kept in the
//!   clone, the kept path's bytes and the old kept folder are put in the kept folder, the
//!   tracked-files check's saved state is reset, and the worker is woken once, with a notice
//!   saying where. The worker writes the file, `git add`s and commits it, and the push sends that
//!   commit, whose parent is origin/main.
//! - The door refuses a path that is not plain, a second request while one is open, a push and an
//!   update while one is open, and a run whose newest launch failed.
//! - The job refuses, moving nothing and waking the worker on its workplace: a branch at origin, a
//!   kept path absent at the old head, a kept path the base changed, a staged change, a change
//!   not staged, an untracked file and a checked-out submodule.
//! - While a rebuild is open nothing wakes the parked run: not a message, not the person's answer.
//!   The job does not start while a terminal of the task is still listed.
//! - A failure after the old workplace was moved aside, and a start of makibad that finds the
//!   moving marker, record `rebuild_stuck`, tell the secretary and leave the run parked.
//! - A run held after an auto-mode refusal is rebuilt and not woken.
//! - A close while the job runs waits for it, and ends no request the job ended.
//!
//! The world: `makibad` runs in this process (tests/common/makibad.rs) on `Local` with the test
//! agent (as tests/belt_park.rs), which reports `working`, then `idle`, then waits; a resume runs
//! the steps file its conversation names, which sits outside the workplace. The project's clone
//! sits in the repositories folder with a local bare origin of its own, and `gh` is a stand-in
//! that fails every call (as tests/push_refused_test_commit.rs). No network.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::run_repo;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);

/// Every call fails: nothing here reads a pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const LIB_RS: &str = "pub fn f() {}\n";
const OLD_RS: &str = "#[test]\nfn old() {}\n";
const TEST_RS: &str = "#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";
const DECLARES: &str = "test: the failing test\n\nAcceptance-Test: tests/adds.rs\n";
const KEEP: &str = ".makiba-keep";

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        makibad::process_knowledge();
        let agent = json!([AGENT, "record", "working", "idle", "hang"]).to_string();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_FAKE_AGENT", agent);
            std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "5000");
            std::env::set_var("MAKIBA_PARK_AFTER_MS", "300");
        }
        root
    })
}

fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{what}: not within {WAIT:?}");
}

/// Every file under `dir` (the git pointer file and the kept folder left out) with its bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(top: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(top).unwrap().to_string_lossy().into_owned();
            if rel == ".git" || rel == KEEP {
                continue;
            }
            if p.is_dir() {
                walk(top, &p, out);
            } else {
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The base the daemon runs on: `Local`, and a terminal of a task that `list` still shows while
/// `ghost` names it, as a base that has not ended it yet.
#[derive(Clone)]
struct Held {
    local: Local,
    ghost: Arc<Mutex<Option<(String, String)>>>,
}

impl Base for Held {
    fn name(&self) -> &'static str {
        self.local.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.local.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.local.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        let mut list = self.local.list()?;
        if let Some((org, task)) = self.ghost.lock().unwrap().clone() {
            list.push(Terminal {
                id: TerminalRef("ghost".into()),
                name: "ghost".into(),
                tags: BTreeMap::from([
                    ("makiba.org".to_string(), org),
                    ("makiba.task_id".to_string(), task),
                ]),
                status: None,
                turn: None,
                alive: true,
                replaced: false,
                exit_code: None,
            });
        }
        Ok(list)
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.local.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.local.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.local.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.local.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.local.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.local.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.local.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.local.worker_denies()
    }
}

/// One organization with one code run `<name>-t` of the project `<name>`, at work on Local.
struct Org {
    task: String,
    branch: String,
    clone: PathBuf,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    gitdir: PathBuf,
    base: Held,
    door: Door,
    secretary: String,
    person: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
        for t in self.base.local.list().unwrap_or_default() {
            let _ = self.base.local.end(&t.id);
        }
    }
}

impl Org {
    /// The run, its workplace made as prepare makes it, its launch ready to start; `daemon`: with
    /// makibad started.
    fn new(name: &str, daemon: bool) -> Org {
        let root = root();
        let clone = root.join("repos").join(name);
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        for (p, text) in [
            ("file.txt", "first\n"),
            ("src/lib.rs", LIB_RS),
            ("tests/old.rs", OLD_RS),
        ] {
            let dest = clone.join(p);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(dest, text).unwrap();
            git(&clone, &["add", p]);
        }
        git(&clone, &["commit", "-q", "-m", "first"]);
        let origin = root.join(format!("origin-{name}.git"));
        git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &clone,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&clone, &["push", "-q", "origin", "main"]);
        git(&clone, &["fetch", "-q", "origin"]);
        let state = root.join(format!("state-{name}"));
        std::fs::create_dir_all(&state).unwrap();
        let task = format!("{name}-t");
        let branch = format!("makiba/{task}");
        let worktree = root.join("workers").join(name).join(&task);
        let gitdir = run_repo::dir(&state.join("settings"), &task);
        run_repo::create_for_project(
            &clone,
            &gitdir,
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
            name,
        )
        .unwrap();
        // The test agent's conversation: its name in the workplace (hidden from git), its steps
        // outside, so that a resume in a workplace made again finds them.
        let steps = root.join(format!("conv-{name}"));
        std::fs::write(&steps, "[]").unwrap();
        std::fs::write(
            worktree.join(".fake-conversation"),
            steps.to_string_lossy().as_ref(),
        )
        .unwrap();
        let exclude = gitdir.join("info/exclude");
        let mut text = std::fs::read_to_string(&exclude).unwrap();
        text.push_str("/.fake-conversation\n");
        std::fs::write(&exclude, text).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: name,
                status: Some("queued"),
                branch: Some(&branch),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'settings_ready')",
                rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let base = Held {
            local: Local::new(),
            ghost: Arc::new(Mutex::new(None)),
        };
        let door = Door::new(w, Arc::new(base.clone()), "fake".into());
        let mut org = Org {
            task,
            branch,
            clone,
            origin,
            state,
            worktree,
            gitdir,
            base,
            door,
            secretary,
            person,
            stop: Arc::new(AtomicBool::new(false)),
            daemon: None,
        };
        if daemon {
            org.start();
            org.at_work();
        }
        org
    }

    fn start(&mut self) {
        self.stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.state.clone(), self.base.clone(), self.stop.clone());
        self.daemon = Some(std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(base.clone()), flag)
        }));
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            d.join().unwrap().unwrap();
        }
        for t in self.base.local.list().unwrap_or_default() {
            let _ = self.base.local.end(&t.id);
        }
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn status(&self) -> String {
        self.db()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The newest launch's stage.
    fn stage(&self) -> String {
        self.db()
            .query_row(
                "SELECT l.stage FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The run is at work: in use, its newest launch verified, and its terminal said `idle`
    /// since it was.
    fn at_work(&self) {
        wait_for("the run at work and idle", || {
            self.status() == "in_use"
                && self.stage() == "verified"
                && self
                    .db()
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                           WHERE r.task_id = ?1 AND e.kind = 'terminal_status'
                             AND json_extract(e.payload_json, '$.state') = 'idle'
                             AND json_extract(e.payload_json, '$.spawn_id') =
                                 (SELECT l.spawn_id FROM run_launch l WHERE l.run_id = r.id
                                  ORDER BY l.id DESC LIMIT 1))",
                        [&self.task],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
        });
    }

    /// The payloads of the run's events of `kind` after the event `after`, oldest first.
    fn events(&self, kind: &str, after: i64) -> Vec<Value> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = ?2 AND e.id > ?3 ORDER BY e.id",
            )
            .unwrap();
        q.query_map(rusqlite::params![self.task, kind, after], |r| {
            r.get::<_, Option<String>>(0)
        })
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap().unwrap_or_default()).unwrap_or(Value::Null))
        .collect()
    }

    /// The bodies of makibad's notices to `to` about the run, after the message `after`.
    fn notices(&self, to: &str, after: i64) -> Vec<String> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad' AND m.recipient = ?1
                   AND r.task_id = ?2 AND m.id > ?3 ORDER BY m.id",
            )
            .unwrap();
        q.query_map(rusqlite::params![to, self.task, after], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn worker(&self) -> String {
        format!("w-{}", self.task)
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    /// The secretary's `verb`, accepted by the door; its status once makibad has finished it.
    fn run(&self, verb: &str, args: Value) -> String {
        let r = self.call(&self.secretary.clone(), verb, args);
        assert!(r.is_ok(), "{verb}: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = ?1
                   AND json_extract(args_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1";
        let mut status = String::new();
        wait_for(&format!("the {verb} of {}", self.task), || {
            status = self
                .db()
                .query_row(sql, [verb, &self.task], |r| r.get(0))
                .optional()
                .unwrap()
                .unwrap_or_default();
            !status.is_empty() && status != "accepted"
        });
        status
    }

    /// The secretary's `rebuild` keeping `keep`, accepted; the request's id.
    fn rebuild(&self, keep: &[&str]) -> i64 {
        let r = self.call(
            &self.secretary.clone(),
            "rebuild",
            json!({"task": self.task, "keep": keep, "reason": "the push refused the test commit"}),
        );
        let v = r.unwrap_or_else(|e| panic!("rebuild refused: {e:?}"));
        v["request"].as_i64().expect("the request's id")
    }

    /// A `rebuild` the door refuses; its message.
    fn rebuild_refused(&self, keep: &[&str]) -> String {
        let r = self.call(
            &self.secretary.clone(),
            "rebuild",
            json!({"task": self.task, "keep": keep, "reason": "again"}),
        );
        format!("{:?}", r.expect_err("the door refuses the rebuild"))
    }

    /// The run's request `c` ended by `kind`: its payload.
    fn ended(&self, c: i64, kind: &str) -> Value {
        let mut found = Value::Null;
        let what = || {
            format!(
                "{kind} of request {c} (run {}, launch {}, ended {:?} {:?})",
                self.status(),
                self.stage(),
                self.events("branch_rebuilt", 0),
                self.events("rebuild_failed", 0)
            )
        };
        let until = Instant::now() + WAIT;
        while Instant::now() < until && found.is_null() {
            found = self
                .events(kind, c)
                .into_iter()
                .find(|p| p["request"] == json!(c))
                .unwrap_or(Value::Null);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!found.is_null(), "not within {WAIT:?}: {}", what());
        found
    }

    /// `git` in the run's workplace, as the worker runs it.
    fn wt(&self, args: &[&str]) -> String {
        git(&self.worktree, args)
    }

    fn commit_tree(&self, msg: &str) -> String {
        let file = self.state.join("msg.txt");
        std::fs::write(&file, msg).unwrap();
        self.wt(&["commit", "-q", "-F", &file.to_string_lossy()]);
        self.wt(&["rev-parse", "HEAD"])
    }

    /// The test commit the push refuses: it deletes tests/old.rs and adds tests/adds.rs, declaring
    /// only the second.
    fn refused_test_commit(&self) -> String {
        std::fs::create_dir_all(self.worktree.join("tests")).unwrap();
        std::fs::write(self.worktree.join("tests/adds.rs"), TEST_RS).unwrap();
        self.wt(&["add", "tests/adds.rs"]);
        self.wt(&["rm", "-q", "tests/old.rs"]);
        self.commit_tree(DECLARES)
    }

    /// The id of origin's main, as the clone sees it.
    fn base_id(&self) -> String {
        git(&self.clone, &["rev-parse", "refs/remotes/origin/main"])
    }

    /// The commit the branch names at the origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = git_out(
            &self.origin,
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{}", self.branch),
            ],
        );
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The tracked-files check's folder of the task.
    fn tracked(&self) -> PathBuf {
        makiba::daemon::tracked_files::dir(&self.state.join("git-hooks"), &self.task)
    }

    /// The run parked and its request `c` not ended, kept so for a while.
    fn stays_parked(&self, c: i64) {
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            assert_eq!(self.status(), "parked");
            assert!(self.events("branch_rebuilt", c).is_empty());
            assert!(self.events("rebuild_failed", c).is_empty());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The definition of done: a refused test commit is rebuilt by makibad, and the worker commits
/// the new test commit with no git step that moves the branch; the push then sends it.
#[test]
fn a_refused_test_commit_is_rebuilt_by_makibad_and_committed_again() {
    let o = Org::new("whole", true);
    // What the old workplace holds beside the branch: the kept folder, and the check's state.
    std::fs::write(o.worktree.join(KEEP).join("change.patch"), "the change\n").unwrap();
    let tracked = o.tracked();
    std::fs::create_dir_all(tracked.join("blobs")).unwrap();
    std::fs::write(tracked.join("state.json"), "{}").unwrap();
    std::fs::write(tracked.join("blobs/x"), "x").unwrap();
    std::fs::write(tracked.join("certified"), "").unwrap();

    let m = o.refused_test_commit();
    let status = o.run("push", json!({"task": o.task}));
    assert_eq!(status, "failed");
    let why = o.notices("secretary", 0).pop().unwrap_or_default();
    assert!(
        why.contains(&m[..12]) && why.contains("tests/old.rs"),
        "{why}"
    );
    assert!(
        why.contains("rebuild"),
        "the refusal names the rebuild: {why}"
    );
    assert_eq!(o.at_origin(), None);

    let base = o.base_id();
    let c = o.rebuild(&["tests/adds.rs"]);
    let done = o.ended(c, "branch_rebuilt");
    assert_eq!(done["old"], json!(m));
    assert_eq!(done["base"], json!(base));
    let wakes = o.events("run_unparked", c);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert_eq!(wakes[0]["reason"], json!("rebuild"));
    o.at_work();

    // On disk: the branch on the base, the deleted test back, nothing uncommitted.
    assert_eq!(o.wt(&["rev-parse", "HEAD"]), base);
    assert_eq!(o.wt(&["symbolic-ref", "--short", "HEAD"]), o.branch);
    assert_eq!(
        std::fs::read_to_string(o.worktree.join("tests/old.rs")).unwrap(),
        OLD_RS
    );
    assert!(!o.worktree.join("tests/adds.rs").exists());
    assert_eq!(
        o.wt(&["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
    let rebuilt = o
        .worktree
        .join(KEEP)
        .join(format!("rebuilt/{c}/tests/adds.rs"));
    assert_eq!(std::fs::read_to_string(&rebuilt).unwrap(), TEST_RS);
    let before = o
        .worktree
        .join(KEEP)
        .join(format!("before-rebuild-{c}/change.patch"));
    assert_eq!(std::fs::read_to_string(&before).unwrap(), "the change\n");
    assert_eq!(
        git(
            &o.clone,
            &["rev-parse", &format!("refs/makiba/rebuilt/{}/{c}", o.task)]
        ),
        m
    );
    // The check after the worker's calls starts again; what it certified stays.
    assert!(!tracked.join("state.json").exists());
    assert!(!tracked.join("blobs").exists());
    assert!(tracked.join("certified").exists());
    // Nothing left aside: the holding folders are taken out, the marker removed.
    let aside = o
        .worktree
        .with_file_name(format!(".makiba-rebuild-{}-{c}", o.task));
    let git_aside = o.gitdir.with_file_name(format!(".rebuild-{}-{c}", o.task));
    let marker = o.state.join("rebuild").join(format!("{}-{c}", o.task));
    wait_for("the old folders taken out", || {
        !aside.exists() && !git_aside.exists() && !marker.exists()
    });

    // The worker's notice says where things are.
    let told = o.notices(&o.worker(), 0).join("\n");
    for words in [
        format!("{KEEP}/rebuilt/{c}/"),
        format!("{KEEP}/before-rebuild-{c}/"),
        base[..12].to_string(),
        m[..12].to_string(),
        "run no git step that moves the branch".to_string(),
    ] {
        assert!(
            told.contains(&words),
            "the notice does not say {words:?}: {told}"
        );
    }

    // The worker: the file put in place as a file tool writes it, then add and commit.
    std::fs::create_dir_all(o.worktree.join("tests")).unwrap();
    let bytes = std::fs::read(&rebuilt).unwrap();
    std::fs::write(o.worktree.join("tests/adds.rs"), &bytes).unwrap();
    let id = makiba::hooks::tracked_files::blob_id(&bytes);
    std::fs::write(tracked.join("certified"), format!("{id} {id}\n")).unwrap();
    o.wt(&["add", "tests/adds.rs"]);
    let again = o.commit_tree(DECLARES);
    let status = o.run("push", json!({"task": o.task}));
    assert_eq!(status, "done", "{:?}", o.notices("secretary", 0));
    assert_eq!(o.at_origin(), Some(again.clone()));
    assert_eq!(o.wt(&["rev-parse", &format!("{again}^")]), base);
}

/// The door refuses what it can judge itself, and a push or an update while a rebuild is open.
#[test]
fn the_door_refuses_a_rebuild_it_cannot_do_and_a_push_while_one_is_open() {
    let o = Org::new("door", true);
    let why = o.rebuild_refused(&["tests/../src/lib.rs"]);
    assert!(why.contains(".."), "{why}");
    let why = o.rebuild_refused(&[".makiba-keep/x"]);
    assert!(why.contains("kept folder"), "{why}");
    // Held open: the job waits while a terminal of the task is listed.
    *o.base.ghost.lock().unwrap() = Some((o.state.to_string_lossy().into_owned(), o.task.clone()));
    let c = o.rebuild(&[]);
    let why = o.rebuild_refused(&[]);
    assert!(why.contains("open"), "{why}");
    for (verb, args) in [
        ("push", json!({"task": o.task})),
        ("update", json!({"task": o.task, "base": "main"})),
    ] {
        let r = o.call(&o.secretary.clone(), verb, args);
        let why = format!("{:?}", r.expect_err("refused while a rebuild is open"));
        assert!(why.contains("rebuild"), "{verb}: {why}");
    }
    wait_for("the run parked", || o.status() == "parked");
    o.stays_parked(c);
    *o.base.ghost.lock().unwrap() = None;
    o.ended(c, "branch_rebuilt");

    // A run whose newest launch failed is not rebuilt.
    let f = Org::new("door-failed", false);
    let w = StateWriter::open(&f.state.join("state.db")).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'suspended' WHERE task_id = ?1",
            [&f.task],
        )
        .unwrap();
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'failed' WHERE worktree = ?1",
            [f.worktree.to_string_lossy()],
        )
        .unwrap();
    let why = f.rebuild_refused(&[]);
    assert!(why.contains("suspended"), "{why}");
}

/// Each case the job refuses: nothing moves, the workplace keeps its bytes, and the worker is
/// woken on it, its next launch verified.
#[test]
fn the_job_refuses_and_moves_nothing_on_unsaved_work_or_a_path_it_cannot_keep() {
    /// A run `name` with the refused test commit, made ready by `setup`; the rebuild keeping
    /// `keep` is refused with `words`, nothing moves, and the worker is woken on its workplace.
    fn refused(name: &str, keep: &[&str], words: &str, setup: impl FnOnce(&Org, &str)) {
        let o = Org::new(name, true);
        let m = o.refused_test_commit();
        setup(&o, &m);
        let before = files(&o.worktree);
        let head = o.wt(&["rev-parse", "HEAD"]);
        let c = o.rebuild(keep);
        let failed = o.ended(c, "rebuild_failed");
        let reason = failed["reason"].as_str().unwrap_or_default().to_string();
        assert!(
            reason.contains(words),
            "{name}: {words:?} not in {reason:?}"
        );
        let wakes = o.events("run_unparked", c);
        assert_eq!(wakes.len(), 1, "{name}: {wakes:?}");
        assert_eq!(wakes[0]["reason"], json!("rebuild"));
        o.at_work();
        assert_eq!(
            files(&o.worktree),
            before,
            "{name}: the workplace is unchanged"
        );
        assert_eq!(o.wt(&["rev-parse", "HEAD"]), head);
        assert!(o.events("branch_rebuilt", c).is_empty());
        let told = o.notices(&o.worker(), 0).pop().unwrap_or_default();
        assert!(told.contains("did not rebuild"), "{name}: {told}");
    }
    refused("absent", &["tests/none.rs"], "tests/none.rs", |_, _| {});
    refused(
        "based",
        &["file.txt"],
        "the base changed file.txt",
        |o, _| {
            std::fs::write(o.worktree.join("file.txt"), "the branch's\n").unwrap();
            o.wt(&["add", "file.txt"]);
            o.commit_tree("the branch changes file.txt\n");
            std::fs::write(o.clone.join("file.txt"), "main's\n").unwrap();
            git(&o.clone, &["commit", "-q", "-am", "main moves"]);
            git(&o.clone, &["push", "-q", "origin", "main"]);
        },
    );
    refused("staged", &["tests/adds.rs"], "uncommitted", |o, _| {
        std::fs::write(o.worktree.join("src/lib.rs"), "pub fn g() {}\n").unwrap();
        o.wt(&["add", "src/lib.rs"]);
    });
    refused("unstaged", &["tests/adds.rs"], "uncommitted", |o, _| {
        std::fs::write(o.worktree.join("src/lib.rs"), "pub fn g() {}\n").unwrap();
    });
    refused("untracked", &["tests/adds.rs"], "uncommitted", |o, _| {
        std::fs::write(o.worktree.join("notes.txt"), "mine\n").unwrap();
    });
    refused("submodule", &["tests/adds.rs"], "submodule", |o, m| {
        o.wt(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{m},sub"),
        ]);
        o.commit_tree("a submodule\n");
        std::fs::create_dir_all(o.worktree.join("sub")).unwrap();
        std::fs::write(o.worktree.join("sub/inside.txt"), "the submodule's work\n").unwrap();
    });
}

/// A branch already at origin is never rebuilt.
#[test]
fn a_branch_at_origin_is_not_rebuilt() {
    let o = Org::new("pushed", true);
    let head = o.wt(&["rev-parse", "HEAD"]);
    git(
        &o.clone,
        &[
            "push",
            "-q",
            "origin",
            &format!("{head}:refs/heads/{}", o.branch),
        ],
    );
    let before = files(&o.worktree);
    let c = o.rebuild(&[]);
    let failed = o.ended(c, "rebuild_failed");
    assert!(
        failed["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("at origin"),
        "{failed}"
    );
    o.at_work();
    assert_eq!(files(&o.worktree), before);
}

/// While a rebuild is open nothing else wakes the parked run; the job waits for its terminal to be
/// gone; its outcome wakes the run once.
#[test]
fn nothing_wakes_a_run_while_its_rebuild_is_open() {
    let o = Org::new("wake", true);
    *o.base.ghost.lock().unwrap() = Some((o.state.to_string_lossy().into_owned(), o.task.clone()));
    let added = o
        .call(
            &o.secretary.clone(),
            "pending",
            json!({"action": "add", "task": o.task,
                   "question": "May the worker keep the old test?",
                   "background": "The test commit deleted it.",
                   "if_yes": "The worker keeps it.", "if_no": "The worker deletes it.",
                   "recommend": "yes", "why": "It still tests something."}),
        )
        .unwrap();
    let id = added["id"].as_i64().unwrap();
    o.call(
        &o.secretary.clone(),
        "pending",
        json!({"action": "escalate", "id": id}),
    )
    .unwrap();
    let c = o.rebuild(&[]);
    wait_for("the run parked", || o.status() == "parked");
    o.call(
        &o.secretary.clone(),
        "send",
        json!({"to": o.worker(), "text": "Wait for the rebuild."}),
    )
    .unwrap();
    o.call(
        &o.person.clone(),
        "answer",
        json!({"id": id, "answer": "yes"}),
    )
    .unwrap();
    o.stays_parked(c);
    assert!(o.events("run_unparked", c).is_empty(), "nothing woke it");
    *o.base.ghost.lock().unwrap() = None;
    o.ended(c, "branch_rebuilt");
    o.at_work();
    let wakes = o.events("run_unparked", c);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert_eq!(wakes[0]["reason"], json!("rebuild"));
}

/// A failure after the old workplace was moved aside: `rebuild_stuck`, the secretary told, the
/// run parked and the request open; a start of makibad that finds the moving marker does the same.
#[test]
fn a_rebuild_that_cannot_finish_after_the_move_is_stuck_and_wakes_nothing() {
    let o = Org::new("stuck", true);
    std::fs::write(o.state.join("makibad.hold-at"), "rebuild_create").unwrap();
    let held = o.state.join("makibad.held");
    let c = o.rebuild(&[]);
    wait_for("the job held before the fresh workplace", || held.exists());
    // Something stands where the fresh workplace goes.
    std::fs::write(&o.worktree, "in the way\n").unwrap();
    std::fs::remove_file(&held).unwrap();
    let stuck = o.ended(c, "rebuild_stuck");
    assert!(
        stuck["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("fresh workplace"),
        "{stuck}"
    );
    let told = o.notices("secretary", 0).join("\n");
    assert!(
        told.contains("stopped after the old workplace was moved aside"),
        "{told}"
    );
    o.call(
        &o.secretary.clone(),
        "send",
        json!({"to": o.worker(), "text": "Are you there?"}),
    )
    .unwrap();
    o.stays_parked(c);
    assert!(o.events("run_unparked", c).is_empty());
    assert_eq!(o.events("rebuild_stuck", c).len(), 1, "recorded once");

    let mut r = Org::new("restart", true);
    std::fs::write(r.state.join("makibad.die-at"), "rebuild_moved").unwrap();
    let c = r.rebuild(&[]);
    let marker = r.state.join("rebuild").join(format!("{}-{c}", r.task));
    wait_for("the old workplace moved aside", || {
        marker.exists() && !r.worktree.exists()
    });
    r.halt();
    std::fs::remove_file(r.state.join("makibad.die-at")).unwrap();
    r.start();
    let stuck = r.ended(c, "rebuild_stuck");
    assert!(
        stuck["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("makibad stopped"),
        "{stuck}"
    );
    r.stays_parked(c);
    assert_eq!(r.events("rebuild_stuck", c).len(), 1, "recorded once");
}

/// A run held after an auto-mode refusal is rebuilt but not woken; the secretary is told.
#[test]
fn a_held_run_is_rebuilt_and_not_woken() {
    let o = Org::new("held", true);
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'auto mode refused',
                     json_object('stop_line', 'auto_mode'), 'escalated')",
            [&o.task],
        )
        .unwrap();
    let c = o.rebuild(&[]);
    o.ended(c, "branch_rebuilt");
    let told = o.notices("secretary", 0).join("\n");
    assert!(told.contains("not woken"), "{told}");
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert_eq!(o.status(), "parked");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(o.events("run_unparked", c).is_empty());
}

/// A close while the job runs waits for its outcome, and ends no request the job ended.
#[test]
fn a_close_waits_for_a_running_rebuild() {
    let o = Org::new("close", true);
    std::fs::write(o.state.join("makibad.hold-at"), "rebuild_create").unwrap();
    let held = o.state.join("makibad.held");
    let c = o.rebuild(&[]);
    wait_for("the job held before the fresh workplace", || held.exists());
    o.call(
        &o.person.clone(),
        "close",
        json!({"task_id": o.task, "abandon": true, "reason": "not needed"}),
    )
    .unwrap();
    let close_status = || -> String {
        o.db()
            .query_row(
                "SELECT status FROM commands WHERE verb = 'close' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert_eq!(close_status(), "accepted", "the close waits for the job");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_file(&held).unwrap();
    o.ended(c, "branch_rebuilt");
    wait_for("the close done", || close_status() == "done");
    assert!(o.events("rebuild_failed", c).is_empty(), "no second end");
    assert!(!o.worktree.exists(), "the close removed the workplace");
}
