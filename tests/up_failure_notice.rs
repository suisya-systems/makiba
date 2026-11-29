//! Issue 664: a failure of `makiba up`'s approval key step that needs the person reaches the
//! secretary as a notice and the person as a pending entry, written by `up` into the ledger
//! itself (here before any `makibad` starts: this test holds `makibad.lock`). The line `up`
//! prints stays, on its stream.
//!
//! - Every `up` whose key step needs the person leaves one notice to the secretary (no task,
//!   undelivered), whose body names the person's entry and holds the lines printed.
//! - The entry has no run and is `escalated` at once with its five context parts. While it is open
//!   or escalated a later failure reuses it, its lines and background become the newest `up`'s; once
//!   answered or withdrawn, the next failure opens a new one.
//! - The person's answer to the entry goes to the secretary; the secretary can withdraw it.
//! - Covered: "not made", the warnings, a staging folder that is not a folder, a key whose line
//!   cannot be printed, and a key that cannot be made. A clean `up` writes nothing.
//!
//! One test, in order: each step builds on the ledger the step before left.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const THE_WAY: &str = "run makiba down --secretary, then makiba up";

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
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

fn stderr_lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stderr)
        .lines()
        .map(String::from)
        .collect()
}

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// An organization's folders for `makiba up`: a stand-in base `hc` and a stand-in `claude`.
struct Up {
    root: PathBuf,
}

impl Up {
    fn new() -> Up {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        common::exe::write(
            &bin.join("claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        common::exe::write(&bin.join("hc"), "#!/bin/sh\nexit 0\n");
        fs::create_dir_all(root.join("state/makiba")).unwrap();
        Up { root }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn db(&self) -> PathBuf {
        self.state().join("state.db")
    }

    fn key(&self) -> PathBuf {
        self.path("config/makiba/approval.key")
    }

    fn staging(&self) -> PathBuf {
        self.path("config/makiba/approval.key.new")
    }

    fn up(&self) -> Output {
        let mut c = makibad::up(&self.root);
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
        c.output().unwrap()
    }

    /// Take `makibad.lock` as a running `makibad` would, with no pid written: `up` sees a
    /// makibad running and starts none, and sees no stall.
    fn hold_lock(&self) -> File {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.state().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        lock
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(self.db(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The notices of `makiba up` to the secretary: (id, body, event id), oldest first.
    fn notices(&self) -> Vec<(i64, String, i64)> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT id, body, event_id FROM messages
                 WHERE recipient = 'secretary' AND kind = 'notice' AND run_id IS NULL
                   AND body LIKE 'makiba up:%' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Every pending entry: (id, run_id, kind, status, context), oldest first.
    fn entries(&self) -> Vec<(i64, Option<i64>, String, String, Value)> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT id, run_id, kind, status, context_json FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                serde_json::from_str(&r.get::<_, String>(4)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn entry(&self, id: i64) -> (Option<i64>, String, String, Value) {
        let e = self
            .entries()
            .into_iter()
            .find(|e| e.0 == id)
            .unwrap_or_else(|| panic!("no pending entry {id}"));
        (e.1, e.2, e.3, e.4)
    }

    /// A live agent key of `role` whose launch's settings file has no deny rule for the key.
    fn plant_old_agent(&self, role: Role, agent_id: &str, spawn: &str) {
        fs::create_dir_all(self.state().join("settings")).unwrap();
        let w = StateWriter::open(&self.db()).unwrap();
        issue_key(&w, role, agent_id, None, Some(spawn)).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (role, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'document', 'fake', 'the brief', ?3, 'verified')",
                rusqlite::params![role.as_str(), spawn, self.path(agent_id).to_string_lossy()],
            )
            .unwrap();
        fs::write(
            self.state()
                .join(format!("settings/{}-{spawn}.json", role.as_str())),
            json!({"sandbox": {"filesystem": {"denyRead": ["/nothing"], "denyWrite": []}},
                   "permissions": {"deny": []}})
            .to_string(),
        )
        .unwrap();
    }

    fn revoke(&self, spawn: &str) {
        let w = StateWriter::open(&self.db()).unwrap();
        w.conn()
            .execute(
                "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE spawn_id = ?1",
                [spawn],
            )
            .unwrap();
    }

    /// A door on this ledger, called with a key of `role`, revoked once the call is answered:
    /// a live key of an agent with no launch is one `up` counts as able to read the approval key.
    fn call(&self, role: Role, id: &str, verb: &str, args: Value) -> Value {
        let w = StateWriter::open(&self.db()).unwrap();
        let key = issue_key(&w, role, id, None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let answer = door.handle(Some(&key), verb, args.clone(), None, true);
        drop(door);
        StateWriter::open(&self.db())
            .unwrap()
            .conn()
            .execute(
                "UPDATE agents SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE spawn_id IS NULL AND revoked_at IS NULL",
                [],
            )
            .unwrap();
        match answer {
            Ok(v) => v,
            Err(e) => panic!("{verb} {args}: {e:?}"),
        }
    }

    fn daemon_pid(&self) -> Option<i32> {
        fs::read_to_string(self.state().join("makibad.lock"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn stop_daemon(&self) {
        let Some(pid) = self.daemon_pid() else {
            return;
        };
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Up {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

/// An ed25519 key made by the system's `ssh-keygen` at `path`, with no `.pub` left beside it.
fn make_key(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen: {}", text(&out));
    let _ = fs::remove_file(format!("{}.pub", path.display()));
}

/// The one line of `lines` that starts with `head`.
fn line_starting(lines: &[String], head: &str, out: &Output) -> String {
    let found: Vec<&String> = lines.iter().filter(|l| l.starts_with(head)).collect();
    assert_eq!(found.len(), 1, "one line starting {head:?}: {}", text(out));
    found[0].clone()
}

#[test]
fn up_failures_that_need_the_person_reach_the_secretary_and_the_person() {
    let s = Up::new();
    let lock = s.hold_lock();

    // 1. No key, a makibad running: not made. The line stays; a notice and an escalated entry.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let not_made = format!("approval key: not made: makibad is running; {THE_WAY}");
    assert!(
        stdout_lines(&out).contains(&not_made),
        "no line {not_made:?}: {}",
        text(&out)
    );
    let notices = s.notices();
    assert_eq!(notices.len(), 1, "{notices:?}\n{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let e1 = entries[0].0;
    let (body, event) = (&notices[0].1, notices[0].2);
    assert!(body.contains(&not_made), "{body}");
    assert!(body.contains(&format!("pending entry {e1} ")), "{body}");
    {
        let c = s.read();
        let kind: String = c
            .query_row("SELECT kind FROM events WHERE id = ?1", [event], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kind, "message_sent");
        let (status, attempt): (String, i64) = c
            .query_row(
                "SELECT status, attempt FROM event_deliveries
                 WHERE source_event_id = ?1 AND recipient = 'secretary'",
                [event],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), attempt), ("pending", 0));
    }
    let (run, kind, status, ctx) = s.entry(e1);
    assert_eq!(run, None);
    assert_eq!(kind, "question");
    assert_eq!(status, "escalated");
    assert_eq!(ctx["by"], "makiba up", "{ctx}");
    assert_eq!(ctx["subject"], "approval_key", "{ctx}");
    assert!(
        ctx["background"].as_str().unwrap().contains(&not_made),
        "{ctx}"
    );
    for part in ["if_yes", "if_no", "recommend", "why"] {
        assert!(
            !ctx[part].as_str().unwrap_or_default().trim().is_empty(),
            "{part}: {ctx}"
        );
    }

    // 2. The same again: a second notice naming the same entry, still one entry.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let notices = s.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices[1]
            .1
            .contains(&format!("pending entry {e1} is still escalated")),
        "{}",
        notices[1].1
    );
    assert_eq!(s.entries().len(), 1);

    // 3. The person's answer closes the entry and goes to the secretary.
    s.call(
        Role::Person,
        "person",
        "answer",
        json!({"id": e1, "answer": "yes"}),
    );
    {
        let c = s.read();
        let (status, answer, by): (String, String, String) = c
            .query_row(
                "SELECT status, answer, answered_by FROM pending WHERE id = ?1",
                [e1],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (status.as_str(), answer.as_str(), by.as_str()),
            ("answered", "yes", "person")
        );
        let answers: i64 = c
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'message'
                   AND body LIKE ?1",
                [format!("Answer to pending entry {e1} %")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(answers, 1);
    }

    // 4. A key kept with nothing to warn of: no notice, no entry.
    make_key(&s.key());
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    line_starting(
        &stdout_lines(&out),
        &format!(
            "approval key: {} (kept); its line for .github/acceptance-approvers: ",
            s.key().display()
        ),
        &out,
    );
    assert_eq!(s.notices().len(), 2, "{}", text(&out));
    assert_eq!(s.entries().len(), 1);

    // 5. A warning: a notice and a new entry, the first one being answered.
    s.plant_old_agent(Role::Curator, "curator", "cur-old");
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let warning =
        format!("approval key: warning: agents launched without its deny rule: curator; {THE_WAY}");
    assert!(
        stdout_lines(&out).contains(&warning),
        "no line {warning:?}: {}",
        text(&out)
    );
    let notices = s.notices();
    assert_eq!(notices.len(), 3, "{notices:?}");
    let entries = s.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let e2 = entries[1].0;
    assert_ne!(e2, e1);
    assert!(notices[2].1.contains(&warning), "{}", notices[2].1);
    assert!(
        notices[2].1.contains(&format!("pending entry {e2} ")),
        "{}",
        notices[2].1
    );
    let (run, _, status, _) = s.entry(e2);
    assert_eq!((run, status.as_str()), (None, "escalated"));

    // 6. Another warning while that entry is escalated: the entry takes the newest lines.
    s.plant_old_agent(Role::Secretary, "secretary", "sec-old");
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let warning = line_starting(
        &stdout_lines(&out),
        "approval key: warning: agents launched without its deny rule: ",
        &out,
    );
    assert!(
        warning.contains("curator") && warning.contains("secretary"),
        "{warning}"
    );
    let notices = s.notices();
    assert_eq!(notices.len(), 4, "{notices:?}");
    assert!(
        notices[3]
            .1
            .contains(&format!("pending entry {e2} is still escalated")),
        "{}",
        notices[3].1
    );
    assert!(notices[3].1.contains(&warning), "{}", notices[3].1);
    let (_, _, _, ctx) = s.entry(e2);
    assert_eq!(
        ctx["background"],
        format!("makiba up printed: {warning}"),
        "{ctx}"
    );
    assert_eq!(s.entries().len(), 2);

    // 7. The secretary withdraws it (the person acted without answering).
    let r = s.call(
        Role::Secretary,
        "secretary",
        "pending",
        json!({"action": "withdraw", "id": e2}),
    );
    assert_eq!(r["status"], "withdrawn", "{r}");
    assert_eq!(s.entry(e2).2, "withdrawn");

    // 8. A staging folder that is not a folder (stderr): a notice and a new entry.
    s.revoke("cur-old");
    s.revoke("sec-old");
    fs::write(s.staging(), "not a folder").unwrap();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let staging = format!(
        "approval key: the staging folder {} is not a folder (a link or a file): remove it",
        s.staging().display()
    );
    assert!(
        stderr_lines(&out).contains(&staging),
        "no line {staging:?}: {}",
        text(&out)
    );
    let notices = s.notices();
    assert_eq!(notices.len(), 5, "{notices:?}\n{}", text(&out));
    let entries = s.entries();
    assert_eq!(entries.len(), 3, "{entries:?}");
    let e3 = entries[2].0;
    assert!(notices[4].1.contains(&staging), "{}", notices[4].1);
    assert!(
        notices[4].1.contains(&format!("pending entry {e3} ")),
        "{}",
        notices[4].1
    );
    fs::remove_file(s.staging()).unwrap();

    // 9. A key whose line cannot be printed (stderr): the escalated entry takes the line.
    fs::write(s.key(), "not a key\n").unwrap();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let unreadable = line_starting(
        &stderr_lines(&out),
        &format!("approval key: {} (kept); ", s.key().display()),
        &out,
    );
    assert!(!unreadable.contains("its line for"), "{unreadable}");
    let notices = s.notices();
    assert_eq!(notices.len(), 6, "{notices:?}\n{}", text(&out));
    assert!(notices[5].1.contains(&unreadable), "{}", notices[5].1);
    assert!(
        notices[5]
            .1
            .contains(&format!("pending entry {e3} is still escalated")),
        "{}",
        notices[5].1
    );
    let (_, _, _, ctx) = s.entry(e3);
    assert!(
        ctx["background"].as_str().unwrap().contains(&unreadable),
        "{ctx}"
    );

    // 10. No makibad running and a key that cannot be made (stderr): `up` goes on and starts
    // makibad; the notice was written before it.
    drop(lock);
    fs::remove_file(s.key()).unwrap();
    fs::write(s.staging(), "not a folder").unwrap();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let cannot = line_starting(
        &stderr_lines(&out),
        &format!("approval key: cannot make {}: ", s.key().display()),
        &out,
    );
    assert!(
        cannot.ends_with("makiba merge approve cannot sign an acceptance approval until it exists"),
        "{cannot}"
    );
    let notices = s.notices();
    assert_eq!(notices.len(), 7, "{notices:?}\n{}", text(&out));
    assert!(notices[6].1.contains(&cannot), "{}", notices[6].1);
    assert!(
        notices[6]
            .1
            .contains(&format!("pending entry {e3} is still escalated")),
        "{}",
        notices[6].1
    );
    assert_eq!(s.entries().len(), 3);
    s.stop_daemon();
}
