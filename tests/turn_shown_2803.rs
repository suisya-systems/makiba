//! Issue 2803: the screen shows which tasks wait for a place to build or test, and which hold one.
//!
//! The real makiba binary runs as `cargo` in a turn folder of the test's own, for tasks of a
//! `state.db` of the test's own; the cargo it finds is a stand-in that marks its start and stays
//! until it is told to go on. What shows is read as the screen reads it: `status_local::read`, then
//! `screen::model`. A record is there before the program says that it waits, and before the command
//! starts, so each look comes after a mark and none is tried again. No port, no socket and no real
//! build is used; `CAP` only ends a hang.

mod common;

use makiba::agents::turn::{SECONDS_ENV, Turn};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{Words, model};
use makiba::screen_sample;
use serde_json::{Value, json};
use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const CAP: Duration = Duration::from_secs(60);
/// Say at once that one waits; pass a stopped head after a minute; KILL 1 s after TERM; an hour.
const SECONDS: &str = "0,60,1,3600";
/// 2026-12-25T00:00:00Z, in milliseconds since 1970.
const THEN: i64 = 1_798_156_800_000;

const STAND_IN: &str = r#"#!/bin/sh
: > "$MARKS/$NAME.started"
while [ -d "$MARKS" ] && [ ! -e "$MARKS/$NAME.go" ] && [ ! -e "$MARKS/all.go" ]; do sleep 0.05; done
"#;

// The approved Japanese, in escapes: tools/check_language.py allows none under tests/.
const JA_WAITING: &str =
    "\u{30d3}\u{30eb}\u{30c9} / \u{30c6}\u{30b9}\u{30c8}\u{306e}\u{9806}\u{756a}\u{5f85}\u{3061}";
const JA_NOW: &str = "\u{ff08}\u{5b9f}\u{884c}\u{4e2d}: ";
const JA_MINUTES: &str = "\u{5206}";
const JA_HOLDING: &str = "\u{30d3}\u{30eb}\u{30c9} / \u{30c6}\u{30b9}\u{30c8}\u{4e2d}\u{ff08}\u{540c}\u{6642}\u{306b} 1 \u{4ef6}\u{307e}\u{3067}\u{ff09}";

/// A state folder with its `state.db`, a turn folder, the stand-in and its marks.
struct Scene {
    root: PathBuf,
    _tmp: tempfile::TempDir,
}

/// Every task here is a code task of the project `acme`, but those named `other-…` of `other`.
fn scene(places: usize, tasks: &[&str]) -> Scene {
    let tmp = common::exe::private_folder("shown-");
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "bin", "marks", "work", "managed"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.ensure_project("acme", None, None).unwrap();
    w.ensure_project("other", None, None).unwrap();
    for task in tasks {
        std::fs::create_dir_all(root.join("state/git").join(task)).unwrap();
        let other = task.starts_with("other-");
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: if other { "other" } else { "acme" },
            title: Some("A task"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, role, spawn_id, kind, agent, brief, worktree, stage)
                 SELECT id, 'worker', 'spawn-' || task_id, 'code', 'fake', 'b', '/w', 'verified'
                 FROM runs WHERE task_id = ?1",
                [task],
            )
            .unwrap();
    }
    common::exe::write(&root.join("bin/cargo"), STAND_IN);
    Turn::of(
        root.join("turn"),
        Some(MAKIBA.into()),
        root.join("managed"),
        places,
    )
    .make()
    .unwrap();
    Scene { root, _tmp: tmp }
}

impl Drop for Scene {
    /// What a failed test left waiting goes on and ends.
    fn drop(&mut self) {
        let _ = std::fs::write(self.root.join("marks/all.go"), "");
    }
}

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < CAP, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The turn program of one command.
struct Run(Child);

impl Run {
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    fn end(&mut self) {
        let mut code = None;
        until("a command ends", || {
            code = self.0.try_wait().unwrap();
            code.is_some()
        });
        assert_eq!(code.unwrap().code(), Some(0));
    }
}

impl Scene {
    fn git(&self, task: &str) -> PathBuf {
        self.root.join("state/git").join(task)
    }

    fn folder(&self, task: &str) -> PathBuf {
        let folder = self.git(task).join("makiba-turn");
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn mark(&self, task: &str, mark: &str) -> PathBuf {
        self.root.join("marks").join(format!("{task}.{mark}"))
    }

    /// A heavy command of `task`, as its worker's shell starts it, with `stderr`.
    fn start_with(&self, task: &str, stderr: Stdio) -> Run {
        let child = Command::new("/bin/bash")
            .args(["-c", ". \"$ENV_SH\"; exec cargo test"])
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("HOME", self.root.join("work"))
            .env("ENV_SH", self.root.join("turn/env.sh"))
            .env("MARKS", self.root.join("marks"))
            .env("NAME", task)
            .env("MAKIBA_RUN_GIT", self.git(task))
            .env(SECONDS_ENV, SECONDS)
            .current_dir(self.root.join("work"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        Run(child)
    }

    fn start(&self, task: &str) -> Run {
        let err = File::create(self.mark(task, "err")).unwrap();
        self.start_with(task, err.into())
    }

    fn until_started(&self, task: &str) {
        until(&format!("{task} starts"), || {
            self.mark(task, "started").exists()
        });
    }

    fn until_waiting(&self, task: &str) {
        until(&format!("{task} says that it waits"), || {
            std::fs::read_to_string(self.mark(task, "err"))
                .is_ok_and(|t| t.contains("waiting for its turn"))
        });
    }

    fn go(&self, task: &str) {
        std::fs::write(self.mark(task, "go"), "").unwrap();
    }

    /// A record as the turn program writes it, locked by this test until it is dropped.
    fn living(&self, task: &str, slot: usize, kind: &str, since: i64) -> File {
        let path = self.folder(task).join(slot.to_string());
        std::fs::write(&path, record(kind, since, 2)).unwrap();
        locked(&path)
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.root.join("state/state.db")).unwrap()
    }

    /// What `status` gives of the heavy command of `task`; the field is always there.
    fn turn(&self, task: &str) -> Value {
        let status = self.status();
        let runs = status["runs"].as_array().unwrap();
        let run = runs.iter().find(|r| r["task_id"] == task).unwrap();
        run.get("build_turn")
            .unwrap_or_else(|| panic!("no build_turn in {run}"))
            .clone()
    }

    /// The words between the reference and the kind in the detail line of `task`'s row, 200 s after
    /// its command began to wait or to run; empty when there are none.
    fn words(&self, task: &str, lang: &str) -> String {
        let status = self.status();
        let runs = status["runs"].as_array().unwrap();
        let run = runs.iter().find(|r| r["task_id"] == task).unwrap();
        let since = run["build_turn"]["since"].as_str().and_then(parse_time);
        let w = Words::new(lang);
        let m = model(&status, since.unwrap_or(THEN) + 200_000, &w);
        let rows = m["one_off"].as_array().unwrap();
        let row = rows.iter().find(|r| r["task_id"] == task).unwrap();
        let detail = row["row"]["detail"].as_str().unwrap();
        let kind = w.get("task.kind.code");
        let rest = detail.strip_prefix(task).unwrap();
        let rest = rest.strip_suffix(&format!(" \u{b7} {kind}"));
        let rest = rest.unwrap_or_else(|| panic!("the kind stays: {detail}"));
        rest.strip_prefix(" \u{b7} ").unwrap_or(rest).to_string()
    }

    fn nothing(&self, task: &str, why: &str) {
        assert_eq!(self.words(task, "en"), "", "{task}: {why}");
        assert_eq!(self.words(task, "ja"), "", "{task}: {why}");
        assert_eq!(self.turn(task), Value::Null, "{task}: {why}");
    }
}

fn record(kind: &str, since: i64, places: usize) -> String {
    let said = format!("{kind} {since} {places}");
    format!("{said:<39}\n")
}

fn locked(path: &Path) -> File {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.try_lock().unwrap();
    file
}

/// The milliseconds since 1970 of a time as `status` prints it.
fn parse_time(text: &str) -> Option<i64> {
    rusqlite::Connection::open_in_memory()
        .unwrap()
        .query_row(
            "SELECT CAST(round((julianday(?1) - 2440587.5) * 86400000.0) AS INTEGER)",
            [text],
            |r| r.get(0),
        )
        .unwrap()
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as i64
}

const HOLDING: &str = "Building or testing (at most 1 at once)";
const ALONE: &str = "Waiting for its turn to build or test, 3 min";

#[test]
fn a_holding_and_the_waiting_commands_show_in_both_languages() {
    let s = scene(1, &["parser-fix", "docs-links", "list-sort", "idle"]);
    let before = now();
    let mut a = s.start("parser-fix");
    s.until_started("parser-fix");
    let _b = s.start("docs-links");
    s.until_waiting("docs-links");
    // This one waits behind the first waiter and asks for no place yet.
    let _c = s.start("list-sort");
    s.until_waiting("list-sort");
    let after = now();

    assert_eq!(s.words("parser-fix", "en"), HOLDING);
    assert_eq!(s.words("parser-fix", "ja"), JA_HOLDING);
    for task in ["docs-links", "list-sort"] {
        assert_eq!(s.words(task, "en"), format!("{ALONE} (now: parser-fix)"));
        assert_eq!(
            s.words(task, "ja"),
            format!("{JA_WAITING} 3 {JA_MINUTES}{JA_NOW}parser-fix\u{ff09}")
        );
    }
    for (task, state) in [
        ("parser-fix", "holding"),
        ("docs-links", "waiting"),
        ("list-sort", "waiting"),
    ] {
        let turn = s.turn(task);
        let since = turn["since"].as_str().unwrap();
        assert_eq!(
            turn,
            json!({"state": state, "since": since, "places": 1}),
            "{task}"
        );
        let since = parse_time(since).unwrap();
        assert!((before..=after).contains(&since), "{task}: {since}");
    }
    s.nothing("idle", "it runs no such command");

    s.go("parser-fix");
    a.end();
    s.nothing("parser-fix", "its command ended");
}

#[test]
fn a_killed_command_does_not_show_and_the_next_one_holds_in_its_turn() {
    let s = scene(1, &["parser-fix", "docs-links", "list-sort"]);
    let mut a = s.start("parser-fix");
    s.until_started("parser-fix");
    let mut b = s.start("docs-links");
    s.until_waiting("docs-links");
    let mut c = s.start("list-sort");
    s.until_waiting("list-sort");
    let waits = format!("{ALONE} (now: parser-fix)");
    assert_eq!(s.words("list-sort", "en"), waits);

    c.kill();
    s.nothing("list-sort", "its waiting program was killed");
    assert_eq!(s.words("docs-links", "en"), waits, "the other still waits");

    // The build goes on and keeps the place, and nobody says so any more.
    a.kill();
    let left = std::fs::read_to_string(s.folder("parser-fix").join("0")).unwrap();
    assert!(left.starts_with("holding "), "what it left: {left:?}");
    s.nothing("parser-fix", "its holding program was killed");
    assert_eq!(s.words("docs-links", "en"), ALONE);
    assert_eq!(
        s.words("docs-links", "ja"),
        format!("{JA_WAITING} 3 {JA_MINUTES}")
    );

    s.go("parser-fix");
    s.until_started("docs-links");
    assert_eq!(s.words("docs-links", "en"), HOLDING, "its turn came");
    s.go("docs-links");
    b.end();
    s.nothing("docs-links", "its command ended");
}

#[test]
fn what_a_worker_leaves_in_the_folder_neither_shows_nor_stops_nor_is_written_through() {
    let s = scene(1, &["parser-fix"]);
    let folder = s.folder("parser-fix");
    // Both would show if a link were followed: they are whole and locked.
    let (linked, named) = (s.root.join("linked"), s.root.join("named"));
    let mut held = Vec::new();
    for victim in [&linked, &named] {
        std::fs::write(victim, record("holding", THEN, 7)).unwrap();
        held.push(locked(victim));
    }
    let pipe = CString::new(folder.join("0").as_os_str().as_bytes()).unwrap();
    // SAFETY: `pipe` ends with NUL and outlives the call.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    symlink(&linked, folder.join("1")).unwrap();
    std::fs::hard_link(&named, folder.join("2")).unwrap();
    std::fs::write(folder.join("3"), "holding for ever\n").unwrap();
    held.push(locked(&folder.join("3")));
    symlink(&linked, folder.join("4.claim")).unwrap();
    // Not locked: one too long, and one that is whole.
    let long = record("holding", THEN, 7).repeat(3);
    std::fs::write(folder.join("5"), long).unwrap();
    std::fs::write(folder.join("6"), record("holding", THEN, 7)).unwrap();

    let (tell, told) = channel();
    let db = s.root.join("state/state.db");
    std::thread::spawn(move || tell.send(makiba::status_local::read(&db)));
    let status = told.recv_timeout(CAP).expect("the read returns").unwrap();
    assert_eq!(status["runs"][0]["build_turn"], Value::Null, "{status}");

    let mut a = s.start("parser-fix");
    s.until_started("parser-fix");
    assert_eq!(s.words("parser-fix", "en"), HOLDING);
    let own = std::fs::read_to_string(folder.join("5")).unwrap();
    assert_eq!(own.len(), 40, "what was too long is cut: {own:?}");
    for victim in [&linked, &named] {
        let text = std::fs::read_to_string(victim).unwrap();
        assert_eq!(text, record("holding", THEN, 7), "{}", victim.display());
    }
    s.go("parser-fix");
    a.end();
    s.nothing("parser-fix", "its command ended");
}

#[test]
fn a_command_that_can_ask_for_no_place_any_more_does_not_show_as_waiting() {
    let s = scene(1, &["parser-fix", "docs-links"]);
    let _a = s.start("parser-fix");
    s.until_started("parser-fix");
    let _b = s.start("docs-links");
    s.until_waiting("docs-links");
    assert_eq!(
        s.words("docs-links", "en"),
        format!("{ALONE} (now: parser-fix)")
    );
    std::fs::remove_file(s.root.join("turn/place-1")).unwrap();
    s.until_started("docs-links");
    s.nothing("docs-links", "it runs without a place");
    assert_eq!(s.words("parser-fix", "en"), HOLDING);
}

#[test]
fn of_several_commands_of_a_task_the_holding_one_shows_then_the_oldest() {
    let s = scene(1, &["both", "twice", "late-slot"]);
    let _both = [
        s.living("both", 0, "waiting", THEN),
        s.living("both", 1, "holding", THEN + 5000),
    ];
    let _twice = [
        s.living("twice", 0, "waiting", THEN + 9000),
        s.living("twice", 1, "waiting", THEN + 1000),
    ];
    // Slot 0 is missing and slot 1 is stale.
    drop(s.living("late-slot", 1, "waiting", THEN));
    let _late = s.living("late-slot", 5, "waiting", THEN + 2000);
    for (task, state, since) in [
        ("both", "holding", "2026-12-25T00:00:05.000Z"),
        ("twice", "waiting", "2026-12-25T00:00:01.000Z"),
        ("late-slot", "waiting", "2026-12-25T00:00:02.000Z"),
    ] {
        let want = json!({"state": state, "since": since, "places": 2});
        assert_eq!(s.turn(task), want, "{task}");
    }
    assert_eq!(
        s.words("both", "en"),
        "Building or testing (at most 2 at once)"
    );
}

#[test]
fn the_holders_of_every_project_are_named_the_oldest_first() {
    let tasks = [
        "third",
        "b-first",
        "other-a-first",
        "waits",
        "other-waits",
        "a-second",
    ];
    let s = scene(1, &tasks);
    let _held = [
        s.living("third", 0, "holding", THEN + 3000),
        s.living("b-first", 0, "holding", THEN + 1000),
        s.living("other-a-first", 0, "holding", THEN),
        s.living("a-second", 0, "holding", THEN + 1000),
        s.living("waits", 0, "waiting", THEN),
        s.living("other-waits", 0, "waiting", THEN),
    ];
    for task in ["waits", "other-waits"] {
        assert_eq!(
            s.words(task, "en"),
            format!("{ALONE} (now: other-a-first, a-second, b-first, third)"),
            "{task}"
        );
    }
}

#[test]
fn a_writer_stopped_before_it_published_brings_no_old_record_back() {
    let s = scene(1, &["parser-fix", "docs-links"]);
    let folder = s.folder("parser-fix");
    std::fs::write(folder.join("0"), record("holding", THEN, 1)).unwrap();
    let _claim = locked(&folder.join("0.claim"));
    let _waits = s.living("docs-links", 0, "waiting", THEN);
    assert_eq!(s.words("docs-links", "en"), ALONE);
    s.nothing("parser-fix", "its record is not published");
}

#[test]
fn a_command_with_no_slot_left_and_nobody_to_read_its_words_still_starts() {
    let s = scene(2, &["parser-fix", "docs-links"]);
    let _a = s.start("parser-fix");
    s.until_started("parser-fix");
    assert_eq!(
        s.words("parser-fix", "en"),
        "Building or testing (at most 2 at once)"
    );
    let folder = s.folder("docs-links");
    let _claims: Vec<File> = (0..16)
        .map(|n| locked(&folder.join(format!("{n}.claim"))))
        .collect();
    let (_unread, full) = std::io::pipe().unwrap();
    let blocks = |yes: bool| {
        // SAFETY: the calls take a descriptor that is open here, and numbers.
        unsafe {
            let now = libc::fcntl(full.as_raw_fd(), libc::F_GETFL);
            let flags = match yes {
                true => now & !libc::O_NONBLOCK,
                false => now | libc::O_NONBLOCK,
            };
            assert_eq!(libc::fcntl(full.as_raw_fd(), libc::F_SETFL, flags), 0);
        }
    };
    blocks(false);
    // Down to the last byte: a pipe may refuse a large write and still take a small one.
    for size in [4096, 1] {
        while (&full).write(&vec![b'x'; size]).is_ok() {}
    }
    blocks(true);
    let mut b = s.start_with("docs-links", full.into());
    s.until_started("docs-links");
    s.nothing("docs-links", "it has no slot");
    s.go("docs-links");
    b.end();
}

#[test]
fn an_item_of_approved_work_shows_it_and_the_lists_pages_stay_good() {
    let mut status = screen_sample::status();
    let at = screen_sample::NOW_MS;
    let w = Words::new("en");
    let detail = |m: &Value, task: &str| -> String {
        let items = m["ranges"][0]["items"].as_array().unwrap();
        let item = items.iter().find(|i| i["task_id"] == task).unwrap();
        item["row"]["detail"].as_str().unwrap().to_string()
    };
    let without = model(&status, at, &w);
    let since = "2026-11-24T10:00:00.000Z";
    for run in status["runs"].as_array_mut().unwrap() {
        let state = match run["task_id"].as_str().unwrap() {
            "r1-11" => "holding",
            "r1-12" | "r1-14" | "r1-15" => "waiting",
            _ => continue,
        };
        run["build_turn"] = json!({"state": state, "since": since, "places": 2});
    }
    let (early, late) = (
        model(&status, at + 200_000, &w),
        model(&status, at + 7_200_000, &w),
    );
    // After the reference; what else the line says stays behind it.
    let with = |task: &str, words: &str| {
        let line = detail(&without, task);
        match line.split_once(" \u{b7} ") {
            Some((reference, rest)) => format!("{reference} \u{b7} {words} \u{b7} {rest}"),
            None => format!("{line} \u{b7} {words}"),
        }
    };
    let holds = "Building or testing (at most 2 at once)";
    assert_eq!(detail(&early, "r1-11"), with("r1-11", holds));
    for task in ["r1-12", "r1-14", "r1-15"] {
        for (m, age) in [(&early, "3 min"), (&late, "2 h")] {
            let words = format!("Waiting for its turn to build or test, {age} (now: r1-11)");
            assert_eq!(detail(m, task), with(task, &words), "{task}");
        }
    }
    let from = |m: &Value| m["ranges"][0]["page_from"]["items"].clone();
    assert!(from(&early).is_string());
    assert_eq!(from(&early), from(&late), "the age moves no list");
}
