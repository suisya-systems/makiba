//! Issue 1061 (follow-up of Issue 768): `makiba up` waits for makibad to be subscribed to the
//! base for the bound `MAKIBA_UP_SUBSCRIBE_SECS` names (whole seconds from 1 to 20; otherwise
//! 20), so a test need not wait 20 s, and its failure line names that bound. With the bound at
//! 1 s, `up` says makibad is not subscribed "after 1 s" and, as for Issue 768, prints the last
//! lines makibad wrote to makibad.log since this start and none of an earlier start.
//!
//! The core is a stand-in on the test transport (Issue 945) whose endpoint file is at the base's
//! socket of session `makiba` under a temporary `XDG_RUNTIME_DIR` (as tests/up_exit_cause_said.rs
//! places it); `up` and the makibad it starts run with `MAKIBA_TEST_TRANSPORT=tcp`. It answers `hello` and
//! `terminal.list` and refuses every other method. makibad is kept alive and not subscribed by
//! the debug build's hold point `tick` (`makibad.hold-at`, src/daemon/crash.rs), which stops its
//! loop before the first receive. Before that, an `approval-key.log` that is a folder makes it
//! write one known line.
//!
//! The test reads the bound from the words, not from a clock: `up`'s own run around the wait
//! takes about 2.4 s in a debug build, too close to 20 s for a wall-clock threshold.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Output;

/// What the stand-in answers to every method but `hello` and `terminal.list`.
const REFUSAL: &str = "refused by the stand-in of issue 768";
/// The line makibad writes when approval-key.log is not a file (src/daemon/mod.rs).
const LINE: &str = "makibad: approval-key.log was not taken into the ledger:";
/// A line of an earlier start, already in makibad.log before this one.
const EARLIER: &str = "earlier start: must not be printed";
/// The seam of Issue 1061: `up`'s bound for makibad's subscription, in whole seconds.
const SUBSCRIBE_SECS_ENV: &str = "MAKIBA_UP_SUBSCRIBE_SECS";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// One connection: every request answered on one line.
fn serve(stream: TcpStream) {
    let mut writer = stream.try_clone().unwrap();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(r) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let reply = match r["method"].as_str().unwrap_or_default() {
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

fn start_core(socket: &Path) {
    let listener = common::stand_in::listen(socket);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            std::thread::spawn(move || serve(stream));
        }
    });
}

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        let sockets = root.path().join("run/herdr-core");
        fs::create_dir_all(&sockets).unwrap();
        start_core(&sockets.join("makiba.sock"));
        Setup { root }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("state/makiba/makibad.log")).unwrap_or_default()
    }

    /// `makiba up --no-secretary` from a login shell of this root, on the stand-in core.
    fn up(&self) -> Output {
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
            .env(SUBSCRIBE_SECS_ENV, "1")
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        c.output().unwrap()
    }
}

#[test]
fn up_waits_the_bound_the_seam_names_and_says_it() {
    let s = Setup::new();
    let state = s.path("state/makiba");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("makibad.log"), format!("{EARLIER}\n")).unwrap();
    fs::write(state.join("makibad.hold-at"), "tick").unwrap();
    fs::create_dir(state.join("approval-key.log")).unwrap();
    let out = s.up();
    // The held makibad goes on, meets the refused subscription and ends.
    let _ = fs::remove_file(state.join("makibad.held"));
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let ctx = || format!("up said:\n{said}\nmakibad.log:\n{}", s.log());
    assert!(!out.status.success(), "up succeeded: {}", ctx());
    let Some(at) = said.find("makibad is not subscribed to the base after 1 s;") else {
        panic!(
            "up did not say makibad is not subscribed after the 1 s bound: {}",
            ctx()
        );
    };
    let after = &said[at..];
    assert!(
        after.contains(LINE),
        "up did not print {LINE:?} after the notice: {}",
        ctx()
    );
    assert!(
        !said.contains(EARLIER),
        "up printed a line of an earlier start: {}",
        ctx()
    );
}
