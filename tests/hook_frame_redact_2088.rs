//! Issue 2088: the refusals the hook frame makes itself under line L-K11 (a check that panics, runs
//! past its budget, a payload that cannot be read, a command longer than the limit) show no string
//! makibad knows to be private to the person's machine, for the merge-gate hook, whose refusals are
//! redacted (Issue 2082). They pass through the same redaction, `gh_body::redact_shown` with the
//! list read from `<MAKIBA_STATE_DIR>/git-hooks`: each shown value becomes its kind's words. When
//! the list cannot be read, or its read does not end in time, the refusal stands under L-K11 and
//! shows nothing of the command. A panic prints no text of its own that could quote the command.
//!
//! A debug build's test fault (`MAKIBA_TEST_HOOK_FAULT`) makes the check panic (`panic`) or run
//! past a budget of 1 s (`overrun`). Stand-in values only: the home folder is the test's own
//! private folder, the rest are made up.

mod common;

use makiba::hooks::private_strings::{self, Kind};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// git's user.name: a double quote and a backslash, so its escaped forms are checked too.
const NAME: &str = "Standin \"Q\" Per\\son";
/// The name as a double-quoted shell word writes it (inside the quotes).
const NAME_SH: &str = "Standin \\\"Q\\\" Per\\\\son";
const EMAIL: &str = "standin.person@example.com";
const HOST: &str = "standin-host-2088";

/// The test fault's variable.
const FAULT: &str = "MAKIBA_TEST_HOOK_FAULT";

/// What a refusal shows in place of the command when the list cannot be read.
const WITHHELD: &str = "the command (withheld)";

/// The world of one test: the home folder (the private folder itself), the secretary's folder
/// (the hook's cwd), its temporary folder, and makibad's state folder with the list in its hooks
/// folder.
struct World {
    _root: tempfile::TempDir,
    home: String,
    secretary: PathBuf,
    tmp: PathBuf,
    state: PathBuf,
}

/// The hook's answer: exit code, standard error, and how long the hook took.
struct Answer {
    code: i32,
    err: String,
    took: Duration,
}

impl World {
    fn new() -> World {
        let root_dir = common::exe::private_folder("frame-redact-");
        let root = root_dir.path().to_path_buf();
        let home = root.display().to_string();
        let secretary = root.join("secretary");
        let tmp = root.join("tmp");
        let state = root.join("state");
        for d in [&secretary, &tmp] {
            std::fs::create_dir_all(d).unwrap();
        }
        let list = private_strings::derive(
            Some(Path::new(&home)),
            Some(NAME.to_string()),
            Some(EMAIL.to_string()),
            Some(HOST.to_string()),
        );
        assert_eq!(list.len(), 4, "every stand-in value is listed: {list:?}");
        private_strings::write(&state.join("git-hooks"), &list).unwrap();
        World {
            _root: root_dir,
            home,
            secretary,
            tmp,
            state,
        }
    }

    /// The list's file in makibad's hooks folder.
    fn list(&self) -> PathBuf {
        self.state.join("git-hooks").join(private_strings::FILE)
    }

    /// A command merge-gate passes, holding every known value.
    fn command(&self) -> String {
        format!("echo '{EMAIL}' '{}/x' {HOST} \"{NAME_SH}\"", self.home)
    }

    /// Every value of the list in each form a refusal could show it in: as written, as Rust's
    /// `{:?}` escapes it once and twice, and as a double-quoted shell word writes it, and that
    /// form escaped once.
    fn forms(&self) -> Vec<String> {
        let esc = |s: &str| s.escape_debug().to_string();
        let mut out = Vec::new();
        for v in [self.home.as_str(), NAME, EMAIL, HOST] {
            out.extend([v.to_string(), esc(v), esc(&esc(v))]);
        }
        out.push(NAME_SH.to_string());
        out.push(esc(NAME_SH));
        out
    }

    /// The payload of a Bash call of `command`.
    fn payload(&self, command: &str) -> Vec<u8> {
        json!({
            "tool_name": "Bash",
            "cwd": self.secretary.display().to_string(),
            "tool_input": {"command": command},
        })
        .to_string()
        .into_bytes()
    }

    /// Runs `makiba hook merge-gate` on `input` with the test fault `fault`, if any. A hook still
    /// running after `watchdog` is killed through its own handle and answered with exit -1.
    fn hook(&self, input: &[u8], fault: Option<&str>, watchdog: Duration) -> Answer {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
        cmd.args(["hook", "merge-gate"])
            .current_dir(&self.secretary)
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_SECRETARY_READS")
            .env_remove(FAULT)
            .env("TMPDIR", &self.tmp)
            .env("CLAUDE_PROJECT_DIR", &self.secretary)
            .env("MAKIBA_STATE_DIR", &self.state)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(f) = fault {
            cmd.env(FAULT, f);
        }
        let started = Instant::now();
        let mut child = cmd.spawn().expect("spawn makiba");
        // The hook may refuse before it has read everything.
        let _ = child.stdin.take().unwrap().write_all(input);
        // Standard error is read on a thread of its own, so a full pipe cannot hold the hook.
        let mut stderr = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stderr, &mut s);
            s
        });
        let code = loop {
            if let Some(status) = child.try_wait().expect("wait for makiba") {
                break status.code().unwrap_or(-1);
            }
            if started.elapsed() > watchdog {
                let _ = child.kill();
                let _ = child.wait();
                break -1;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let took = started.elapsed();
        let err = String::from_utf8_lossy(&reader.join().unwrap()).into_owned();
        Answer { code, err, took }
    }

    /// What is wrong with `a`, which must be a refusal of merge-gate under L-K11 naming its
    /// statement and showing no form of a known value anywhere on standard error; then `more`
    /// judges the refusal.
    fn not_refused(
        &self,
        what: &str,
        a: &Answer,
        more: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let err = &a.err;
        if a.code != 2 {
            return Some(format!("{what}: exit {}, not refused: {err}", a.code));
        }
        if let Some(f) = self.forms().iter().find(|f| err.contains(f.as_str())) {
            return Some(format!(
                "{what}: standard error shows a known value ({} bytes long) as {:?}-like text",
                f.len(),
                f.chars().next().unwrap_or(' ')
            ));
        }
        let entry = makiba::lines::ENTRIES
            .iter()
            .find(|e| e.id == "L-K11")
            .expect("L-K11 is an entry of src/lines.rs");
        let head = format!(
            "makiba: refused by hook merge-gate (line L-K11: {})",
            entry.statement
        );
        if !err.contains(&head) {
            return Some(format!(
                "{what}: not a refusal of merge-gate under L-K11: {err}"
            ));
        }
        more(err).map(|why| format!("{what}: {why}: {err}"))
    }
}

/// The text after `Matched:` in a refusal.
fn matched(err: &str) -> &str {
    err.split("Matched:").nth(1).unwrap_or("")
}

/// The text before `Matched:` in a refusal: the line and the reason.
fn reason(err: &str) -> &str {
    err.split("Matched:").next().unwrap_or(err)
}

/// Long enough for a check that overruns its 1 s budget and a redaction bounded at 5 s, on a slow
/// runner: a hang watchdog only.
const WATCHDOG: Duration = Duration::from_secs(15);

/// `None` when the refusal says its words are withheld and shows nothing of the command.
fn withheld(err: &str) -> Option<String> {
    let r = reason(err);
    if !r.contains("list") || !r.contains("withheld") {
        return Some("the reason does not say the list's words are withheld".into());
    }
    let shown = matched(err);
    if !shown.contains(WITHHELD) {
        return Some(format!("the matched text is not {WITHHELD:?}"));
    }
    ["echo", "bytes", "payload"]
        .iter()
        .find(|word| shown.contains(*word))
        .map(|word| format!("the matched text shows the word {word:?}"))
}

#[test]
fn a_frame_refusal_of_merge_gate_shows_no_known_value() {
    let w = World::new();
    let input = w.payload(&w.command());
    let mut wrong = Vec::new();
    // Without a fault the command passes: the refusals below are the fault's.
    let a = w.hook(&input, None, WATCHDOG);
    if a.code != 0 {
        wrong.push(format!("no fault: exit {}, refused: {}", a.code, a.err));
    }
    for (fault, says) in [
        ("panic", "the check failed"),
        ("overrun", "took longer than"),
    ] {
        let a = w.hook(&input, Some(fault), WATCHDOG);
        if let Some(why) = w.not_refused(fault, &a, |err| {
            if !reason(err).contains(says) {
                return Some(format!("the reason does not say {says:?}"));
            }
            [Kind::Home, Kind::GitName, Kind::GitEmail, Kind::Host]
                .iter()
                .map(|k| format!("<{}>", k.words()))
                .find(|marker| !matched(err).contains(marker.as_str()))
                .map(|marker| format!("the value is not shown as its kind's words {marker:?}"))
        }) {
            wrong.push(why);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_unreadable_list_withholds_a_frame_refusal() {
    let w = World::new();
    let input = w.payload(&w.command());
    let long = w.payload(&format!(
        "{}; {}",
        w.command(),
        "x".repeat(makiba::hooks::COMMAND_LIMIT)
    ));
    let mut wrong = Vec::new();
    for (how, damage) in [
        ("missing", None),
        ("not a list", Some("this is not JSON\n")),
    ] {
        match damage {
            None => std::fs::remove_file(w.list()).unwrap(),
            Some(text) => std::fs::write(w.list(), text).unwrap(),
        }
        for fault in ["panic", "overrun"] {
            let a = w.hook(&input, Some(fault), WATCHDOG);
            if let Some(why) = w.not_refused(fault, &a, withheld) {
                wrong.push(format!("list {how}: {why}"));
            }
        }
        // The frame's own refusals that need no fault: a payload that is not JSON, and a command
        // longer than the limit.
        for (what, input) in [("not JSON", &b"not json"[..]), ("too long", &long[..])] {
            let a = w.hook(input, None, WATCHDOG);
            if let Some(why) = w.not_refused(what, &a, withheld) {
                wrong.push(format!("list {how}: {why}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_stalled_list_read_withholds_a_frame_refusal_in_time() {
    let w = World::new();
    std::fs::remove_file(w.list()).unwrap();
    // A FIFO no one writes: a read of it waits for ever.
    let out = Command::new("mkfifo").arg(w.list()).output().unwrap();
    assert!(out.status.success(), "mkfifo: {out:?}");
    let a = w.hook(&w.payload(&w.command()), Some("overrun"), WATCHDOG);
    let mut wrong = Vec::new();
    if a.code == -1 {
        wrong.push(format!(
            "the hook had not answered after {:?}: {}",
            a.took, a.err
        ));
    } else if let Some(why) = w.not_refused("stalled list", &a, withheld) {
        wrong.push(why);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
