//! Issue 716 (follow-up of Issue 668): when makibad exits at once during `makiba up`, `up` says
//! the cause on its own output, not only the path of makibad.log. The person deals with the
//! secretary only, and the secretary cannot read the state folder (G1).
//!
//! The core is a stand-in on the test transport (Issue 945) whose endpoint file is at the base's
//! socket of session `makiba` under a temporary `XDG_RUNTIME_DIR` (as
//! tests/up_subscribes_and_resumes.rs places it); `up` and the makibad it starts run with
//! `MAKIBA_TEST_TRANSPORT=tcp`. It answers `hello` and
//! `terminal.list` and refuses `events.subscribe`, which ends makibad on its first subscription
//! with `makibad: cannot subscribe to the base: ...` in makibad.log. It runs no program. `claude`
//! and the base's client are stand-in scripts.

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
const REFUSAL: &str = "refused by the stand-in of issue 716";
/// The cause makibad writes when its subscription fails (src/daemon/mod.rs).
const CAUSE: &str = "makibad: cannot subscribe to the base:";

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
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        c.output().unwrap()
    }
}

#[test]
fn up_whose_makibad_cannot_subscribe_prints_the_cause() {
    let s = Setup::new();
    let out = s.up();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let ctx = || format!("up said:\n{said}\nmakibad.log:\n{}", s.log());
    assert!(!out.status.success(), "up succeeded: {}", ctx());
    let Some(at) = said.find("makibad exited at once") else {
        panic!("up did not say makibad exited at once: {}", ctx());
    };
    // The cause comes after the notice of the exit, with the core's refusal in it.
    let after = &said[at..];
    let Some(cause) = after.find(CAUSE) else {
        panic!("up did not print {CAUSE:?} after the exit: {}", ctx());
    };
    assert!(after[cause..].contains(REFUSAL), "{}", ctx());
}
