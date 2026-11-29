//! Issue 673: the person's `makiba approval-key --make` makes the approval key when `makiba up`'s
//! scan would not, and records the act.
//!
//! - Inside an agent or a terminal of the base (a `CLAUDE*` or base terminal variable) it is
//!   refused, as `up` is, and makes and records nothing; every role's settings deny the key and
//!   its staging folder.
//! - In the person's shell it prints what the scan says, makes the key as `up` does (mode 0600 in
//!   a 0700 folder, no `.pub`, the staging folder emptied) and records `approval_key_made` in the
//!   ledger, with what the scan said and the key's public line. A key that exists is refused.
//! - When the ledger cannot be written (a stalled `makibad`), the record goes to
//!   `approval-key.log` beside it; a stale dispatcher row with no `makibad` holding the lock is no
//!   stall.
//! - On a fresh installation (no state folder) it makes and records the key.
//!
//! Each test runs the `makiba` binary with a cleared environment and the stand-in base
//! (`MAKIBA_BASE=stub`); `ssh-keygen` is the system's. The test makes no executable.

use makiba::daemon::door::issue_key;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The allowed-signers line's head (docs/design/acceptance-approval.md section 3).
const SIGNER: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ";

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn stdout_lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(String::from)
        .collect()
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

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// An organization's folders under a temp root, for the person's `makiba` command.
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

    fn staging(&self) -> PathBuf {
        self.path("config/makiba/approval.key.new")
    }

    fn log(&self) -> PathBuf {
        self.state().join("approval-key.log")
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

    fn writer(&self) -> StateWriter {
        fs::create_dir_all(self.state()).unwrap();
        StateWriter::open(&self.state().join("state.db")).unwrap()
    }

    /// A live secretary key whose launch's settings file was written without the approval key's
    /// deny rule (a launch of a makiba from before Issue 590): `up`'s scan refuses to make the key.
    fn plant_old_secretary(&self) {
        let w = self.writer();
        fs::create_dir_all(self.state().join("settings")).unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, Some("sec-old")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (role, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ('secretary', 'sec-old', 'document', 'fake', 'the brief', ?1, 'verified')",
                [self.path("secretary").to_string_lossy()],
            )
            .unwrap();
        fs::write(
            self.state().join("settings/secretary-sec-old.json"),
            json!({"sandbox": {"filesystem": {"denyRead": ["/nothing"], "denyWrite": []}},
                   "permissions": {"deny": []}})
            .to_string(),
        )
        .unwrap();
    }

    /// The `approval_key_made` events of the ledger: (id, actor, payload). None when there is no
    /// ledger.
    fn made_events(&self) -> Vec<(i64, Option<String>, Value)> {
        let db = self.state().join("state.db");
        if !db.exists() {
            return Vec::new();
        }
        let c = rusqlite::Connection::open(db).unwrap();
        let mut s = c
            .prepare(
                "SELECT id, actor, payload_json FROM events WHERE kind = 'approval_key_made'
                 ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .map(|r| {
            let (id, actor, payload) = r.unwrap();
            (id, actor, serde_json::from_str(&payload).unwrap())
        })
        .collect()
    }

    /// The line the verb prints for the key it made, and the signer line itself.
    fn created(&self) -> (String, String) {
        let line = format!("{SIGNER}{}", public_of(&self.key()));
        (
            format!(
                "approval key: {} (created by approval-key --make); its line for \
                 .github/acceptance-approvers: {line}",
                self.key().display()
            ),
            line,
        )
    }

    /// The key is made as `make_approval` makes it: 0600 in a 0700 folder, a private key, no
    /// `.pub` beside it, nothing left in the staging folder.
    fn assert_made_privately(&self, out: &Output) {
        let key = self.key();
        assert_eq!(mode(&key), 0o600, "{}", text(out));
        assert_eq!(mode(key.parent().unwrap()), 0o700, "{}", text(out));
        let armor = ["-----BEGIN OPENSSH", " PRIVATE KEY-----"].concat();
        assert!(fs::read_to_string(&key).unwrap().starts_with(&armor));
        assert!(!self.path("config/makiba/approval.key.pub").exists());
        let staging = self.staging();
        assert!(
            !staging.exists() || fs::read_dir(&staging).unwrap().count() == 0,
            "a copy of the key is left in {}",
            staging.display()
        );
    }
}

fn has_line(out: &Output, line: &str) -> bool {
    stdout_lines(out).iter().any(|l| l == line)
}

#[test]
fn agents_are_refused() {
    for var in ["CLAUDECODE", "HC_TERMINAL_ID"] {
        let org = Org::new();
        org.plant_old_secretary();
        let out = org.make(&[(var, "t")]);
        assert_eq!(
            out.status.code(),
            Some(ErrorKind::Denied.exit_code()),
            "{var}: {}",
            text(&out)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&format!("{var} is set")),
            "{var}: {}",
            text(&out)
        );
        assert!(!org.key().exists(), "{var}: the key was made");
        assert!(
            !org.staging().exists(),
            "{var}: the staging folder was made"
        );
        assert!(org.made_events().is_empty(), "{var}: an event was recorded");
        assert!(!org.log().exists(), "{var}: a record was written beside");
    }
    for role in ["secretary", "worker", "curator"] {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/{role}/settings.json"));
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let deny = strings(&v["permissions"]["deny"]);
        for r in [
            "Read(~/.config/makiba/approval.key)",
            "Edit(~/.config/makiba/approval.key)",
            "Edit(~/.config/makiba/approval.key.new/**)",
        ] {
            assert!(
                deny.iter().any(|d| d == r),
                "{role}: permissions.deny has no {r}"
            );
        }
        for list in ["denyRead", "denyWrite"] {
            let l = strings(&v["sandbox"]["filesystem"][list]);
            for p in [
                "~/.config/makiba/approval.key",
                "~/.config/makiba/approval.key.new",
            ] {
                assert!(
                    l.iter().any(|e| e == p),
                    "{role}: sandbox.filesystem.{list} does not name {p}"
                );
            }
        }
    }
}

#[test]
fn a_refused_scan_then_make_records_it() {
    let org = Org::new();
    org.plant_old_secretary();
    let out = org.make(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    org.assert_made_privately(&out);
    let (created, public) = org.created();
    let lines = stdout_lines(&out);
    let said =
        "approval key: the scan says: not made: agents launched without its deny rule: secretary";
    let scan_at = lines.iter().position(|l| l == said);
    let created_at = lines.iter().position(|l| *l == created);
    assert!(scan_at.is_some(), "no line {said:?}: {}", text(&out));
    assert!(created_at.is_some(), "no line {created:?}: {}", text(&out));
    assert!(
        scan_at < created_at,
        "the scan is not printed first: {}",
        text(&out)
    );
    let events = org.made_events();
    assert_eq!(events.len(), 1, "{events:?}");
    let (id, actor, payload) = &events[0];
    assert_eq!(actor.as_deref(), Some("person"));
    assert_eq!(
        payload,
        &json!({"path": org.key().to_string_lossy(),
                "scan": "agents launched without its deny rule: secretary",
                "public": public})
    );
    assert!(
        has_line(
            &out,
            &format!("approval key: recorded as event {id} (approval_key_made)")
        ),
        "{}",
        text(&out)
    );
    assert!(
        !org.log().exists(),
        "a record was written beside the ledger"
    );

    // A key that exists is refused, and nothing changes.
    let before = fs::read(org.key()).unwrap();
    let out = org.make(&[]);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{}",
        text(&out)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!(
            "an approval key exists at {}",
            org.key().display()
        )),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(org.key()).unwrap(), before);
    assert_eq!(org.made_events().len(), 1);
}

#[test]
fn a_stalled_makibad_records_beside_the_ledger() {
    let org = Org::new();
    let pid = i64::from(std::process::id());
    {
        let w = org.writer();
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at)
                 VALUES (1, ?1, strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour'))
                 ON CONFLICT(id) DO UPDATE SET pid = excluded.pid,
                   started_at = excluded.started_at, heartbeat_at = excluded.heartbeat_at",
                [pid],
            )
            .unwrap();
    }
    // This test holds makibad's lock, with its own pid in the file: a makibad whose tick stopped.
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(org.state().join("makibad.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    write!(lock, "{pid}").unwrap();
    lock.flush().unwrap();

    let started = Instant::now();
    let out = org.make(&[]);
    let took = started.elapsed();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert!(
        has_line(
            &out,
            "approval key: the scan says: not made: makibad is running"
        ),
        "{}",
        text(&out)
    );
    org.assert_made_privately(&out);
    let (created, public) = org.created();
    assert!(has_line(&out, &created), "{}", text(&out));
    assert!(org.made_events().is_empty(), "recorded in the ledger");
    let log = org.log();
    assert_eq!(mode(&log), 0o600);
    let records: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    let r = &records[0];
    assert_eq!(r["kind"], json!("approval_key_made"), "{r}");
    assert_eq!(r["path"], json!(org.key().to_string_lossy()), "{r}");
    assert_eq!(r["scan"], json!("makibad is running"), "{r}");
    assert_eq!(r["public"], json!(public), "{r}");
    for f in ["at", "ledger_error"] {
        assert!(
            r[f].as_str().is_some_and(|s| !s.is_empty()),
            "{f} is not a non-empty string: {r}"
        );
    }
    let tail = format!("; recorded in {}", log.display());
    assert!(
        stdout_lines(&out).iter().any(|l| {
            l.starts_with("approval key: not recorded in the ledger: ") && l.ends_with(&tail)
        }),
        "{}",
        text(&out)
    );

    // No makibad holds the lock now; the stale dispatcher row alone is no stall.
    drop(lock);
    fs::remove_file(org.key()).unwrap();
    let out = org.make(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        has_line(&out, "approval key: the scan says: it may be made"),
        "{}",
        text(&out)
    );
    let events = org.made_events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].2["scan"], Value::Null, "{events:?}");
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn a_fresh_install_makes_and_records() {
    let org = Org::new();
    assert!(!org.state().exists() && !org.path("config").exists());
    let out = org.make(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        has_line(&out, "approval key: the scan says: it may be made"),
        "{}",
        text(&out)
    );
    org.assert_made_privately(&out);
    let (created, public) = org.created();
    assert!(has_line(&out, &created), "{}", text(&out));
    let events = org.made_events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].1.as_deref(), Some("person"));
    assert_eq!(
        events[0].2,
        json!({"path": org.key().to_string_lossy(), "scan": null, "public": public})
    );
    assert!(
        !org.log().exists(),
        "a record was written beside the ledger"
    );
}
