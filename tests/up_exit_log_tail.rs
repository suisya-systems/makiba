//! Issue 769 (follow-up of Issue 716): the bounds of the log tail `makiba up` prints when makibad
//! exits at once. Only the lines makibad.log gained since this start are printed, at most 5
//! non-blank ones, each cut at 500 characters with " ..." added; with nothing gained, the failure
//! text is as before (G1: the person deals with the secretary only).
//!
//! The core is a stand-in on the test transport (Issue 945) whose endpoint file is at the base's
//! socket of session `makiba` under a temporary `XDG_RUNTIME_DIR` (as
//! tests/up_exit_cause_said.rs places it); `up` and the makibad it starts run with
//! `MAKIBA_TEST_TRANSPORT=tcp`. It answers `hello` and `terminal.list` and refuses every other
//! method, which ends makibad on its first subscription with
//! `makibad: cannot subscribe to the base: ...` in makibad.log. When it receives
//! `events.subscribe` it first appends the lines a test gives it to makibad.log, so they lie
//! after this start and before makibad's own cause. `claude` and the base's client are stand-in
//! scripts.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;

/// What the stand-in answers to every method but `hello` and `terminal.list`.
const REFUSAL: &str = "refused by the stand-in of issue 769";
/// The cause makibad writes when its subscription fails (src/daemon/mod.rs).
const CAUSE: &str = "makibad: cannot subscribe to the base:";
/// What `up` says before the tail (src/up.rs).
const EXITED: &str = "makibad exited at once";
/// What `up` puts between the log's path and the tail (src/up.rs).
const TAIL: &str = "; its last lines:";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// What the stand-in appends to `log` before it answers `events.subscribe`.
struct Inject {
    log: PathBuf,
    text: String,
}

/// One connection: every request answered on one line.
fn serve(stream: TcpStream, inject: Arc<Inject>) {
    let mut writer = stream.try_clone().unwrap();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(r) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let method = r["method"].as_str().unwrap_or_default();
        if method == "events.subscribe" && !inject.text.is_empty() {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&inject.log)
                .unwrap();
            f.write_all(inject.text.as_bytes()).unwrap();
        }
        let reply = match method {
            "hello" => json!({"jsonrpc": "2.0", "id": r["id"],
                "result": {"version": PINNED, "generation": 1}}),
            "terminal.list" => json!({"jsonrpc": "2.0", "id": r["id"],
                "result": {"terminals": [], "hidden_finished": 0, "machines": []}}),
            _ => json!({"jsonrpc": "2.0", "id": r["id"],
                "error": {"code": -32601, "message": REFUSAL}}),
        };
        if writeln!(writer, "{reply}").is_err() {
            return;
        }
    }
}

fn start_core(socket: &Path, inject: Inject) {
    let listener = common::stand_in::listen(socket);
    let inject = Arc::new(inject);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let inject = Arc::clone(&inject);
            std::thread::spawn(move || serve(stream, inject));
        }
    });
}

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    /// A root whose stand-in core appends `inject` to makibad.log on `events.subscribe`.
    fn new(inject: &str) -> Setup {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        let sockets = root.path().join("run/herdr-core");
        fs::create_dir_all(&sockets).unwrap();
        let s = Setup { root };
        start_core(
            &sockets.join("makiba.sock"),
            Inject {
                log: s.log_path(),
                text: inject.to_string(),
            },
        );
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn log_path(&self) -> PathBuf {
        self.path("state/makiba/makibad.log")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    /// `makiba up --no-secretary` from a login shell of this root, on the stand-in core; its
    /// stdout and stderr together.
    fn up(&self) -> String {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_SHARE_DIR", self.path("share"))
            .env("MAKIBA_PERSON_KEY", self.path("config/person.key"))
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        let out: Output = c.output().unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success(),
            "up succeeded:\n{said}\nmakibad.log:\n{}",
            self.log()
        );
        said
    }

    /// The printed tail lines (each without its two leading spaces) after the notice of the
    /// exit in `said`.
    fn tail<'a>(&self, said: &'a str) -> Vec<&'a str> {
        let ctx = || format!("up said:\n{said}\nmakibad.log:\n{}", self.log());
        let Some(at) = said.find(EXITED) else {
            panic!("up did not say {EXITED:?}: {}", ctx());
        };
        let Some(tail) = said[at..].find(TAIL) else {
            panic!("up printed no tail after the exit: {}", ctx());
        };
        said[at + tail + TAIL.len()..]
            .lines()
            .skip(1)
            .map_while(|l| l.strip_prefix("  "))
            .collect()
    }
}

#[test]
fn lines_of_an_earlier_run_are_not_printed() {
    const EARLIER: &str = "a line of an earlier run of issue 769";
    let s = Setup::new("");
    fs::create_dir_all(s.path("state/makiba")).unwrap();
    fs::write(s.log_path(), format!("{EARLIER}\n")).unwrap();
    let said = s.up();
    let tail = s.tail(&said);
    let ctx = format!("up said:\n{said}\nmakibad.log:\n{}", s.log());
    // The earlier line is still in the log, so leaving it out is the tail's choice.
    assert!(s.log().contains(EARLIER), "{ctx}");
    assert!(tail.iter().any(|l| l.starts_with(CAUSE)), "{ctx}");
    assert!(!said.contains(EARLIER), "{ctx}");
}

#[test]
fn at_most_five_lines_are_printed_the_last_ones() {
    let marker = |n: usize| format!("tail line of issue 769 #{n}");
    let mut inject = String::new();
    for n in 1..=8 {
        inject.push_str(&format!("{}\n\n   \n", marker(n)));
    }
    let s = Setup::new(&inject);
    let said = s.up();
    let tail = s.tail(&said);
    let ctx = format!("up said:\n{said}\nmakibad.log:\n{}", s.log());
    assert_eq!(tail.len(), 5, "{ctx}");
    // The last 5 non-blank lines of the log, which ends with makibad's cause after the markers.
    let log = s.log();
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(tail, lines[lines.len() - 5..], "{ctx}");
    assert!(tail.iter().any(|l| l.starts_with(CAUSE)), "{ctx}");
    for n in 1..=4 {
        assert!(!said.contains(&marker(n)), "#{n} printed: {ctx}");
    }
    assert!(tail.contains(&marker(8).as_str()), "{ctx}");
}

#[test]
fn a_long_line_is_cut_at_500_characters() {
    // Two bytes each: a cut by bytes would keep 250 of them.
    let head = "é".repeat(500);
    let s = Setup::new(&format!("{head}{}\n", "z".repeat(100)));
    let said = s.up();
    let tail = s.tail(&said);
    let ctx = format!("up said:\n{said}\nmakibad.log:\n{}", s.log());
    let Some(line) = tail.iter().find(|l| l.starts_with('é')) else {
        panic!("the long line was not printed: {ctx}");
    };
    assert_eq!(*line, format!("{head} ..."), "{ctx}");
}

#[test]
fn an_empty_tail_leaves_the_text_as_before() {
    let s = Setup::new("");
    // Every line makibad writes is lost, so the log gains nothing since this start.
    fs::create_dir_all(s.path("state/makiba")).unwrap();
    std::os::unix::fs::symlink("/dev/null", s.log_path()).unwrap();
    let said = s.up();
    let ctx = format!("up said:\n{said}");
    let Some(at) = said.find(EXITED) else {
        panic!("up did not say {EXITED:?}: {ctx}");
    };
    assert!(!said.contains("its last lines"), "{ctx}");
    // The notice ends at the log's path, as it did before the tail was added.
    let notice = said[at..].lines().next().unwrap();
    let path = format!("; see {}", s.log_path().display());
    assert!(notice.ends_with(&path), "{ctx}");
}
