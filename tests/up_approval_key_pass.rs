//! Issue 949 (docs/design/stop-pass.md sections 5.2 and 7.2): `makiba up` reads a pass of its
//! `approval_key` entry. When the scan refuses a key that is absent, the entry carries the case a
//! pass lets past (holder `up`: the subject, the key's resolved path and the SHA-256 of a complete
//! scan snapshot). The person's pass of it lets the next `up` whose scan gives the same snapshot
//! make the key once: it claims the pass (`stop_pass_used`) before `ssh-keygen` runs, and records
//! `approval_key_made` naming the pass. A changed snapshot makes nothing and claims nothing; a
//! failure after the claim leaves the pass spent.
//!
//! Every `up` runs while this test holds `makibad.lock`, so the scan says makibad runs, and `up`
//! writes the ledger itself and starts no makibad (as tests/up_clean_withdraws.rs). The person's
//! pass goes through the real door, in process, on the same `state.db`. The base is the stand-in
//! (`MAKIBA_BASE=stub`), or stand-in cores on the test transport (as
//! tests/up_approval_key_sessions.rs) where the base's part of the snapshot is under test.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::version::PINNED;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const OTHER_ORG: &str = "/another/org";

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// A terminal as the core's `terminal.list` answers it.
fn terminal(name: &str, labels: Value) -> Value {
    json!({"address": name, "name": name, "labels": labels, "state": "running",
        "status": null, "turn": 0, "exit_code": null})
}

/// What a stand-in core answers to `terminal.list`: an error, or a live agent of another
/// organization named `first` for the first `switch` calls and `then` after them.
enum Listing {
    Error,
    Agent {
        first: &'static str,
        then: &'static str,
        switch: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
    },
}

/// An organization's folders for `makiba up`: a stand-in `claude` and base client `hc`.
struct Up {
    root: PathBuf,
    /// Whether the base is stand-in cores on the test transport rather than `MAKIBA_BASE=stub`.
    real_base: bool,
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
        Up {
            root,
            real_base: false,
        }
    }

    /// With stand-in cores, one per session, answering `hello` as the pinned base.
    fn with_sessions(sessions: Vec<(&str, Listing)>) -> Up {
        let mut up = Up::new();
        up.real_base = true;
        let sockets = up.path("run/herdr-core");
        fs::create_dir_all(&sockets).unwrap();
        for (session, listing) in sessions {
            let listener = common::stand_in::listen(&sockets.join(format!("{session}.sock")));
            let listing = Arc::new(listing);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    let listing = listing.clone();
                    std::thread::spawn(move || {
                        let mut writer = stream.try_clone().unwrap();
                        for line in BufReader::new(stream).lines() {
                            let Ok(line) = line else { return };
                            let Ok(r) = serde_json::from_str::<Value>(&line) else {
                                return;
                            };
                            let reply = match (r["method"].as_str(), &*listing) {
                                (Some("hello"), _) => json!({"jsonrpc": "2.0", "id": r["id"],
                                    "result": {"version": PINNED}}),
                                (Some("terminal.list"), Listing::Error) => {
                                    json!({"jsonrpc": "2.0", "id": r["id"],
                                        "error": {"code": -32000, "message": "the list broke"}})
                                }
                                (
                                    Some("terminal.list"),
                                    Listing::Agent {
                                        first,
                                        then,
                                        switch,
                                        calls,
                                    },
                                ) => {
                                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                                    let name = if n <= switch.load(Ordering::SeqCst) {
                                        first
                                    } else {
                                        then
                                    };
                                    let labels =
                                        json!({"makiba.role": "worker", "makiba.org": OTHER_ORG});
                                    json!({"jsonrpc": "2.0", "id": r["id"],
                                        "result": {"terminals": [terminal(name, labels)]}})
                                }
                                _ => json!({"jsonrpc": "2.0", "id": r["id"],
                                    "error": {"code": -32601, "message": "not in this stand-in"}}),
                            };
                            if writeln!(writer, "{reply}").is_err() {
                                return;
                            }
                        }
                    });
                }
            });
        }
        up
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
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
        if self.real_base {
            c.env("XDG_RUNTIME_DIR", self.path("run"))
                .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        } else {
            c.env("MAKIBA_BASE", "stub");
        }
        c.output().unwrap()
    }

    /// Take `makibad.lock` as a running `makibad` would, with no pid written.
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

    fn db(&self) -> PathBuf {
        self.state().join("state.db")
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(self.db(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// Every pending entry: (id, status, context), oldest first.
    fn entries(&self) -> Vec<(i64, String, Value)> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT id, status, context_json FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The events of `kind`: (id, payload), oldest first.
    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            Ok((
                r.get(0)?,
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The one escalated entry of `up`'s approval key step, with its `pass`.
    fn open_entry(&self, out: &Output) -> (i64, Value) {
        let open: Vec<_> = self
            .entries()
            .into_iter()
            .filter(|(_, s, c)| s == "escalated" && c["subject"] == "approval_key")
            .collect();
        assert_eq!(open.len(), 1, "{open:?}\n{}", text(out));
        let (id, _, ctx) = &open[0];
        let pass = ctx["pass"].clone();
        assert!(
            pass.is_object(),
            "the entry carries no pass: {ctx}\n{}",
            text(out)
        );
        assert_eq!(pass["holder"], "up", "{pass}");
        assert_eq!(pass["case"]["subject"], "approval_key", "{pass}");
        assert_eq!(
            pass["case"]["key"],
            json!(self.key().display().to_string()),
            "{pass}"
        );
        assert_eq!(makiba::stop_pass::check(&pass), Ok(()), "{pass}");
        let scan = pass["texts"]["scan"].as_str().unwrap().to_string();
        assert!(scan.contains("makibad: running"), "{scan}");
        assert!(
            scan.contains(&format!("key: {}", self.key().display())),
            "{scan}"
        );
        (*id, pass)
    }

    /// The person's `makiba pass` of entry `id`, as the door takes it, with the sum it shows.
    fn pass(&self, id: i64) -> Value {
        let sum = self
            .entries()
            .into_iter()
            .find(|(i, _, _)| *i == id)
            .unwrap()
            .2["pass"]["case_sum"]
            .clone();
        let w = StateWriter::open(&self.db()).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let r = door
            .handle(
                Some(&person),
                "pass",
                json!({"id": id, "shown": sum}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
        assert_eq!(r["status"], "passed", "{r}");
        r
    }
}

#[test]
fn a_pass_whose_scan_matches_makes_the_key_once() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!s.key().exists(), "{}", text(&out));
    let (id, _) = s.open_entry(&out);
    let event = s.pass(id)["event"].as_i64().unwrap();

    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(s.key().exists(), "the pass made no key: {}", text(&out));
    assert!(
        text(&out).contains(&format!("created by the person's pass {event}")),
        "{}",
        text(&out)
    );
    let used = s.events("stop_pass_used");
    assert_eq!(used.len(), 1, "{used:?}");
    assert_eq!(used[0].1["pass_event"], json!(event), "{}", used[0].1);
    assert_eq!(used[0].1["holder"], "up", "{}", used[0].1);
    assert_eq!(
        used[0].1["where"]["key"],
        json!(s.key().display().to_string()),
        "{}",
        used[0].1
    );
    let made = s.events("approval_key_made");
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].1["pass"], json!(event), "{}", made[0].1);
    // The claim came before the key was made.
    assert!(used[0].0 < made[0].0, "{used:?} {made:?}");

    // Once: another up keeps the key and claims nothing more.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.events("stop_pass_used").len(), 1, "{}", text(&out));
    assert_eq!(s.events("approval_key_made").len(), 1, "{}", text(&out));
}

#[test]
fn a_changed_scan_makes_nothing() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let (id, pass) = s.open_entry(&out);
    s.pass(id);

    // A live agent the ledger holds, launched without the key's deny rule: another snapshot.
    let c = Connection::open(s.db()).unwrap();
    c.execute(
        "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('w9', 'worker', 'k')",
        [],
    )
    .unwrap();
    drop(c);

    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        !s.key().exists(),
        "a changed scan made the key: {}",
        text(&out)
    );
    assert!(s.events("stop_pass_used").is_empty(), "{}", text(&out));
    let entries = s.entries();
    let passed = entries.iter().find(|(i, _, _)| *i == id).unwrap();
    assert_eq!(passed.1, "answered", "{entries:?}");
    let (new, again) = s.open_entry(&out);
    assert_ne!(new, id, "{entries:?}");
    assert_ne!(again["case_sum"], pass["case_sum"], "{again}");
    assert!(
        again["texts"]["scan"]
            .as_str()
            .unwrap()
            .contains("launched without its deny rule: w9"),
        "{again}"
    );
}

#[test]
fn a_failure_after_the_claim_spends_the_pass() {
    let s = Up::new();
    let _lock = s.hold_lock();
    let keygen = s.path("bin/ssh-keygen");
    common::exe::write(&keygen, "#!/bin/sh\nexit 1\n");
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let (id, _) = s.open_entry(&out);
    s.pass(id);

    // ssh-keygen fails after the claim: the pass is spent, no key, a new entry to pass.
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!s.key().exists(), "{}", text(&out));
    assert_eq!(s.events("stop_pass_used").len(), 1, "{}", text(&out));
    let (second, _) = s.open_entry(&out);
    assert_ne!(second, id);

    // ssh-keygen works again, but the spent pass makes nothing.
    fs::remove_file(&keygen).unwrap();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        !s.key().exists(),
        "a spent pass made the key: {}",
        text(&out)
    );
    assert_eq!(s.events("stop_pass_used").len(), 1, "{}", text(&out));
    assert_eq!(s.open_entry(&out).0, second);

    // The person passes the new entry: the key is made.
    s.pass(second);
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(s.key().exists(), "{}", text(&out));
    assert_eq!(s.events("stop_pass_used").len(), 2, "{}", text(&out));
}

#[test]
fn a_pass_reads_every_session_and_a_base_changed_before_the_claim_spends_nothing() {
    let switch = Arc::new(AtomicUsize::new(usize::MAX));
    let calls = Arc::new(AtomicUsize::new(0));
    let s = Up::with_sessions(vec![
        ("makiba", Listing::Error),
        (
            "other",
            Listing::Agent {
                first: "w1",
                then: "w2",
                switch: switch.clone(),
                calls: calls.clone(),
            },
        ),
    ]);
    let _lock = s.hold_lock();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!s.key().exists(), "{}", text(&out));
    let (id, _) = s.open_entry(&out);
    let scan = s.entries()[0].2["pass"]["texts"]["scan"]
        .as_str()
        .unwrap()
        .to_string();
    // The scan goes on past the session it cannot list.
    assert!(
        scan.contains("session makiba: cannot list its terminals: "),
        "{scan}"
    );
    assert!(scan.contains("session other: listed"), "{scan}");
    assert!(
        scan.contains(&format!("may read: other: w1 of organization {OTHER_ORG}")),
        "{scan}"
    );
    let per_up = calls.load(Ordering::SeqCst);
    assert_eq!(per_up, 1, "one scan lists the session once");
    s.pass(id);

    // The next up's first scan sees w1, as passed; its scan again before the claim sees w2.
    switch.store(per_up + 1, Ordering::SeqCst);
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        calls.load(Ordering::SeqCst) >= per_up + 2,
        "the base was not scanned again before the claim: {}",
        text(&out)
    );
    assert!(
        !s.key().exists(),
        "a changed base made the key: {}",
        text(&out)
    );
    assert!(s.events("stop_pass_used").is_empty(), "{}", text(&out));
    assert!(s.events("approval_key_made").is_empty(), "{}", text(&out));
}
