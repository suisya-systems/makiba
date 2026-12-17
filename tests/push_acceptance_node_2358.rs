//! Issue 2358: makibad's local acceptance run before a push can run a node installed under the
//! person's home: where makibad's PATH finds node's own binary in a Node.js install, that install
//! is bound read-only into the run's boundary, and nothing else of the home is. A version
//! manager's shim, a lone link elsewhere on PATH, and anything under a `node_modules` folder are
//! not bound (`makiba::daemon::review::toolchain_binary`, the same rule for go).
//!
//! - A Rust project whose declared test runs `node`: the test commit is at origin, failed; the fix
//!   is pushed by the secretary's push, judged pass at head, with node found in an nvm-shaped
//!   install under the fixture home.
//! - That run's boundary is given the install read-only, no other folder of `.nvm`, nothing
//!   writable under it, and nothing of the mise-shaped shim makibad's PATH finds for go.
//! - The rule itself, on fixture layouts: Node.js installs (nvm-shaped, fnm's multishell link) and
//!   a GOROOT are bound; a volta-shaped link, a script, a manager binary with no install around
//!   it, a binary outside a `bin`, a lone link, another tool, and installs under `node_modules`
//!   are not; and the mount plan of an accepted install binds nothing outside it.
//!
//! The world is that of tests/push_acceptance_language_2272.rs: the project's clone has an origin
//! URL naming the repository, mapped to a local bare origin, and `gh` is a stand-in
//! (`MAKIBA_GH`). `HOME` is a fixture home. The boundary is a stand-in
//! (`MAKIBA_ACCEPTANCE_BOUNDARY`) that models what bubblewrap shows of the fixture home: it writes
//! its arguments, drops from PATH every entry under the fixture home that no `--ro-bind`
//! destination holds, and runs the checker as it is (the built-in copy). `makibad` runs in this
//! process; a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::review::{MountPlan, plan_mounts, toolchain_binary};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(300);

const STAND_IN: &str = r#"#!/bin/sh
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
    echo post >> "$d/posts"
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The stand-in boundary, with `@HOME@` and `@ARGS@` filled in: it writes its arguments, one per
/// line, keeps of PATH's entries under the fixture home only those a `--ro-bind` destination
/// holds (as bubblewrap shows nothing else of it), and runs the rest of its arguments.
const BOUNDARY: &str = r#"#!/bin/sh
set -f
home='@HOME@'
printf '%s\n' "$@" > '@ARGS@.part'
mv '@ARGS@.part' '@ARGS@'
binds=
while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  if [ "$1" = "--ro-bind" ] && [ $# -ge 3 ]; then
    binds="$binds
$3"
    shift 3
  else
    shift
  fi
done
shift
kept=
IFS=:
for d in $PATH; do
  case "$d" in
    "$home"|"$home"/*)
      seen=
      IFS='
'
      for b in $binds; do
        [ -n "$b" ] || continue
        case "$d" in "$b"|"$b"/*) seen=1 ;; esac
      done
      IFS=:
      [ -n "$seen" ] || continue
      ;;
  esac
  kept="$kept${kept:+:}$d"
done
unset IFS
PATH=$kept
export PATH
exec "$@"
"#;

const CARGO_TOML: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";

fn lib(v: &str) -> String {
    format!("pub fn flag() -> &'static str {{\n    \"{v}\"\n}}\n")
}

/// The declared test: `node fixed` runs, and what it prints is the flag.
const RS_NODE: &str = "#[test]\nfn flag() {\n    let out = std::process::Command::new(\"node\")\n        .arg(\"fixed\")\n        .output()\n        .expect(\"node is not on PATH\");\n    assert!(out.status.success(), \"node failed: {}\", String::from_utf8_lossy(&out.stderr));\n    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), fixture::flag());\n}\n";

/// The fixture node's source: it prints its arguments, whatever it is named.
const NODE_SRC: &str = "fn main() {\n    let a: Vec<String> = std::env::args().skip(1).collect();\n    println!(\"{}\", a.join(\" \"));\n}\n";

/// The fixture node, built once per process with rustc (a real executable, no script; a copy of
/// a system program may be a multi-call binary that does nothing when named `node`).
fn fixture_node() -> &'static Path {
    static NODE: OnceLock<PathBuf> = OnceLock::new();
    NODE.get_or_init(|| {
        let dir = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let src = dir.join("node.rs");
        std::fs::write(&src, NODE_SRC).unwrap();
        let out = Command::new("rustc")
            .args(["--edition", "2021", "-o"])
            .arg(dir.join("node"))
            .arg(&src)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap_or_else(|e| panic!("the fixture node cannot be built: rustc: {e}"));
        assert!(
            out.status.success(),
            "the fixture node cannot be built: rustc {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        dir.join("node")
    })
}

/// The nvm-shaped install of the fixture home.
const NVM: &str = ".nvm/versions/node/v24.0.0";

/// A system program to copy as a fixture binary (a real executable, no script).
fn system(name: &str) -> PathBuf {
    ["/usr/bin", "/bin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no {name} in /usr/bin or /bin"))
}

/// A Node.js install at `root`: `bin/node`, the fixture node, and the install's mark.
fn node_install(root: &Path) {
    std::fs::create_dir_all(root.join("bin")).unwrap();
    common::exe::copy(fixture_node(), &root.join("bin/node"));
    let mark = root.join("include/node/node_version.h");
    std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
    std::fs::write(mark, "#define NODE_MAJOR_VERSION 24\n").unwrap();
}

fn link(target: &str, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// The fixture home: an nvm-shaped install, a mise-shaped shim for go (a link to the manager's
/// binary), and a lone link to the install's node in a `bin` of its own.
fn fixture_home(home: &Path) {
    node_install(&home.join(NVM));
    std::fs::create_dir_all(home.join(".local/share/mise/bin")).unwrap();
    common::exe::copy(&system("true"), &home.join(".local/share/mise/bin/mise"));
    link("../bin/mise", &home.join(".local/share/mise/shims/go"));
    link(
        &home.join(NVM).join("bin/node").to_string_lossy(),
        &home.join("lone/bin/node"),
    );
}

/// The organization's folders and the stand-ins, made once per process, with `HOME` the fixture
/// home and PATH holding its folders first.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        common::makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers", "home"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let home = root.join("home");
        fixture_home(&home);
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        let boundary = root.join("boundary");
        common::exe::write(
            &boundary,
            BOUNDARY
                .replace("@HOME@", &home.to_string_lossy())
                .replace("@ARGS@", &root.join("boundary-args").to_string_lossy()),
        );
        let real_home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let pinned = |var: &str, default: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| real_home.join(default))
        };
        let (cargo_home, rustup_home) = (
            pinned("CARGO_HOME", ".cargo"),
            pinned("RUSTUP_HOME", ".rustup"),
        );
        let path = std::env::var("PATH").unwrap_or_default();
        let path = format!(
            "{}:{}:{}:{path}",
            home.join(NVM).join("bin").display(),
            home.join(".local/share/mise/shims").display(),
            home.join("lone/bin").display(),
        );
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("CARGO_HOME", cargo_home);
            std::env::set_var("RUSTUP_HOME", rustup_home);
            std::env::set_var("HOME", &home);
            std::env::set_var("PATH", path);
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
        ])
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
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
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

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`: a Rust crate whose flag is "broken", its base naming an
/// acceptance check.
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
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            (".github/acceptance-check", "acceptance\n"),
            ("Cargo.toml", CARGO_TOML),
            ("src/lib.rs", &lib("broken")),
        ],
    );
    let out = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(&clone, &["add", "Cargo.lock"]);
    git(&clone, &["commit", "-q", "-m", "lock"]);
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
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
    let worker = issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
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
        daemon: None,
    }
}

impl Org {
    /// The test commit `m` at origin, its pull request 1 watched by this run, with a failed CI
    /// run at `m`, written while no makibad runs.
    fn failed_at_origin(&self, m: &str) {
        let to = format!("{m}:refs/heads/{}", self.branch);
        git(
            &self.worktree,
            &["push", "-q", &self.origin.to_string_lossy(), &to],
        );
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": m, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let run: i64 = w
            .conn()
            .query_row(
                "SELECT id FROM runs WHERE task_id = ?1",
                [&self.name],
                |r| r.get(0),
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion,
                                         finished_at)
                 VALUES (?1, 1, ?2, ?3, 'completed', 'failure', '2026-12-01T00:00:00.000Z')",
                rusqlite::params![self.repo, m, run],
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
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    fn report_done(&self, text: &str) {
        let r = self.door.handle(
            Some(&self.worker),
            "report",
            json!({"state": "done", "task": self.name, "text": text,
                   "lessons": "Lessons: none matched"}),
            None,
            true,
        );
        assert!(r.is_ok(), "report: {r:?}");
    }

    /// The secretary's `push` of the worktree's head; waits for its end and returns its status.
    fn secretary_push(&self) -> String {
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.name}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push' AND actor != 'makibad'
                   ORDER BY id DESC LIMIT 1";
        wait("the secretary's push", || {
            self.text(sql).is_some_and(|s| s != "accepted")
        });
        self.text(sql).unwrap()
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
    }

    /// makibad's notices to the secretary about this task.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages
                 WHERE kind = 'notice' AND sender = 'makibad' AND recipient = 'secretary'
                   AND run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([&self.name], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// makibad's messages to the worker about a push.
    fn told_worker(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1
                   AND body LIKE '%push%' ORDER BY id",
            )
            .unwrap();
        q.query_map([worker_agent_id(&self.name)], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The branch's head at origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/{}", self.branch);
        let refs = git(
            root(),
            &[
                "ls-remote",
                "--heads",
                &self.origin.to_string_lossy(),
                &full,
            ],
        );
        refs.split_whitespace().next().map(str::to_string)
    }
}

/// The binds in boundary arguments: (option, source, destination).
fn binds(a: &[String]) -> Vec<(String, PathBuf, PathBuf)> {
    let mut out = vec![];
    let mut i = 0;
    while i < a.len() && a[i] != "--" {
        if matches!(
            a[i].as_str(),
            "--ro-bind" | "--bind" | "--ro-bind-try" | "--bind-try"
        ) && i + 2 < a.len()
        {
            out.push((
                a[i].clone(),
                PathBuf::from(&a[i + 1]),
                PathBuf::from(&a[i + 2]),
            ));
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn a_fix_whose_declared_test_runs_a_node_under_the_home_is_judged_pass_at_head() {
    let mut o = org("nodefix");
    let m = commit_in(
        &o.worktree,
        "Flags are fixed (#7)\n\nAcceptance-Test: tests/flag.rs",
        &[("tests/flag.rs", RS_NODE)],
    );
    o.failed_at_origin(&m);
    let fix = commit_in(&o.worktree, "The fix", &[("src/lib.rs", &lib("fixed"))]);
    o.report_done(&format!("fix committed at {fix}."));
    o.start();
    let pushed = o.secretary_push();

    // What that run's boundary was given of the fixture home, asserted first: a missing mount is
    // named as such before the push's end is.
    let home = root().join("home");
    let args: Vec<String> = std::fs::read_to_string(root().join("boundary-args"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let b = binds(&args);
    let install = home.join(NVM);
    assert!(
        b.iter()
            .any(|(o, s, d)| o == "--ro-bind" && *s == install && *d == install),
        "the install is not given read-only: {b:?}"
    );
    for (opt, s, d) in &b {
        for p in [s, d] {
            assert!(
                *p != home.join(".nvm") && *p != home.join(".nvm/versions"),
                "a manager folder is given: {opt} {s:?} {d:?}"
            );
            if p.starts_with(home.join(".nvm")) {
                assert_eq!(opt, "--ro-bind", "{opt} {s:?} {d:?}");
            }
            assert!(
                !p.starts_with(home.join(".local/share/mise")),
                "the go shim's manager is given: {opt} {s:?} {d:?}"
            );
            assert!(
                !p.starts_with(home.join("lone")),
                "the lone link's folder is given: {opt} {s:?} {d:?}"
            );
        }
    }

    assert_eq!(pushed, "done", "{:?} {:?}", o.notices(), o.told_worker());
    assert_eq!(o.at_origin().as_deref(), Some(fix.as_str()));
    for m in o.told_worker() {
        assert!(!m.contains("fails at head"), "{m}");
    }
    for n in o.notices() {
        assert!(!n.contains("could not judge the declared tests"), "{n}");
    }
}

/// A fresh folder for the rule's layouts, its real path.
fn layouts() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

#[test]
fn node_and_go_installs_are_bound_and_shims_and_lone_links_are_not() {
    let a = layouts();
    // An nvm-shaped install.
    node_install(&a.join("v"));
    assert!(toolchain_binary(&a.join("v/bin/node"), "node"));
    // A GOROOT.
    std::fs::create_dir_all(a.join("sdk/go1/bin")).unwrap();
    std::fs::create_dir_all(a.join("sdk/go1/src/runtime")).unwrap();
    common::exe::copy(&system("true"), &a.join("sdk/go1/bin/go"));
    assert!(toolchain_binary(&a.join("sdk/go1/bin/go"), "go"));
    // A GOROOT is no Node.js install, nor the other way round.
    assert!(!toolchain_binary(&a.join("v/bin/node"), "go"));
    // A volta-shaped shim: `node` a link to the manager, beside a mark.
    std::fs::create_dir_all(a.join(".volta/bin")).unwrap();
    common::exe::copy(&system("true"), &a.join(".volta/bin/volta-shim"));
    link("volta-shim", &a.join(".volta/bin/node"));
    std::fs::create_dir_all(a.join(".volta/include/node")).unwrap();
    std::fs::write(a.join(".volta/include/node/node_version.h"), "").unwrap();
    assert!(!toolchain_binary(&a.join(".volta/bin/node"), "node"));
    // A script named `node` beside a mark.
    std::fs::create_dir_all(a.join("s/bin")).unwrap();
    common::exe::write(&a.join("s/bin/node"), "#!/bin/sh\necho fixed\n");
    std::fs::create_dir_all(a.join("s/include/node")).unwrap();
    std::fs::write(a.join("s/include/node/node_version.h"), "").unwrap();
    assert!(!toolchain_binary(&a.join("s/bin/node"), "node"));
    // A manager binary copied as `node` into its own bin, no install around it.
    std::fs::create_dir_all(a.join(".volta2/bin")).unwrap();
    common::exe::copy(&system("echo"), &a.join(".volta2/bin/node"));
    assert!(!toolchain_binary(&a.join(".volta2/bin/node"), "node"));
    // A manager binary hard-linked as `go`, no GOROOT around it.
    std::fs::create_dir_all(a.join(".manager/bin")).unwrap();
    common::exe::copy(&system("true"), &a.join(".manager/bin/manager"));
    std::fs::hard_link(a.join(".manager/bin/manager"), a.join(".manager/bin/go")).unwrap();
    assert!(!toolchain_binary(&a.join(".manager/bin/go"), "go"));
    // A node not in a bin folder, the mark at its parent's parent.
    std::fs::create_dir_all(a.join("n/x")).unwrap();
    common::exe::copy(&system("echo"), &a.join("n/x/node"));
    std::fs::create_dir_all(a.join("n/include/node")).unwrap();
    std::fs::write(a.join("n/include/node/node_version.h"), "").unwrap();
    assert!(!toolchain_binary(&a.join("n/x/node"), "node"));
    // A path that is not there.
    assert!(!toolchain_binary(&a.join("none/bin/node"), "node"));
    // Another tool laid out like node.
    std::fs::create_dir_all(a.join("p3/bin")).unwrap();
    common::exe::copy(&system("echo"), &a.join("p3/bin/python3"));
    std::fs::create_dir_all(a.join("p3/include/node")).unwrap();
    std::fs::write(a.join("p3/include/node/node_version.h"), "").unwrap();
    assert!(!toolchain_binary(&a.join("p3/bin/python3"), "python3"));
}

#[test]
fn a_lone_link_is_not_bound_and_a_linked_install_folder_is() {
    let a = layouts();
    node_install(&a.join("v"));
    // A lone link to a valid install's node, in a bin of its own.
    link(
        &a.join("v/bin/node").to_string_lossy(),
        &a.join("local/bin/node"),
    );
    assert!(!toolchain_binary(&a.join("local/bin/node"), "node"));
    // fnm's shape: the multishell folder a link to an alias, a link to the install.
    node_install(&a.join("fnm/installation"));
    link("../installation", &a.join("fnm/aliases/default"));
    link(
        &a.join("fnm/aliases/default").to_string_lossy(),
        &a.join("multishells/id"),
    );
    let found = a.join("multishells/id/bin/node");
    assert!(toolchain_binary(&found, "node"));
    // What the mount plan binds for it is the install, by its link or its own path.
    let install = a.join("fnm/installation");
    let plan = plan_mounts(&MountPlan {
        system: &[],
        programs: &[found],
        home: None,
        deny: &[],
        writable: None,
        extra: &[],
    })
    .unwrap();
    // The binds of the layouts' folder (a system file such as resolv.conf may be bound too).
    let b: Vec<_> = binds(&plan)
        .into_iter()
        .filter(|(_, s, d)| s.starts_with(&a) || d.starts_with(&a))
        .collect();
    assert!(!b.is_empty(), "nothing is bound: {plan:?}");
    for (opt, s, _) in &b {
        assert_eq!(opt, "--ro-bind", "{plan:?}");
        let real = std::fs::canonicalize(s).unwrap();
        assert!(
            real.starts_with(&install),
            "{s:?} ({real:?}) is not in the install: {plan:?}"
        );
    }
}

#[test]
fn an_install_under_node_modules_is_not_bound() {
    let a = layouts();
    // A Node.js install inside a project's dependencies.
    let nested = a.join("p/node_modules/t");
    node_install(&nested);
    let found = nested.join("bin/node");
    assert!(!toolchain_binary(&found, "node"));
    // The mount plan would give the whole dependency tree around it.
    let plan = plan_mounts(&MountPlan {
        system: &[],
        programs: std::slice::from_ref(&found),
        home: None,
        deny: &[],
        writable: None,
        extra: &[],
    })
    .unwrap();
    assert!(
        binds(&plan)
            .iter()
            .any(|(_, s, _)| *s == a.join("p/node_modules")),
        "the case does not show what the rule prevents: {plan:?}"
    );
    // A found path whose folders lead into it through a link.
    link(&nested.to_string_lossy(), &a.join("q"));
    assert!(!toolchain_binary(&a.join("q/bin/node"), "node"));
}
