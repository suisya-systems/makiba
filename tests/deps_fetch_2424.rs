//! Issue 2424 (src/daemon/deps_fetch.rs): after a landing that changes a project's lock file,
//! makibad runs the project's fetch command on the host for the new main before it launches the
//! next task of that project. Workers cannot write the dependency cache, so a crate a landed pull
//! request adds is missing until it is fetched there (task r237-69 of another project stopped on
//! it until the operator ran `cargo fetch --locked` by hand).
//!
//! The pass `DepsFetch` and the launch pass `Dispatch` run here on one state database, with the
//! landings written as the PR watch (`pr_merged`) and the landing pass (`landing_scanned`) write
//! them, over a project clone made in a temporary folder. The fetch command is a stand-in script
//! the person sets with `config set deps_fetch`, which logs its arguments, its working folder and
//! the `Cargo.lock` it sees, and exits with the code of a file beside it. A stand-in `cargo` first
//! on PATH stands for the default. No network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::deps_fetch::{DepsFetch, KEY};
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

/// The stand-in fetch command: one log line per call (arguments, working folder, the lock file
/// there), a known line of output, and the exit code written in `exit` beside it (0 when none).
const STAND_IN: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s|%s|%s\n' "$*" "$(pwd)" "$(cat Cargo.lock 2>/dev/null)" >> "$dir/log"
echo "error: failed to download crate example-dep v9.9.9"
code=$(cat "$dir/exit" 2>/dev/null || echo 0)
exit "$code"
"#;

/// Set in the child process of `in_child_with_cargo`: the folder of the stand-in `cargo`.
const CHILD_ENV: &str = "MAKIBA_TEST_CARGO_CHILD_2447";

/// No test of this file writes the environment of its own process: the test that needs the
/// stand-in `cargo` first on PATH runs in a child of this test binary whose PATH is set with
/// `Command::env`. `test` is the calling test's name. In the parent it runs the test in the child,
/// checks that the child ran that one test and it passed, and returns None (the caller returns);
/// in the child it returns the folder of the stand-in (the caller runs its body).
fn in_child_with_cargo(test: &str) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(CHILD_ENV) {
        return Some(PathBuf::from(dir));
    }
    let bin = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(bin.path()).unwrap();
    common::exe::write(&dir.join("cargo"), STAND_IN);
    let mut paths = vec![dir.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env(CHILD_ENV, &dir)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && said.contains(&format!("test {test} ... ok")),
        "the child did not run {test} and pass: {said}"
    );
    None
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

/// One test's organization: a state database, its door, the person's and the secretary's keys,
/// the repositories folder, the fetch pass and the launch pass.
struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    deps: DepsFetch,
    dispatch: Dispatch,
    landings: i64,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["repos", "work", "stand-ins"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let db = root.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let deps = DepsFetch::new(root.join("repos"), root.join("work")).times(
            Duration::from_millis(100),
            Duration::from_secs(30),
            Duration::from_millis(300),
        );
        let dispatch = Dispatch::new(8).with_repos(root.join("repos"));
        let mut org = Org {
            _tmp: tmp,
            root,
            db,
            w,
            door,
            person,
            secretary,
            deps,
            dispatch,
            landings: 0,
        };
        // makibad's first pass, before any landing of these tests.
        org.deps.pass(&org.w).unwrap();
        org
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// A registered project `slug`; with `clone`, its clone in the repositories folder with one
    /// commit on main holding `Cargo.lock` (`lock v1`) and `src/lib.rs`.
    fn project(&self, slug: &str, clone: bool) {
        self.w
            .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        if !clone {
            return;
        }
        let c = self.clone_of(slug);
        std::fs::create_dir_all(c.join("src")).unwrap();
        git(&c, &["init", "-q", "-b", "main"]);
        std::fs::write(c.join("Cargo.lock"), "lock v1").unwrap();
        std::fs::write(c.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
        std::fs::write(c.join("src/lib.rs"), "// base\n").unwrap();
        git(&c, &["add", "."]);
        git(&c, &["commit", "-q", "-m", "base"]);
    }

    fn clone_of(&self, slug: &str) -> PathBuf {
        self.root.join("repos").join(slug)
    }

    /// The stand-in fetch command of `name`, set by the person for `slug`: its folder.
    fn stand_in(&self, slug: &str, name: &str) -> PathBuf {
        let dir = self.root.join("stand-ins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fetch");
        common::exe::write(&script, STAND_IN);
        self.set(&self.person, slug, script.to_str().unwrap())
            .unwrap_or_else(|e| panic!("the person's set: {e}"));
        dir
    }

    fn set(&self, key: &str, slug: &str, value: &str) -> Result<Value, String> {
        self.door
            .handle(
                Some(key),
                "config",
                json!({"action": "set", "key": KEY, "project": slug, "value": value}),
                None,
                false,
            )
            .map_err(|e| format!("{e:?}"))
    }

    /// A queued run of `slug` whose newest launch is planned, as the dispatch verb leaves it.
    fn queued(&self, slug: &str, task: &str) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: slug,
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'fake', 'b', '/w', 'planned')",
                [task, &format!("s-{task}")],
            )
            .unwrap();
    }

    /// The landed task's run and its `pr_merged` of `merge`: the event's id.
    fn merged(&mut self, slug: &str, merge: &str) -> i64 {
        self.landings += 1;
        let task = format!("{slug}-landed-{}", self.landings);
        self.w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: slug,
                status: Some("completed"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind: "pr_merged",
                actor: Some("makibad"),
                run_task_id: Some(&task),
                payload: Some(&json!({"repo": format!("o/{slug}"), "pr": self.landings,
                                      "merge_commit": merge})),
                ..Default::default()
            })
            .unwrap()
    }

    /// The landing pass's record of `landed` at `tip` from `from`.
    fn scanned(&self, landed: i64, from: &str, tip: &str) {
        let task: String = self
            .w
            .conn()
            .query_row(
                "SELECT r.task_id FROM events e JOIN runs r ON r.id = e.run_id WHERE e.id = ?1",
                [landed],
                |r| r.get(0),
            )
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind: "landing_scanned",
                actor: Some("makibad"),
                run_task_id: Some(&task),
                payload: Some(
                    &json!({"landed_event": landed, "base": "main", "base_head": tip,
                                      "from": from, "merge_commit": tip, "matched": [],
                                      "matched_count": 0, "tasks": [], "not_read": []}),
                ),
                ..Default::default()
            })
            .unwrap();
    }

    /// A commit on the clone's main changing `files`, landed and scanned: the new tip.
    fn landing(&mut self, slug: &str, files: &[(&str, &str)]) -> String {
        let c = self.clone_of(slug);
        let from = git(&c, &["rev-parse", "HEAD"]);
        for (path, text) in files {
            let dest = c.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, text).unwrap();
            git(&c, &["add", path]);
        }
        git(&c, &["commit", "-q", "-m", "landed"]);
        let tip = git(&c, &["rev-parse", "HEAD"]);
        let landed = self.merged(slug, &tip);
        self.scanned(landed, &from, &tip);
        tip
    }

    /// Passes of the fetch pass until `ok`.
    fn until(&mut self, what: &str, mut ok: impl FnMut(&Org) -> bool) {
        let end = Instant::now() + WAIT;
        while !ok(self) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            self.deps.pass(&self.w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// One launch pass: the tasks taken.
    fn launch(&self) -> Vec<String> {
        self.dispatch.pass(&self.w).unwrap()
    }

    /// The `deps_checked` records of `slug`, oldest first, with their event ids.
    fn checks(&self, slug: &str) -> Vec<(i64, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT e.id, e.payload_json FROM events e JOIN projects p ON p.id = e.project_id
                 WHERE e.kind = 'deps_checked' AND p.slug = ?1 ORDER BY e.id",
            )
            .unwrap();
        q.query_map([slug], |r| <(i64, String)>::try_from(r))
            .unwrap()
            .map(|r| {
                let (id, p) = r.unwrap();
                (id, serde_json::from_str(&p).unwrap())
            })
            .collect()
    }

    fn outcomes(&self, slug: &str) -> Vec<String> {
        self.checks(slug)
            .iter()
            .map(|(_, v)| v["outcome"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    fn taken(&self, task: &str) -> Option<i64> {
        self.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'run_taken'
                 AND json_extract(payload_json, '$.task_id') = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The entries makibad raised for `slug`: (status, question, context).
    fn entries(&self, slug: &str) -> Vec<(String, String, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT status, question, context_json FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'deps_fetch'
                   AND json_extract(context_json, '$.project') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([slug], |r| <(String, String, String)>::try_from(r))
            .unwrap()
            .map(|r| {
                let (s, qn, c) = r.unwrap();
                (s, qn, serde_json::from_str(&c).unwrap())
            })
            .collect()
    }

    /// makibad's notices to the secretary that name `slug`.
    fn told(&self, slug: &str) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                 AND recipient = 'secretary' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(slug) && b.contains("pending entry"))
            .collect()
    }
}

fn log(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// A landing that changes `Cargo.lock` runs the person's command once, in a checkout of the new
/// main, before the project's queued task is launched.
#[test]
fn a_landing_that_changes_the_lock_fetches_before_the_next_launch() {
    let mut org = Org::new();
    org.project("lockp", true);
    let fetch = org.stand_in("lockp", "lockp");
    org.queued("lockp", "lockp-next");
    let tip = org.landing("lockp", &[("Cargo.lock", "lock v2")]);
    assert!(
        org.launch().is_empty(),
        "no launch of the project before its check"
    );
    org.until("the check", |o| !o.checks("lockp").is_empty());
    let checks = org.checks("lockp");
    assert_eq!(org.outcomes("lockp"), ["fetched"], "{checks:?}");
    assert_eq!(checks[0].1["base_head"], json!(tip));
    assert_eq!(checks[0].1["locks"], json!(["Cargo.lock"]));
    let calls = log(&fetch);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].ends_with("|lock v2"),
        "the command saw the new lock file: {calls:?}"
    );
    assert!(
        !calls[0].contains(org.clone_of("lockp").to_str().unwrap()),
        "the command did not run in the clone: {calls:?}"
    );
    assert_eq!(org.launch(), ["lockp-next"]);
    assert!(org.taken("lockp-next").unwrap() > checks[0].0);
}

/// A landing that changes no lock file runs nothing, and the task is launched.
#[test]
fn a_landing_without_a_lock_change_runs_nothing() {
    let mut org = Org::new();
    org.project("srcp", true);
    let fetch = org.stand_in("srcp", "srcp");
    org.queued("srcp", "srcp-next");
    org.landing("srcp", &[("src/lib.rs", "// changed\n")]);
    org.until("the check", |o| !o.checks("srcp").is_empty());
    assert_eq!(org.outcomes("srcp"), ["none"]);
    assert!(log(&fetch).is_empty(), "nothing ran");
    assert_eq!(org.launch(), ["srcp-next"]);
}

/// A failed fetch is told to the person once, with its output, and holds the project's launches
/// (not another project's) until a fetch succeeds.
#[test]
fn a_failed_fetch_is_told_once_and_holds_launches() {
    let mut org = Org::new();
    org.project("failp", true);
    org.project("otherp", false);
    let fetch = org.stand_in("failp", "failp");
    std::fs::write(fetch.join("exit"), "1").unwrap();
    org.queued("failp", "failp-next");
    org.queued("otherp", "otherp-next");
    org.landing("failp", &[("Cargo.lock", "lock v2")]);
    org.until("the failed check", |o| !o.checks("failp").is_empty());
    assert_eq!(org.outcomes("failp"), ["failed"]);
    assert_eq!(
        org.launch(),
        ["otherp-next"],
        "only the other project's run"
    );
    let entries = org.entries("failp");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].0, "escalated");
    assert!(
        entries[0].2["output"]
            .as_str()
            .unwrap_or_default()
            .contains("failed to download crate example-dep"),
        "the entry carries the command's output: {entries:?}"
    );
    assert_eq!(org.told("failp").len(), 1, "{:?}", org.told("failp"));
    org.until("a retry", |o| o.checks("failp").len() >= 2);
    assert_eq!(org.outcomes("failp"), ["failed", "failed"]);
    assert_eq!(org.entries("failp").len(), 1, "told once");
    assert_eq!(org.told("failp").len(), 1, "told once");
    assert!(org.launch().is_empty(), "still held");
    std::fs::write(fetch.join("exit"), "0").unwrap();
    org.until("the fetch", |o| {
        o.outcomes("failp").last().map(String::as_str) == Some("fetched")
    });
    let entries = org.entries("failp");
    assert_eq!(entries[0].0, "withdrawn", "{entries:?}");
    assert_eq!(org.launch(), ["failp-next"]);
}

/// Only the person sets `deps_fetch`; with nothing set, a Rust project's command is
/// `cargo fetch --locked`.
#[test]
fn only_the_person_sets_deps_fetch_and_rust_defaults_to_cargo_fetch_locked() {
    let Some(cargo_dir) = in_child_with_cargo(
        "only_the_person_sets_deps_fetch_and_rust_defaults_to_cargo_fetch_locked",
    ) else {
        return;
    };
    let mut org = Org::new();
    org.project("defp", true);
    let refused = org.set(&org.secretary, "defp", "off");
    assert!(refused.is_err(), "the secretary's set: {refused:?}");
    let got = org
        .door
        .handle(
            Some(&org.person),
            "config",
            json!({"action": "get", "key": KEY, "project": "defp"}),
            None,
            false,
        )
        .unwrap();
    assert_eq!(got["value"], Value::Null, "{got}");
    assert_eq!(
        got["default"]["Cargo.lock"],
        json!("cargo fetch --locked"),
        "{got}"
    );
    org.queued("defp", "defp-next");
    org.landing("defp", &[("Cargo.lock", "lock default")]);
    org.until("the check", |o| !o.checks("defp").is_empty());
    assert_eq!(org.outcomes("defp"), ["fetched"]);
    let calls: Vec<String> = log(&cargo_dir)
        .into_iter()
        .filter(|l| l.ends_with("|lock default"))
        .collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].starts_with("fetch --locked|"), "{calls:?}");
    assert_eq!(org.launch(), ["defp-next"]);
}

/// After a failure, the person's `off` lifts the hold and withdraws the entry.
#[test]
fn off_lifts_a_failed_hold() {
    let mut org = Org::new();
    org.project("offp", true);
    let fetch = org.stand_in("offp", "offp");
    std::fs::write(fetch.join("exit"), "1").unwrap();
    org.queued("offp", "offp-next");
    org.landing("offp", &[("Cargo.lock", "lock v2")]);
    org.until("the failed check", |o| !o.checks("offp").is_empty());
    assert!(org.launch().is_empty());
    org.set(&org.person, "offp", "off").unwrap();
    org.until("the off record", |o| {
        o.outcomes("offp").last().map(String::as_str) == Some("off")
    });
    assert_eq!(org.entries("offp")[0].0, "withdrawn");
    assert_eq!(org.launch(), ["offp-next"]);
}

/// A landing of source alone after a failure still needs the fetch of the lock change before it.
#[test]
fn a_source_landing_after_a_failure_still_needs_the_fetch() {
    let mut org = Org::new();
    org.project("againp", true);
    let fetch = org.stand_in("againp", "againp");
    std::fs::write(fetch.join("exit"), "1").unwrap();
    org.queued("againp", "againp-next");
    org.landing("againp", &[("Cargo.lock", "lock v2")]);
    org.until("the failed check", |o| !o.checks("againp").is_empty());
    let tip = org.landing("againp", &[("src/lib.rs", "// later\n")]);
    org.until("the check of the later tip", |o| {
        o.checks("againp")
            .iter()
            .any(|(_, v)| v["base_head"] == json!(tip))
    });
    let outcomes = org.outcomes("againp");
    assert!(
        outcomes.iter().all(|o| o == "failed"),
        "never none: {outcomes:?}"
    );
    let last = org.checks("againp").pop().unwrap().1;
    assert_eq!(last["locks"], json!(["Cargo.lock"]), "{last}");
    assert!(log(&fetch).len() >= 2);
    assert_eq!(org.entries("againp").len(), 1);
    assert_eq!(org.entries("againp")[0].0, "escalated");
    assert!(org.launch().is_empty());
}

/// Two landings scanned before the check are read as one range.
#[test]
fn scans_that_pile_up_are_checked_as_one_range() {
    let mut org = Org::new();
    org.project("pilep", true);
    let fetch = org.stand_in("pilep", "pilep");
    org.queued("pilep", "pilep-next");
    org.landing("pilep", &[("Cargo.lock", "lock v2")]);
    org.landing("pilep", &[("src/lib.rs", "// later\n")]);
    assert!(org.launch().is_empty(), "held while scanned, not checked");
    org.until("the check", |o| !o.checks("pilep").is_empty());
    assert_eq!(org.outcomes("pilep"), ["fetched"]);
    assert_eq!(org.checks("pilep")[0].1["locks"], json!(["Cargo.lock"]));
    assert_eq!(log(&fetch).len(), 1);
    assert_eq!(org.launch(), ["pilep-next"]);
}

/// Each changed lock file is fetched in its own folder.
#[test]
fn a_nested_lock_is_fetched_in_its_own_folder() {
    let mut org = Org::new();
    org.project("nestp", true);
    let fetch = org.stand_in("nestp", "nestp");
    org.landing(
        "nestp",
        &[
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/Cargo.lock", "lock a"),
            ("b/Cargo.toml", "[package]\nname = \"b\"\n"),
            ("b/Cargo.lock", "lock b"),
        ],
    );
    org.until("the check", |o| !o.checks("nestp").is_empty());
    assert_eq!(org.outcomes("nestp"), ["fetched"]);
    let calls = log(&fetch);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[0].ends_with("/a|lock a"),
        "a first, in its folder: {calls:?}"
    );
    assert!(calls[1].ends_with("/b|lock b"), "then b: {calls:?}");
}

/// A landing recorded but not scanned holds the project's launches, a never-scanned project's
/// too when its clone is there (not one with no clone); it is told once after a while, and `off`
/// withdraws that entry and lifts the hold.
#[test]
fn an_unscanned_landing_holds_and_is_told_once() {
    let mut org = Org::new();
    org.project("waitp", true);
    org.project("freshp", true);
    org.project("noclonep", false);
    org.stand_in("waitp", "waitp");
    org.landing("waitp", &[("src/lib.rs", "// one\n")]);
    org.until("the first check", |o| !o.checks("waitp").is_empty());
    org.queued("waitp", "waitp-next");
    org.queued("freshp", "freshp-next");
    org.queued("noclonep", "noclonep-next");
    let merge = "0123456789abcdef0123456789abcdef01234567";
    org.merged("waitp", merge);
    org.merged("freshp", merge);
    org.merged("noclonep", merge);
    assert_eq!(
        org.launch(),
        ["noclonep-next"],
        "a project with no clone has no tip to check"
    );
    org.until("the entry", |o| !o.entries("waitp").is_empty());
    for _ in 0..10 {
        org.deps.pass(&org.w).unwrap();
        std::thread::sleep(Duration::from_millis(40));
    }
    let entries = org.entries("waitp");
    assert_eq!(entries.len(), 1, "told once: {entries:?}");
    assert!(entries[0].1.contains(&merge[..7]), "{entries:?}");
    assert_eq!(entries[0].0, "escalated");
    assert!(org.launch().is_empty());
    org.set(&org.person, "waitp", "off").unwrap();
    org.until("the entry withdrawn", |o| {
        o.entries("waitp").iter().all(|e| e.0 == "withdrawn")
    });
    assert_eq!(org.launch(), ["waitp-next"]);
    assert!(
        org.taken("freshp-next").is_none(),
        "the fresh project waits"
    );
}
