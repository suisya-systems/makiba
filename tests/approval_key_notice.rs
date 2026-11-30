//! Issue 702: the person's `makiba approval-key --make`, when it records the key in the ledger,
//! also writes one notice to the secretary in the same transaction (Issue 612,
//! `door::person_act`), naming the key's path and its line for `.github/acceptance-approvers`.
//! A refused make (inside an agent, or a key that exists) writes no notice.
//!
//! Each test runs the `makiba` binary with a cleared environment and the stand-in base
//! (`MAKIBA_BASE=stub`); `ssh-keygen` is the system's. The test makes no executable.

use makiba::spec::ErrorKind;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The allowed-signers line's head (docs/design/acceptance-approval.md section 3).
const SIGNER: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ";

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The public half of the private key at `path`: its type and base64, without the comment.
fn public_of(path: &Path) -> String {
    let out = Command::new("ssh-keygen")
        .arg("-y")
        .arg("-f")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen -y: {}", text(&out));
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A notice row: (message id, sender, kind, run_id, body, its delivery's recipient and status).
type Notice = (i64, String, String, Option<i64>, String, String, String);

struct Org {
    root: PathBuf,
}

impl Org {
    fn new() -> Org {
        Org {
            root: fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap(),
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn key(&self) -> PathBuf {
        self.path("config/makiba/approval.key")
    }

    /// `makiba approval-key --make` with a cleared environment and `extra` set.
    fn make(&self, extra: &[(&str, &str)]) -> Output {
        let mut c = Command::new(MAKIBA);
        c.args(["approval-key", "--make"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .stdin(Stdio::null());
        for (k, v) in extra {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    /// The messages to the secretary, with their delivery rows.
    fn secretary_notices(&self) -> Vec<Notice> {
        let db = self.state().join("state.db");
        if !db.exists() {
            return Vec::new();
        }
        let c = rusqlite::Connection::open(db).unwrap();
        let mut s = c
            .prepare(
                "SELECT m.id, m.sender, m.kind, m.run_id, m.body, d.recipient, d.status
                 FROM messages m JOIN event_deliveries d ON d.source_event_id = m.event_id
                 WHERE m.recipient = 'secretary' ORDER BY m.id",
            )
            .unwrap();
        s.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// The id of the one `approval_key_made` event.
    fn made_event(&self) -> i64 {
        let c = rusqlite::Connection::open(self.state().join("state.db")).unwrap();
        c.query_row(
            "SELECT id FROM events WHERE kind = 'approval_key_made'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }
}

#[test]
fn one_make_one_notice_a_refused_make_none() {
    let org = Org::new();
    let out = org.make(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let line = format!("{SIGNER}{}", public_of(&org.key()));
    let notices = org.secretary_notices();
    assert_eq!(notices.len(), 1, "{notices:?}\n{}", text(&out));
    let (_, sender, kind, run, body, recipient, status) = &notices[0];
    assert_eq!(sender, "makibad");
    assert_eq!(kind, "notice");
    assert_eq!(*run, None);
    assert_eq!(recipient, "secretary");
    assert_eq!(status, "pending");
    let path = org.key().display().to_string();
    assert!(body.contains(&path), "the notice names no key path: {body}");
    assert!(
        body.contains(&format!(".github/acceptance-approvers: {line}")),
        "the notice gives no line for .github/acceptance-approvers: {body}"
    );
    assert!(
        body.contains(&format!("event {}", org.made_event())),
        "the notice names no event: {body}"
    );

    // A make refused because a key exists writes no notice.
    let out = org.make(&[]);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{}",
        text(&out)
    );
    assert_eq!(org.secretary_notices().len(), 1, "{}", text(&out));

    // A make refused inside an agent writes no notice either.
    let org = Org::new();
    fs::create_dir_all(org.state()).unwrap();
    let out = org.make(&[("CLAUDECODE", "1")]);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{}",
        text(&out)
    );
    assert!(!org.key().exists());
    assert!(org.secretary_notices().is_empty());
}
