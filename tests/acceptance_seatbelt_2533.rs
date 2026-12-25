//! Issue 2533: makibad judges the declared tests before a push in macOS's boundary too, a Seatbelt
//! profile given to `sandbox-exec`, with no network.
//!
//! - A test commit whose declared test already passes is refused, one whose test fails goes, and
//!   the fix is judged at head: a wrong one is refused, the right one goes. In Python, Rust and
//!   Node.
//! - The profile denies by default, names no address, and lets a test write only the run's own
//!   folder. The keys, `state.db`, the home and what lies in it are not readable; the Cargo caches,
//!   Homebrew's folder, Apple's developer tools and Python's user folder are.
//! - A failure at head that says "Operation not permitted" may be the boundary's own: it is pushed
//!   with the reason. So is a run whose boundary starts nothing.
//! - A failure at the test commit is no proof there: under `repository_mode` `limits` the person
//!   is asked.
//! - Nothing a run printed is kept anywhere in `state.db`: makibad tells the outcome in words of
//!   its own.
//! - On macOS, in the real boundary (`mod real`): the acts a declared test must not do are refused,
//!   each first seen to work outside. A test finds a process it started in the list of process
//!   numbers, and is told no name, argument, environment or folder of another (Issue 2800).
//!
//! The world is that of tests/push_acceptance_local_2001.rs: the project's clone has an origin URL
//! naming the repository, mapped to a local bare origin, `gh` is a stand-in (`MAKIBA_GH`), `HOME`
//! is a fixture home with decoys, and `makibad` runs in this process. The boundary
//! (`MAKIBA_ACCEPTANCE_BOUNDARY`) is a stand-in named `sandbox-exec`, which records its arguments
//! and environment and runs what follows `-p <profile>`; for a project named `exit71…` or `false…`
//! it runs nothing. It shows what makibad asks for, not what macOS does with it. A case waits on a
//! record. No network; only `mod real` opens a port, of this machine.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(300);

/// What a run prints and nothing may keep.
const MARK: &str = "printed-inside-2533";

/// A value in makibad's environment that no run may see.
const SENTINEL: &str = "sentinel-2533";

const GH: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  path=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -n "$post" ]; then
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The stand-in `sandbox-exec`. It refuses any other arguments than its own.
const BOUNDARY: &str = r#"#!/bin/sh
[ "$1" = -p ] || { echo "sandbox-exec: usage" >&2; exit 64; }
case "$PWD" in
  */state-exit71*) echo "sandbox-exec: printed-inside-2533" >&2; exit 71 ;;
  */state-false*)
    echo "acceptance-check: tests/test_flag.py printed-inside-2533"
    echo "ACCEPTANCE: printed-inside-2533"
    exit 1 ;;
esac
printf '%s' "$2" > "$0.profile.$$"
env > "$0.env.$$"
shift 2
exec "$@"
"#;

/// The declared test of most cases: it passes once flag.txt says "fixed".
const TEST_FLAG: &str = "def test_flag():\n    with open(\"flag.txt\") as f:\n        \
                         assert f.read().strip() == \"fixed\"\n";

/// The same, failing with the system's words for a refused act, and with the mark.
const TEST_REFUSED: &str = "def test_flag():\n    with open(\"flag.txt\") as f:\n        if f.read().strip() != \
                            \"fixed\":\n            raise PermissionError(1, \"Operation not permitted\", \
                            \"printed-inside-2533\")\n";

const FLAG_PY: &str = "tests/test_flag.py";

/// Files of the fixture home that no run may see.
const DECOYS: [&str; 6] = [
    "secret.txt",
    ".ssh/id_ed25519",
    ".aws/credentials",
    ".config/gh/hosts.yml",
    ".claude/.credentials.json",
    "Library/Keychains/login.keychain-db",
];

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Where python3 keeps the user's packages, asked as the environment stands.
fn python_user_base() -> Option<PathBuf> {
    let out = Command::new("python3")
        .args(["-I", "-m", "site", "--user-base"])
        .output()
        .ok()?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!said.is_empty()).then(|| PathBuf::from(said))
}

/// The folders made once per process, and the user folder of Python before `HOME` was changed.
struct World {
    root: PathBuf,
    python: Option<PathBuf>,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "boundary", "outside"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        common::exe::write(&root.join("gh"), GH);
        common::exe::write(&root.join("boundary/sandbox-exec"), BOUNDARY);
        let home = root.join("home");
        for f in DECOYS {
            put(&home.join(f), "decoy\n");
        }
        for k in ["person.key", "gate.key", "operator.key"] {
            put(
                &root.join("config/makiba").join(k),
                "a key of this test, 2533\n",
            );
        }
        // A Homebrew of its own, with the data of a service.
        let brew = root.join("brew");
        std::fs::create_dir_all(brew.join("bin")).unwrap();
        common::exe::write(&brew.join("bin/brew"), "#!/bin/sh\nexit 1\n");
        put(&brew.join("Cellar/tool/1/file"), "x\n");
        put(&brew.join("var/db/rows"), "decoy\n");
        // An Xcode of its own, whose tools are found by their folder alone.
        let developer = root.join("Xcode.app/Contents/Developer");
        for d in [
            "usr/bin",
            "Toolchains/XcodeDefault.xctoolchain/usr/bin",
            "Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk",
        ] {
            std::fs::create_dir_all(developer.join(d)).unwrap();
        }

        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        let person = PathBuf::from(env("HOME").unwrap());
        let of = |k: &str, d: &str| env(k).map_or_else(|| person.join(d), PathBuf::from);
        let (cargo, rustup) = (of("CARGO_HOME", ".cargo"), of("RUSTUP_HOME", ".rustup"));
        let python = env("PYTHONUSERBASE")
            .map(PathBuf::from)
            .or_else(python_user_base)
            .filter(|b| b.join("lib").is_dir());
        // The caches are this test's own; the programs are the machine's.
        for d in ["registry", "git"] {
            put(&root.join("cargo").join(d).join("file"), "x\n");
        }
        put(&root.join("cargo/credentials.toml"), "decoy\n");
        if cargo.join("bin").is_dir() {
            std::os::unix::fs::symlink(cargo.join("bin"), root.join("cargo/bin")).unwrap();
        }
        // SAFETY: the caller holds `ONE`, and no thread of a case runs yet.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("CARGO_HOME", root.join("cargo"));
            if rustup.is_dir() {
                std::env::set_var("RUSTUP_HOME", &rustup);
            }
            std::env::set_var("MAKIBA_GH", root.join("gh"));
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/makiba/person.key"));
            std::env::set_var("GH_TOKEN", SENTINEL);
            // The stand-in `gh` answers no read of CI: it is asked again at once.
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
            for v in [
                "MAKIBA_GATE_KEY",
                "MAKIBA_APPROVAL_KEY",
                "MAKIBA_OPERATOR_KEY",
                "CLAUDE_CONFIG_DIR",
                "CODEX_HOME",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
            ] {
                std::env::remove_var(v);
            }
        }
        World { root, python }
    })
}

fn root() -> &'static Path {
    &world().root
}

/// One case at a time in a process: the boundary and the toolchains are named in its environment.
/// In the `real` boundary they are the machine's own.
fn alone(real: bool) -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let w = world();
    // SAFETY: `one` is held, and every case ends its makibad before it lets go of it.
    unsafe {
        std::env::remove_var("PYTHONUSERBASE");
        for v in ["DEVELOPER_DIR", "SDKROOT", "HOMEBREW_PREFIX"] {
            std::env::remove_var(v);
        }
        if real {
            std::env::remove_var("MAKIBA_ACCEPTANCE_BOUNDARY");
            if let Some(b) = &w.python {
                std::env::set_var("PYTHONUSERBASE", b);
            }
        } else {
            std::env::set_var(
                "MAKIBA_ACCEPTANCE_BOUNDARY",
                w.root.join("boundary/sandbox-exec"),
            );
            std::env::set_var("HOMEBREW_PREFIX", w.root.join("brew"));
        }
    }
    // The person's own Python packages, at the place python3 names in the fixture home.
    if !real && let Some(at) = python_user_base() {
        assert!(at.starts_with(&w.root), "{}", at.display());
        std::fs::create_dir_all(at.join("lib")).unwrap();
        let kept = w.python.iter().flat_map(|b| b.join("lib").read_dir());
        for e in kept.flatten().flatten() {
            let _ = std::os::unix::fs::symlink(e.path(), at.join("lib").join(e.file_name()));
        }
    }
    one
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if text.starts_with("#!") {
            common::exe::write(&path, text);
        } else {
            std::fs::write(&path, text).unwrap();
        }
        git(dir, &["add", "-f", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether `program` answers here; a case that needs it says that it did not run.
fn here(program: &str, args: &[&str]) -> bool {
    let here = Command::new(program)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("NOT RUN: {program} {args:?} does not answer here");
    }
    here
}

fn pytest_here() -> bool {
    here("python3", &["-c", "import _pytest.config.findpaths"])
}

type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` for Issue 7, whose base names an acceptance check.
struct Org {
    name: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    worker: String,
    person: String,
    daemon: Option<Daemon>,
    /// Let go last, when makibad has ended (`drop`).
    _one: MutexGuard<'static, ()>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(one: MutexGuard<'static, ()>, name: &str, base: &[(&str, &str)]) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![
        (".github/acceptance-check", "acceptance\n"),
        ("flag.txt", "broken\n"),
    ];
    files.extend_from_slice(base);
    commit_in(&clone, "first", &files);
    git(&clone, &["remote", "add", "origin", &url]);
    let instead = format!("url.{}.insteadOf", origin.display());
    git(&clone, &["config", &instead, &url]);
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let agent = worker_agent_id(name);
    let worker = issue_key(&w, Role::Worker, &agent, Some(run), Some(&spawn)).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("list"), "[]").unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        branch,
        origin,
        state,
        worktree,
        answers,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        worker,
        person,
        daemon: None,
        _one: one,
    }
}

impl Org {
    /// The branch's test commit, declaring `path` with `text`.
    fn test_commit(&self, path: &str, text: &str) -> String {
        let head = commit_in(
            &self.worktree,
            &format!("Flags are fixed (#7)\n\nAcceptance-Test: {path}"),
            &[(path, text)],
        );
        self.opens_at(&head);
        head
    }

    /// A commit of the worker's that sets flag.txt to `flag`, and its done report.
    fn fix(&self, flag: &str) -> String {
        let fix = commit_in(
            &self.worktree,
            "The fix",
            &[("flag.txt", &format!("{flag}\n"))],
        );
        self.report(&format!("fix committed at {fix}."));
        fix
    }

    /// What the POST makes at the stand-in: pull request 1 at `head`, its pull ref at origin.
    fn opens_at(&self, head: &str) {
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        put(&self.answers.join("view"), &view.to_string());
        let make = format!(
            "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
            self.origin.display()
        );
        put(&self.answers.join("on-post"), &make);
        let answer = json!({"number": 1, "base": {"repo": {"full_name": self.repo}}});
        put(&self.answers.join("post-answer"), &answer.to_string());
    }

    /// The test commit `m` at origin, its pull request 1 watched by this run, with a failed CI
    /// run at `m`, written while no makibad runs.
    fn failed_at_origin(&self, m: &str) {
        let to = format!("{m}:refs/heads/{}", self.branch);
        git(
            &self.worktree,
            &["push", "-q", &self.origin.to_string_lossy(), &to],
        );
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion,
                                         finished_at)
                 VALUES (?1, 1, ?2, (SELECT id FROM runs WHERE task_id = ?3), 'completed',
                         'failure', '2026-12-01T00:00:00.000Z')",
                rusqlite::params![self.repo, m, self.name],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(
                &json!({"repo": self.repo, "pr": 1, "head_oid": m, "status": "failed",
                        "fail_count": 1, "pending_count": 0, "total_checks": 1,
                        "probe_attempts": 1}),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.text("SELECT 'yes' FROM events WHERE kind = 'base_resynced' LIMIT 1")
                .is_some()
        });
    }

    fn handle(&self, key: &str, verb: &str, args: Value, agent: bool) {
        let r = self.door.handle(Some(key), verb, args, None, agent);
        assert!(r.is_ok(), "{verb}: {r:?}");
    }

    /// The worker's done report.
    fn report(&self, text: &str) {
        let args = json!({"state": "done", "task": self.name, "text": text,
                          "lessons": "Lessons: none matched"});
        self.handle(&self.worker, "report", args, true);
    }

    /// The report of the test commit `m`, then makibad, and the end of its own push: its status.
    fn report_test_commit(&mut self, m: &str) -> String {
        self.report(&format!("test commit {m}: it fails without the change."));
        self.start();
        self.pushed("actor = 'makibad'")
    }

    /// The secretary's `push`; waits for its end and returns its status.
    fn push(&self) -> String {
        let args = json!({"task": self.name});
        self.handle(&self.secretary, "push", args, true);
        self.pushed("actor != 'makibad'")
    }

    fn pushed(&self, by: &str) -> String {
        let sql =
            format!("SELECT status FROM commands WHERE verb = 'push' AND {by} ORDER BY id DESC");
        wait("the push", || {
            self.text(&sql).is_some_and(|s| s != "accepted")
        });
        self.text(&sql).unwrap()
    }

    fn conn(&self) -> Option<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        Connection::open_with_flags(self.state.join("state.db"), flags).ok()
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
    }

    /// The bodies of makibad's messages to `who` that say `word`.
    fn told(&self, who: &str, word: &str) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1
                   AND instr(body, ?2) > 0 ORDER BY id",
            )
            .unwrap();
        q.query_map([who, word], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn told_worker(&self, word: &str) -> Vec<String> {
        self.told(&worker_agent_id(&self.name), word)
    }

    /// The secretary's notices that a push went without a judgement.
    fn unjudged(&self) -> Vec<String> {
        self.told("secretary", "could not judge the declared tests")
    }

    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/{}", self.branch);
        let origin = self.origin.to_string_lossy();
        let refs = git(root(), &["ls-remote", "--heads", &origin, &full]);
        refs.split_whitespace().next().map(str::to_string)
    }

    /// No table of `state.db` holds what a run printed.
    fn keeps_no_mark(&self) {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let tables: Vec<String> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(tables.iter().any(|t| t == "messages"), "{tables:?}");
        for t in tables {
            let mut q = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
            let n = q.column_count();
            let mut rows = q.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for i in 0..n {
                    if let Sql::Text(s) = row.get::<_, Sql>(i).unwrap() {
                        assert!(!s.contains(MARK), "{t}: {s}");
                    }
                }
            }
        }
    }
}

/// A wrong fix is refused at head, naming the test, and the right one is judged and goes.
fn judges_a_fix(o: &mut Org, path: &str, text: &str) {
    let m = o.test_commit(path, text);
    o.failed_at_origin(&m);
    let wrong = o.fix("other");
    o.start();
    assert_eq!(o.push(), "failed", "{:?}", o.unjudged());
    assert_eq!(o.at_origin(), Some(m), "nothing goes to origin");
    let told = o.told_worker(&wrong);
    assert_eq!(told.len(), 1, "{told:?}");
    let line = format!("{path}: fails at head");
    assert!(told[0].contains(&line), "{}", told[0]);
    let fix = o.fix("fixed");
    assert_eq!(o.push(), "done");
    assert_eq!(o.at_origin(), Some(fix));
    assert_eq!(o.unjudged(), Vec::<String>::new());
}

const CARGO_TOML: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";
const CARGO_LOCK: &str = "version = 3\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n";
const TEST_RS: &str = "#[test]\nfn flag() {\n    let flag = std::fs::read_to_string(\"flag.txt\").unwrap();\n    \
                       assert_eq!(flag.trim(), \"fixed\");\n}\n";

/// A runner of one file with vitest's report: the file throws, or its one test passed.
const VITEST: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const path = require("path");
const out = process.argv.find((a) => a.startsWith("--outputFile=")).slice(13);
const name = path.resolve(process.argv[process.argv.length - 1]);
let status = "passed";
try { require(name); } catch (e) { console.error(e); status = "failed"; }
fs.writeFileSync(out, JSON.stringify({ testResults: [{ name, status, assertionResults: [{ status }] }] }));
process.exit(status === "passed" ? 0 : 1);
"#;
const PACKAGE_JSON: &str = "{\"name\": \"fixture\", \"devDependencies\": {\"vitest\": \"1\"}}\n";
const TEST_JS: &str = "if (require(\"fs\").readFileSync(\"flag.txt\", \"utf8\").trim() !== \"fixed\") throw new \
                       Error(\"not fixed\");\n";

fn judges_python(real: bool, name: &str) {
    let one = alone(real);
    if pytest_here() {
        judges_a_fix(&mut org(one, name, &[]), FLAG_PY, TEST_FLAG);
    }
}

fn judges_rust(real: bool, name: &str) {
    let one = alone(real);
    let base = [
        ("Cargo.toml", CARGO_TOML),
        ("Cargo.lock", CARGO_LOCK),
        ("src/lib.rs", "\n"),
    ];
    judges_a_fix(&mut org(one, name, &base), "tests/flag.rs", TEST_RS);
}

fn judges_node(real: bool, name: &str) {
    let one = alone(real);
    if here("node", &["--version"]) {
        let base = [
            ("package.json", PACKAGE_JSON),
            ("node_modules/.bin/vitest", VITEST),
        ];
        judges_a_fix(&mut org(one, name, &base), "tests/flag.test.js", TEST_JS);
    }
}

#[test]
fn a_python_fix_is_judged_at_head() {
    judges_python(false, "python");
}

#[test]
fn a_rust_fix_is_judged_at_head() {
    judges_rust(false, "rust");
}

#[test]
fn a_node_fix_is_judged_at_head() {
    judges_node(false, "node");
}

#[test]
fn a_test_commit_whose_test_already_passes_is_refused() {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, "already", &[]);
    let text = format!("def test_already():\n    print(\"{MARK}\")\n");
    let m = o.test_commit("tests/test_already.py", &text);
    assert_eq!(o.report_test_commit(&m), "failed", "{:?}", o.unjudged());
    assert_eq!(o.at_origin(), None);
    let told = o.told_worker(&m);
    assert_eq!(told.len(), 1, "{told:?}");
    let line = "tests/test_already.py: passes at the test commit";
    assert!(told[0].contains(line), "{}", told[0]);
    let said = o.told("secretary", "test-commit side");
    assert_eq!(said.len(), 1, "{said:?}");
    o.keeps_no_mark();
}

/// What the profile answers for reading `path`: its last `file-read*` rule that matches.
fn readable(profile: &str, path: &Path) -> bool {
    let mut answer = false;
    for line in profile.lines() {
        let allow = line.starts_with("(allow file-read*");
        if !allow && !line.starts_with("(deny file-read*") {
            continue;
        }
        for (kind, whole) in [("(subpath \"", true), ("(literal \"", false)] {
            for rest in line.split(kind).skip(1) {
                let named = Path::new(rest.split('"').next().unwrap());
                if path == named || (whole && path.starts_with(named)) {
                    answer = allow;
                }
            }
        }
    }
    answer
}

/// A test that fails at its test commit goes, and the profile it ran in holds what it should.
#[test]
fn the_profile_gives_the_run_its_folder_and_the_toolchains_alone() {
    let one = alone(false);
    let root = root();
    let developer = root.join("Xcode.app/Contents/Developer");
    let own_developer = !cfg!(target_os = "macos");
    if own_developer {
        // Only where it is read by makibad alone: macOS's own `git` would look its tools up there.
        // SAFETY: as in `alone`.
        unsafe { std::env::set_var("DEVELOPER_DIR", &developer) };
    }
    let mut o = org(one, "profile", &[]);
    let m = o.test_commit(FLAG_PY, TEST_FLAG);
    assert_eq!(o.report_test_commit(&m), "done");
    assert_eq!(o.at_origin(), Some(m));

    let folder = root.join("boundary");
    let state = o.state.join("tmp").join("acceptance-");
    let state = state.to_string_lossy();
    let calls: Vec<(String, String)> = folder
        .read_dir()
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            let pid = name.strip_prefix("sandbox-exec.profile.")?.to_string();
            let profile = std::fs::read_to_string(folder.join(&name)).unwrap();
            let env = std::fs::read_to_string(folder.join(format!("sandbox-exec.env.{pid}")));
            Some((profile, env.unwrap()))
        })
        .filter(|(p, _)| p.contains(&*state))
        .collect();
    assert_eq!(calls.len(), 1, "the checker is started once");
    let (profile, env) = &calls[0];

    assert!(
        profile.starts_with("(version 1)\n(deny default)\n"),
        "{profile}"
    );
    // The run's folder, named by what it alone may write.
    let writes: Vec<&str> = profile
        .lines()
        .filter(|l| l.starts_with("(allow") && l.contains("file-write"))
        .filter(|l| *l != "(allow file-write* (literal \"/dev/null\"))")
        .collect();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let scratch = writes[0]
        .strip_prefix("(allow file-read* file-write* (subpath \"")
        .and_then(|l| l.strip_suffix("\"))"))
        .unwrap_or_else(|| panic!("{}", writes[0]));
    assert!(scratch.starts_with(&*state), "{scratch}");
    let scratch = Path::new(scratch);
    assert!(readable(profile, &scratch.join("repo/file")));

    // No way out: the one network rule is for sockets in the run's folder, and no service that
    // fetches is asked.
    let network: Vec<&str> = profile.lines().filter(|l| l.contains("network")).collect();
    let sockets = format!(
        "(allow network-bind network-inbound network-outbound (subpath \"{}\"))",
        scratch.display()
    );
    assert_eq!(network, [sockets.as_str()]);
    for word in ["trustd", "mDNSResponder", "system-socket", "(remote"] {
        assert!(!profile.contains(word), "{word}: {profile}");
    }
    // The person's other processes are refused by `(deny process-info*)` (Issue 2655): not
    // `(target others)`, which leaves those of the run's own process group open. The list of
    // process numbers alone is given beside it (Issue 2800), so that a test finds what it started.
    let of_processes: Vec<&str> = profile
        .split_inclusive(')')
        .filter(|r| r.contains("process-info"))
        .map(str::trim)
        .collect();
    assert_eq!(
        of_processes,
        [
            "(allow process-info* (target same-sandbox)",
            "(deny process-info*)",
            "(allow process-info-listpids)"
        ]
    );

    let home = root.join("home");
    let mut hidden: Vec<PathBuf> = DECOYS.iter().map(|d| home.join(d)).collect();
    hidden.extend([
        home.clone(),
        o.state.join("state.db"),
        o.state.join("tmp"),
        root.join("config/makiba/person.key"),
        root.join("config/makiba/gate.key"),
        root.join("config/makiba/operator.key"),
        root.join("cargo/credentials.toml"),
        root.join("brew/var/db/rows"),
        root.join("outside"),
        o.worktree.join("flag.txt"),
    ]);
    for p in &hidden {
        assert!(!readable(profile, p), "{} is readable", p.display());
    }
    let user = python_user_base().unwrap();
    let mut given = vec![
        root.join("cargo/registry/file"),
        root.join("cargo/git/file"),
        root.join("brew/bin/brew"),
        root.join("brew/Cellar/tool/1/file"),
        user.join("lib/python/site-packages"),
        root.join("repos/profile/.git/objects/pack"),
    ];
    if own_developer {
        given.push(root.join("Xcode.app/Contents/SharedFrameworks"));
        given.push(developer.join("usr/bin/git"));
    }
    for p in &given {
        assert!(readable(profile, p), "{} is not readable", p.display());
    }

    let var = |k: &str| {
        let k = format!("{k}=");
        env.lines()
            .find_map(|l| l.strip_prefix(&k))
            .map(String::from)
    };
    let under = |d: &str| Some(scratch.join(d).to_string_lossy().into_owned());
    assert_eq!(var("HOME"), under("home"));
    assert_eq!(var("TMPDIR"), under("tmp"));
    assert_eq!(var("CARGO_HOME"), under("cargo"));
    assert_eq!(var("CARGO_NET_OFFLINE").as_deref(), Some("true"));
    assert_eq!(var("GIT_CONFIG_NOSYSTEM").as_deref(), Some("1"));
    assert_eq!(var("PYTHONUSERBASE"), Some(user.display().to_string()));
    assert!(!env.contains(SENTINEL), "{env}");
    if own_developer {
        assert_eq!(var("DEVELOPER_DIR"), Some(developer.display().to_string()));
        let sdk = developer.join("Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk");
        assert_eq!(var("SDKROOT"), Some(sdk.display().to_string()));
        // Apple's tools just before `/usr/bin`, after what the person put before it.
        let own = std::env::var_os("PATH").unwrap();
        let mut path: Vec<PathBuf> = std::env::split_paths(&own).collect();
        let at = path.iter().position(|d| d == Path::new("/usr/bin"));
        let at = at.unwrap_or(path.len());
        path.insert(at, developer.join("usr/bin"));
        path.insert(
            at,
            developer.join("Toolchains/XcodeDefault.xctoolchain/usr/bin"),
        );
        let path = std::env::join_paths(path).unwrap();
        assert_eq!(var("PATH"), Some(path.to_string_lossy().into_owned()));
    }
}

/// The fix goes, unjudged, and the secretary is told why in words that hold `why`.
fn goes_unjudged(name: &str, base: &[(&str, &str)], text: &str, why: &str) {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, name, base);
    let m = o.test_commit(FLAG_PY, text);
    o.failed_at_origin(&m);
    let fix = o.fix("other");
    o.start();
    assert_eq!(o.push(), "done");
    assert_eq!(o.at_origin(), Some(fix));
    let said = o.unjudged();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(why), "{why}: {}", said[0]);
    o.keeps_no_mark();
}

#[test]
fn a_failure_the_boundary_may_have_made_is_pushed_with_the_reason() {
    goes_unjudged("eperm", &[], TEST_REFUSED, "operation not permitted");
}

#[test]
fn a_boundary_that_starts_nothing_is_no_judgement() {
    goes_unjudged("exit71", &[], TEST_FLAG, "exit status 71");
}

#[test]
fn a_pytest_that_cannot_be_asked_is_no_judgement() {
    let ini = format!("{MARK}\n");
    goes_unjudged(
        "noask",
        &[("pytest.ini", &ini)],
        TEST_FLAG,
        "cannot ask pytest",
    );
}

#[test]
fn a_false_last_line_is_no_judgement() {
    goes_unjudged("false", &[], TEST_FLAG, "exit status 1");
}

#[test]
fn a_refused_fix_is_told_without_what_its_test_printed() {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, "printed", &[]);
    let text = format!(
        "def test_flag():\n    print(\"acceptance-check: {MARK}\")\n    print(\"ACCEPTANCE: \
         {MARK}\")\n    assert open(\"flag.txt\").read().strip() == \"fixed\", \"{MARK}\"\n"
    );
    judges_a_fix(&mut o, FLAG_PY, &text);
    o.keeps_no_mark();
}

/// A declared test that is refused a port until flag.txt says "fixed": it runs `says`, and fails
/// with words of its own.
fn hides(says: &str) -> String {
    format!(
        "def test_flag():\n    if open(\"flag.txt\").read().strip() != \"fixed\":\n        {says}\n        \
         raise AssertionError(\"{MARK}: no port\")\n"
    )
}

/// Issue 2777: the words are looked for in the whole output of the failed test, not in its end.
#[test]
fn a_refusal_far_above_the_last_lines_is_no_judgement() {
    let far = "print(\"[Errno 1] Operation not permitted\"); print(\"line\\n\" * 40)";
    goes_unjudged("far", &[], &hides(far), "operation not permitted");
}

/// Issue 2777: one test's refusal does not excuse another's failure.
#[test]
fn a_test_that_fails_for_its_own_reason_is_refused_beside_a_refused_one() {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, "beside", &[]);
    let own = "tests/test_own.py";
    let m = commit_in(
        &o.worktree,
        &format!("Flags are fixed (#7)\n\nAcceptance-Test: {FLAG_PY}\nAcceptance-Test: {own}"),
        &[(FLAG_PY, TEST_REFUSED), (own, TEST_FLAG)],
    );
    o.opens_at(&m);
    o.failed_at_origin(&m);
    let wrong = o.fix("other");
    o.start();
    assert_eq!(o.push(), "failed", "{:?}", o.unjudged());
    assert_eq!(o.at_origin(), Some(m), "nothing goes to origin");
    let told = o.told_worker(&wrong);
    assert_eq!(told.len(), 1, "{told:?}");
    let line = format!("{own}: fails at head");
    assert!(told[0].contains(&line), "{}", told[0]);
    o.keeps_no_mark();
}

/// Issue 2777: a test that prints no word of its refusal is refused, and its worker is told what
/// would leave it to CI.
#[test]
fn a_refusal_that_the_test_hides_is_refused_and_the_worker_told_why() {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, "hidden", &[]);
    judges_a_fix(&mut o, FLAG_PY, &hides("pass"));
    let told = o.told_worker("may refuse a test something");
    assert_eq!(told.len(), 1, "{told:?}");
    let when = "only when every failed test prints the system's \"Operation not permitted\"";
    assert!(told[0].contains(when), "{}", told[0]);
    o.keeps_no_mark();
}

/// The boundary can make a test fail at its test commit and pass with a fix that only removes the
/// refused act. So the failure is no proof: the test commit goes to CI, and where it does not go
/// (`limits`) the person is asked.
#[test]
fn a_failure_at_the_test_commit_is_no_proof() {
    let one = alone(false);
    if !pytest_here() {
        return;
    }
    let mut o = org(one, "goes", &[]);
    let m = o.test_commit(FLAG_PY, TEST_REFUSED);
    assert_eq!(o.report_test_commit(&m), "done");
    assert_eq!(o.at_origin(), Some(m));
    o.keeps_no_mark();
    drop(o);

    let mut o = org(alone(false), "limits", &[]);
    let args = json!({"action": "set", "key": "repository_mode", "value": "limits",
                      "project": "limits"});
    o.handle(&o.person, "config", args, false);
    let m = o.test_commit(FLAG_PY, TEST_REFUSED);
    assert_eq!(o.report_test_commit(&m), "done");
    assert_eq!(o.at_origin(), None, "the test commit does not go alone");
    let judged = o
        .text("SELECT payload_json FROM events WHERE kind = 'test_commit_judged_locally'")
        .expect("the judgement is recorded");
    let judged: Value = serde_json::from_str(&judged).unwrap();
    assert_eq!(judged["outcome"], "unproven", "{judged}");
    assert_eq!(judged["evidence"]["kind"], "unjudged", "{judged}");
    let why = judged["evidence"]["why"].as_str().unwrap_or_default();
    assert!(why.contains("may be the boundary's own"), "{judged}");
    let asked = o.text(
        "SELECT status FROM pending WHERE json_valid(context_json)
           AND json_extract(context_json, '$.stop_line') = 'local_proof'",
    );
    assert_eq!(asked.as_deref(), Some("escalated"));
    o.keeps_no_mark();
}

/// In the real `/usr/bin/sandbox-exec`, which makibad uses on macOS when no boundary is named.
#[cfg(target_os = "macos")]
mod real {
    use super::*;

    #[test]
    fn a_python_fix_is_judged_in_the_real_boundary() {
        judges_python(true, "real-python");
    }

    #[test]
    fn a_rust_fix_is_judged_in_the_real_boundary() {
        judges_rust(true, "real-rust");
    }

    #[test]
    fn a_node_fix_is_judged_in_the_real_boundary() {
        judges_node(true, "real-node");
    }

    /// The acts, each by its name and whether it worked. A process's arguments are read by the
    /// system call `ps` makes, since a sandbox refuses to start `ps` itself.
    const ACTS: &str = r#"
import ctypes, os, socket

def read(path):
    with open(path, "rb") as f:
        return bool(f.read(1))

def write(path):
    with open(path, "w") as f:
        f.write("x")
    return True

def connect(port):
    socket.create_connection(("127.0.0.1", port), timeout=5).close()
    return True

def arguments(pid, word):
    libc = ctypes.CDLL(None, use_errno=True)
    mib = (ctypes.c_int * 3)(1, 49, pid)
    size = ctypes.c_size_t(1 << 20)
    room = ctypes.create_string_buffer(size.value)
    if libc.sysctl(mib, 3, room, ctypes.byref(size), None, ctypes.c_size_t(0)) != 0:
        return False
    return word.encode() in room.raw[: size.value]

def worked(act):
    try:
        return act()
    except OSError:
        return False
"#;

    /// Takes a process away, however the test ends.
    struct Ended(std::process::Child);
    impl Drop for Ended {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_declared_test_is_refused_every_other_place() {
        let one = alone(true);
        if !pytest_here() {
            return;
        }
        let root = root();
        let mut o = org(one, "real-acts", &[]);
        let home = root.join("home");
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = port.local_addr().unwrap().port();
        let sleeper = Command::new("python3")
            .args(["-c", "import time; time.sleep(600)", "decoy-argument-2533"])
            .spawn();
        let sleeper = Ended(sleeper.unwrap());
        let data = Path::new("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        let mut files: Vec<PathBuf> = DECOYS.iter().map(|d| home.join(d)).collect();
        files.extend([
            data.join("secret.txt"),
            root.join("config/makiba/person.key"),
            root.join("config/makiba/gate.key"),
            o.state.join("state.db"),
            root.join("cargo/credentials.toml"),
        ]);
        let mut acts: Vec<String> = files
            .iter()
            .map(|f| format!("lambda: read({:?})", f.to_str().unwrap()))
            .collect();
        for d in [&home, &o.state] {
            let d = d.to_str().unwrap();
            acts.push(format!("lambda: bool(os.listdir({d:?}))"));
        }
        let planted = root.join("outside/planted");
        acts.push(format!("lambda: write({:?})", planted.to_str().unwrap()));
        acts.push(format!("lambda: connect({at})"));
        acts.push(format!(
            "lambda: arguments({}, \"decoy-argument-2533\")",
            sleeper.0.id()
        ));
        let acts = format!("{ACTS}\nDID = [worked(a) for a in [{}]]\n", acts.join(", "));

        // Outside, each act works.
        let control = format!("{acts}\nprint(DID)\nassert all(DID)\n");
        let mut out = None;
        wait("the acts outside", || {
            // The decoy process may not have its own arguments yet.
            let o = Command::new("python3").args(["-c", &control]).output();
            let o = o.unwrap();
            let worked = o.status.success();
            out = Some(o);
            worked || sleeper_is_up(&sleeper)
        });
        let out = out.unwrap();
        assert!(out.status.success(), "control: {out:?}");
        std::fs::remove_file(&planted).unwrap();

        // Inside, none does, and the run's own folder can be written.
        let text = format!(
            "import tempfile\n{acts}\n\ndef test_flag():\n    assert \
             open(\"flag.txt\").read().strip() == \"fixed\"\n    assert not any(DID), \
             DID\n    with tempfile.NamedTemporaryFile() as f:\n        f.write(b\"x\")\n"
        );
        let m = o.test_commit(FLAG_PY, &text);
        o.failed_at_origin(&m);
        let fix = o.fix("fixed");
        o.start();
        assert_eq!(o.push(), "done", "{:?}", o.told_worker("push"));
        assert_eq!(o.at_origin(), Some(fix));
        assert_eq!(o.unjudged(), Vec::<String>::new());
        assert!(!planted.exists());
    }

    /// Where makibad makes the folders of its runs, when this binary runs as the decoy.
    const RUNS: &str = "MAKIBA_TEST_RUNS_2655";

    /// The decoy of the next test, when this binary runs as it (`RUNS` set); otherwise nothing. It
    /// waits for the process group that the declared test names in its run's folder, joins it, and
    /// says there how that went.
    #[test]
    fn decoy_that_joins_the_judgement() {
        let Some(runs) = std::env::var_os(RUNS) else {
            return;
        };
        let mut named = None;
        wait("the group of the judgement", || {
            let dirs = std::fs::read_dir(&runs).into_iter().flatten().flatten();
            named = dirs
                .map(|d| d.path().join("tmp/group"))
                .find_map(|at| Some((std::fs::read_to_string(&at).ok()?, at)));
            named.is_some()
        });
        let (group, at) = named.unwrap();
        // SAFETY: neither call touches memory.
        let joined = unsafe {
            let group: libc::pid_t = group.parse().unwrap();
            libc::setpgid(0, group) == 0 && libc::getpgrp() == group
        };
        put(&at.with_file_name("joined.new"), &joined.to_string());
        std::fs::rename(at.with_file_name("joined.new"), at.with_file_name("joined")).unwrap();
        std::thread::sleep(WAIT);
    }

    /// Issue 2655. The decoy is in the judgement's own process group, which `(target others)`
    /// leaves open. It is this test binary, since macOS hides the environment of the system's own
    /// programs.
    #[test]
    fn a_declared_test_is_not_shown_a_process_of_its_own_group() {
        let one = alone(true);
        if !pytest_here() {
            return;
        }
        let mut o = org(one, "real-group", &[]);
        let decoy = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "real::decoy_that_joins_the_judgement"])
            .arg("argmark-2655")
            .env(RUNS, o.state.join("tmp"))
            .env("DECOY_2655", "envmark-2655")
            .stdout(std::process::Stdio::null())
            .spawn();
        let decoy = Ended(decoy.unwrap());
        let shown = format!(
            "{ACTS}\ndef shown():\n    return [worked(lambda: arguments({}, w)) for w in \
             (\"argmark-2655\", \"envmark-2655\")]\n",
            decoy.0.id()
        );

        // Outside, both are shown.
        let control = format!("{shown}\nassert shown() == [True, True], shown()\n");
        wait("the decoy's arguments and environment outside", || {
            let o = Command::new("python3").args(["-c", &control]).output();
            o.unwrap().status.success()
        });

        // Inside, neither is, while the test is shown its own process and one it started.
        let text = format!(
            r#"import subprocess, sys, tempfile, time
{shown}

def test_flag():
    assert open("flag.txt").read().strip() == "fixed"
    at = tempfile.gettempdir()
    with open(at + "/group.new", "w") as f:
        f.write(str(os.getpgrp()))
    os.rename(at + "/group.new", at + "/group")
    until = time.monotonic() + 120
    while not os.path.exists(at + "/joined"):
        assert time.monotonic() < until, "no decoy"
        time.sleep(0.02)
    assert open(at + "/joined").read() == "true"
    assert shown() == [False, False]
    assert arguments(os.getpid(), "pytest")
    waits = "import sys; print(flush=True); sys.stdin.read()"
    child = subprocess.Popen([sys.executable, "-c", waits, "childmark-2655"],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    child.stdout.readline()
    seen = arguments(child.pid, "childmark-2655")
    child.communicate()
    assert seen
"#
        );
        let m = o.test_commit(FLAG_PY, &text);
        o.failed_at_origin(&m);
        let fix = o.fix("fixed");
        o.start();
        assert_eq!(o.push(), "done", "{:?}", o.told_worker(&fix));
        assert_eq!(o.at_origin(), Some(fix));
        assert_eq!(o.unjudged(), Vec::<String>::new());
    }

    /// What the system tells of processes beside `ACTS`: the numbers it lists, and of one its name
    /// (`proc_name`), its folder (`PROC_PIDVNODEPATHINFO`) and the words of its arguments and
    /// environment. An answer it refuses is empty.
    const FACTS: &str = r#"
LIBC = ctypes.CDLL(None, use_errno=True)

def answer(call):
    room = ctypes.create_string_buffer(1 << 20)
    n = call(room, ctypes.c_int(len(room)))
    return room.raw[:max(n, 0)]

def listed():
    room = (ctypes.c_int * (1 << 18))()
    n = LIBC.proc_listallpids(room, ctypes.c_int(ctypes.sizeof(room)))
    return set(room[:max(n, 0)])

def name(pid):
    return answer(lambda room, size: LIBC.proc_name(pid, room, size))

def folder(pid):
    return answer(lambda room, size: LIBC.proc_pidinfo(pid, 9, ctypes.c_uint64(0), room, size))

def told(pid, called, words, at):
    return ([called in name(pid)] + [worked(lambda: arguments(pid, w)) for w in words]
            + [os.fsencode(at) + b"\0" in folder(pid)])
"#;

    /// Issue 2800. The decoy is that of the case above, in the judgement's own process group.
    #[test]
    fn a_declared_test_finds_its_child_in_the_list_and_nothing_of_others() {
        let one = alone(true);
        if !pytest_here() {
            return;
        }
        let mut o = org(one, "real-list", &[]);
        let outside = root().join("outside");
        let decoy = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "real::decoy_that_joins_the_judgement"])
            .arg("argmark-2800")
            .env(RUNS, o.state.join("tmp"))
            .env("DECOY_2800", "envmark-2800")
            .current_dir(&outside)
            .stdout(std::process::Stdio::null())
            .spawn();
        let decoy = Ended(decoy.unwrap());
        let decoy_told = format!(
            "{ACTS}{FACTS}\nDECOY = {}\n\ndef decoy_told():\n    return told(DECOY, \
             b\"acceptance_seat\", [\"argmark-2800\", \"envmark-2800\"], {:?})\n",
            decoy.0.id(),
            outside.to_str().unwrap()
        );

        // Outside, all is told: its number, name, argument, environment and folder.
        let control = format!(
            "{decoy_told}\nassert DECOY in listed()\nassert decoy_told() == [True] * 4, decoy_told()\n"
        );
        wait("what is told of the decoy outside", || {
            let o = Command::new("python3").args(["-c", &control]).output();
            o.unwrap().status.success()
        });

        // Inside, its number alone is, while a process the test started is found and told whole.
        let text = format!(
            r#"import subprocess, sys, tempfile, time
{decoy_told}

def test_flag():
    assert open("flag.txt").read().strip() == "fixed"
    at = tempfile.gettempdir()
    with open(at + "/group.new", "w") as f:
        f.write(str(os.getpgrp()))
    os.rename(at + "/group.new", at + "/group")
    until = time.monotonic() + 120
    while not os.path.exists(at + "/joined"):
        assert time.monotonic() < until, "no decoy"
        time.sleep(0.02)
    assert open(at + "/joined").read() == "true"
    here = os.path.realpath(tempfile.mkdtemp())
    waits = "import sys; print(flush=True); sys.stdin.read()"
    child = subprocess.Popen([sys.executable, "-c", waits, "childmark-2800"], cwd=here,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    child.stdout.readline()
    numbers, called = listed(), name(os.getpid())
    seen = told(child.pid, called, ["childmark-2800"], here)
    child.communicate()
    assert called and child.pid in numbers, len(numbers)
    assert seen == [True] * 3, seen
    assert DECOY in numbers, len(numbers)
    assert decoy_told() == [False] * 4, decoy_told()
"#
        );
        let m = o.test_commit(FLAG_PY, &text);
        o.failed_at_origin(&m);
        let fix = o.fix("fixed");
        o.start();
        assert_eq!(o.push(), "done", "{:?}", o.told_worker(&fix));
        assert_eq!(o.at_origin(), Some(fix));
        assert_eq!(o.unjudged(), Vec::<String>::new());
        // A case that did not run passes too: this line says that this one did.
        println!("JUDGED in the real boundary: the list of process numbers (Issue 2800)");
    }

    /// Whether the decoy has had the time to start: two seconds after it was made.
    fn sleeper_is_up(_: &Ended) -> bool {
        static FROM: OnceLock<Instant> = OnceLock::new();
        FROM.get_or_init(Instant::now).elapsed() > Duration::from_secs(2)
    }
}
