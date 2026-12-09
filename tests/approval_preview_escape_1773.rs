//! Issue 1773: the previews of `makiba range approve` and `makiba merge approve` print stored text
//! with its control characters and its bidirectional and other format marks escaped (`\u{..}`),
//! so text an agent wrote or GitHub held cannot act on the person's terminal while they read what
//! they approve. What the approval binds is the stored text: the merge text's SHA-256 (`shown`)
//! and the signed acceptance approval are those of the bytes as stored, and the range approval
//! carries the read and the mode as before.
//!
//! The real `makiba` binary runs as the person on a seeded `state.db`. The door is a stand-in on
//! the test transport (`tests/common/stand_in.rs`) at `MAKIBA_DOOR`, which takes the one request,
//! answers it as approved and hands it to the test. The approval key is made here with the system's
//! `ssh-keygen`; an Ed25519 signature is deterministic, so the signature sent is compared with
//! `makiba::cli::sign_approval` of the stored approval text.

mod common;

use common::stand_in;
use makiba::daemon::door::sha256_hex;
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// Hostile text: a clear-screen sequence (ESC and C1 CSI), a bell, a carriage return, the
/// right-to-left override, an isolate, the Arabic letter mark and a zero-width space.
const HOSTILE: &str =
    "a\u{1b}[2Jb\u{9b}31mc\u{7}d\re\u{202e}fdp.exe\u{2069}g\u{2066}h\u{61c}i\u{200b}j";

/// Each hostile character as the preview prints it.
const ESCAPED: [&str; 9] = [
    "\\u{1b}[2J",
    "\\u{9b}31m",
    "\\u{7}",
    "\\u{d}",
    "\\u{202e}",
    "\\u{2069}",
    "\\u{2066}",
    "\\u{61c}",
    "\\u{200b}",
];

/// A temporary root: the person's folders, `state.db` and the stand-in door's socket.
struct Root {
    tmp: tempfile::TempDir,
}

impl Root {
    fn new() -> Root {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["home", "state", "config", "data", "run", "xdg-state"] {
            std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        }
        Root { tmp }
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn db(&self) -> PathBuf {
        self.path().join("state").join("state.db")
    }

    fn key(&self) -> PathBuf {
        self.path().join("approval.key")
    }

    /// `makiba <args>` as the person with the stand-in door; returns its output and the request
    /// the door took (`None` when none came).
    fn run(&self, args: &[&str]) -> (Output, Option<Value>) {
        let root = self.path();
        let sock = root.join("door.sock");
        let door = stand_in::listen(&sock);
        let mut child = Command::new(MAKIBA)
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_DOOR", &sock)
            .env("MAKIBA_APPROVAL_KEY", self.key())
            .env_remove("MAKIBA_PERSON_KEY")
            .env_remove("MAKIBA_ACTOR")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .env(stand_in::ENV.0, stand_in::ENV.1)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The child ends before calling only when its preview refused; else the door answers.
        // The cap only stops a hang.
        let until = Instant::now() + Duration::from_secs(60);
        let req = loop {
            if let Some(s) = door.try_accept() {
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                let mut w = &s;
                writeln!(w, "{}", json!({"ok": true, "result": "approved"})).unwrap();
                break Some(serde_json::from_str::<Value>(&line).unwrap());
            }
            if child.try_wait().unwrap().is_some() {
                break None;
            }
            assert!(Instant::now() < until, "watchdog: makiba never ended");
            std::thread::sleep(Duration::from_millis(20));
        };
        (child.wait_with_output().unwrap(), req)
    }
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// No control character but the newline and the tab, and no bidirectional or format mark, in
/// what was printed; each hostile character is there as its escape.
fn assert_escaped(o: &Output, times: usize) {
    let out = String::from_utf8(o.stdout.clone()).unwrap();
    let raw: Vec<char> = out
        .chars()
        .filter(|c| {
            (c.is_control() && *c != '\n' && *c != '\t')
                || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
        .collect();
    assert!(raw.is_empty(), "printed raw: {raw:?}\n{}", text(o));
    for e in ESCAPED {
        assert!(
            out.matches(e).count() >= times,
            "{e} is not printed {times} times\n{}",
            text(o)
        );
    }
}

/// The range preview: the range's brief head, an Issue title and why it is left out, printed
/// escaped; the approval carries the read printed and the mode named, as before.
#[test]
fn range_approve_prints_hostile_text_escaped_and_approves_the_read_shown() {
    let r = Root::new();
    let w = StateWriter::open(&r.db()).unwrap();
    let project = w
        .ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by)
             VALUES (?1, '[7, 8]', 1, 1, ?2, 'secretary')",
            rusqlite::params![project, format!("Head {HOSTILE}")],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    let read = w
        .append_event(&NewEvent {
            kind: "range_read",
            actor: Some("makibad"),
            payload: Some(&json!({"range_id": id, "complete": true, "through": 0})),
            ..Default::default()
        })
        .unwrap();
    for (pos, issue, admitted, why) in [(0, 7, 1, None), (1, 8, 0, Some(format!("why {HOSTILE}")))]
    {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted, left_out_why)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'body', ?6, ?7)",
                rusqlite::params![
                    id,
                    read,
                    pos,
                    issue,
                    format!("Title {HOSTILE}"),
                    admitted,
                    why
                ],
            )
            .unwrap();
    }
    drop(w);

    let (o, req) = r.run(&[
        "range",
        "approve",
        &id.to_string(),
        "--mode",
        "human",
        "--yes",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    // The brief head, two titles and one reason why.
    assert_escaped(&o, 4);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("#7 Title a\\u{1b}[2Jb"), "{}", text(&o));
    let req = req.unwrap_or_else(|| panic!("no request reached the door\n{}", text(&o)));
    assert_eq!(req["verb"], json!("range"), "{req}");
    assert_eq!(req["args"]["action"], json!("approve"), "{req}");
    assert_eq!(req["args"]["id"], json!(id), "{req}");
    assert_eq!(req["args"]["read"], json!(read), "{req}");
    assert_eq!(req["args"]["approval_mode"], json!("human"), "{req}");
}

/// The landing preview: the entry's text, its warning line among it, printed escaped; the sum
/// sent is that of the stored text and the signature that of the stored approval text.
#[test]
fn merge_approve_prints_hostile_text_escaped_and_binds_the_stored_bytes() {
    let r = Root::new();
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
        .arg(r.key())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(made.status.success(), "ssh-keygen: {made:?}");
    let approval = format!("approve o/p#3 at {HOSTILE}");
    let entry = format!(
        "Merge pull request 3 of o/p ({HOSTILE})\nWarnings:\n  tests edited: {HOSTILE}\n{approval}\n"
    );
    let w = StateWriter::open(&r.db()).unwrap();
    w.conn()
        .execute(
            "INSERT INTO pending (id, kind, question, context_json, status)
             VALUES (1, 'merge', 'merge it?', ?1, 'open')",
            [json!({"text": entry, "approval": approval, "warnings": [format!("tests edited: {HOSTILE}")]})
                .to_string()],
        )
        .unwrap();
    drop(w);

    let (o, req) = r.run(&["merge", "approve", "1", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    // The title line, the warning line and the approval line.
    assert_escaped(&o, 3);
    let req = req.unwrap_or_else(|| panic!("no request reached the door\n{}", text(&o)));
    assert_eq!(req["verb"], json!("merge"), "{req}");
    assert_eq!(req["args"]["shown"], json!(sha256_hex(&entry)), "{req}");
    let signed = makiba::cli::sign_approval(&r.key(), &approval).unwrap();
    assert_eq!(req["args"]["signature"], json!(signed), "{req}");
}
