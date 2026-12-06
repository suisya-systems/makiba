//! Issue 1472: the approval key step of `makiba up` says nothing of a socket that a base vouches for
//! (the base's own hold process, which listens beside its session's socket and does not answer
//! `hello`): the normal case after a `makiba down`, which read as a failure. The scan's snapshot
//! still names the skip, and a socket no base vouches for still keeps the key unmade and is named.
//!
//! The fixture is the one of tests/up_approval_key_not_sessions.rs: stand-in cores and sockets on
//! Unix sockets in the base's socket folder under a short `XDG_RUNTIME_DIR`, served by threads of
//! this test, so the process serving each is this test's; `claude` and the base's client are
//! stand-in scripts. Only the key step's lines, entry and file are asserted: what `up` does after
//! that step is not the subject.
//!
//! A socket is vouched for by its server's peer pid (`SO_PEERCRED`), so the tests live in
//! `unix_socket` and run in CI only (Issue 945).

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const OTHER_ORG: &str = "/another/org";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// The tests whose subject is the Unix socket: CI only (the nextest profile `worker` leaves them out).
mod unix_socket {
    use super::*;
    use makiba::base::socket_len;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A socket of the folder.
    #[derive(Clone)]
    enum Socket {
        /// A core answering `hello` with the pinned version, `terminal.list` (one live terminal,
        /// with the labels `labels`) and `server.status` (the `holders` given; its own `pid` is 1,
        /// never this test's).
        Core { labels: Value, holders: Value },
        /// Accepts, waits, and drops the connection without reading it.
        Resets,
    }

    fn serve_core(stream: UnixStream, labels: &Value, holders: &Value) {
        let mut writer = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(r) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let reply = match r["method"].as_str() {
                Some("hello") => {
                    json!({"jsonrpc": "2.0", "id": r["id"], "result": {"version": PINNED}})
                }
                Some("terminal.list") => json!({"jsonrpc": "2.0", "id": r["id"],
                    "result": {"terminals": [{"address": "t1", "name": "w1", "labels": labels,
                        "state": "running", "status": null, "turn": 0, "exit_code": null}]}}),
                Some("server.status") => json!({"jsonrpc": "2.0", "id": r["id"],
                    "result": {"core": {"id": "c1", "name": "c1"}, "version": PINNED, "pid": 1,
                        "uptime_ms": 1000, "holders": holders, "live": 1, "finished": 0}}),
                _ => json!({"jsonrpc": "2.0", "id": r["id"],
                    "error": {"code": -32601, "message": "not in this stand-in"}}),
            };
            if writeln!(writer, "{reply}").is_err() {
                return;
            }
        }
    }

    struct Setup {
        root: tempfile::TempDir,
        /// The runtime folder (`XDG_RUNTIME_DIR`): a short root, removed when the setup is dropped.
        run: PathBuf,
        /// The connections made to the sockets that are not cores.
        reached: Arc<AtomicUsize>,
    }

    impl Setup {
        fn new(sockets: Vec<(&str, Socket)>) -> Setup {
            let root = tempfile::tempdir().unwrap();
            let run = socket_len::make_short_root(&std::env::temp_dir()).unwrap();
            let reached = Arc::new(AtomicUsize::new(0));
            let s = Setup { root, run, reached };
            let bin = s.path("bin");
            fs::create_dir(&bin).unwrap();
            script(&bin.join("claude"), &format!("echo '{}'", in_range()));
            script(&bin.join("hc"), "exit 0");
            fs::create_dir_all(s.run.join("herdr-core")).unwrap();
            for (name, socket) in sockets {
                let path = match socket {
                    Socket::Core { .. } => socket_len::core_socket(&s.run, name).unwrap(),
                    _ => s.socket_path(name),
                };
                let listener = UnixListener::bind(path).unwrap();
                let reached = s.reached.clone();
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { return };
                        match socket.clone() {
                            Socket::Core { labels, holders } => {
                                std::thread::spawn(move || serve_core(stream, &labels, &holders));
                            }
                            Socket::Resets => {
                                reached.fetch_add(1, Ordering::SeqCst);
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(200));
                                    drop(stream);
                                });
                            }
                        }
                    }
                });
            }
            s
        }

        fn path(&self, p: &str) -> PathBuf {
            self.root.path().join(p)
        }

        fn key(&self) -> PathBuf {
            self.path("config/makiba/approval.key")
        }

        /// A socket of the folder that is not a session's: `<run>/herdr-core/<name>.sock`.
        fn socket_path(&self, name: &str) -> PathBuf {
            let path = self.run.join("herdr-core").join(format!("{name}.sock"));
            socket_len::check(&path).unwrap();
            path
        }

        fn socket(&self, name: &str) -> String {
            self.socket_path(name).display().to_string()
        }

        /// `makiba up --no-secretary` from a login shell of this root, on the real base.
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
                .env("XDG_RUNTIME_DIR", &self.run)
                .env("HC_BIN", self.path("bin/hc"))
                .env("MAKIBA_DOOR", "none")
                .env("MAKIBA_PORT", "0");
            c.output().unwrap()
        }
    }

    impl Drop for Setup {
        /// A `makibad` that an `up` started is ended here, and the short root removed.
        fn drop(&mut self) {
            let pid: Option<i32> = fs::read_to_string(self.path("state/makiba/makibad.lock"))
                .ok()
                .and_then(|s| s.trim().parse().ok());
            if let Some(pid) = pid {
                unsafe { libc::kill(pid, libc::SIGTERM) };
                let until = Instant::now() + Duration::from_secs(10);
                while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            let _ = fs::remove_dir_all(&self.run);
        }
    }

    fn said(out: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    /// The holders a core names: this test's process, current, so it vouches for it.
    #[cfg(target_os = "linux")]
    fn this_test_as_holder() -> Value {
        json!([{"pid": std::process::id(), "instance": "h1", "current": true, "terminals": 0}])
    }

    /// The hold process's socket beside the session `makiba`'s, named as the base names it.
    const HOLDER: &str = "makiba.holder.0a1b2c3d";

    /// `up` tried the hold socket in this run (its connections went past `before`) and said nothing
    /// of it.
    #[cfg(target_os = "linux")]
    fn tried_and_not_named(s: &Setup, before: usize, said: &str) {
        assert!(
            s.reached.load(Ordering::SeqCst) > before,
            "the scan did not reach the hold socket: {said}"
        );
        for x in [
            s.socket(HOLDER).as_str(),
            "approval key: skipped",
            "did not answer hello",
        ] {
            assert!(!said.contains(x), "up says {x:?}: {said}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn up_says_nothing_of_a_vouched_socket_when_the_key_is_made_or_kept() {
        let core = Socket::Core {
            labels: Value::Null,
            holders: this_test_as_holder(),
        };
        let s = Setup::new(vec![("makiba", core), (HOLDER, Socket::Resets)]);
        for how in ["created", "kept"] {
            let before = s.reached.load(Ordering::SeqCst);
            let said = said(&s.up());
            // The scan let the key be made: it took the socket as the base's own.
            let line = format!("approval key: {} ({how}); its line for", s.key().display());
            assert!(
                said.lines().any(|l| l.starts_with(&line)),
                "no line {line:?}: {said}"
            );
            assert!(s.key().exists(), "{said}");
            tried_and_not_named(&s, before, &said);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_snapshot_still_names_a_vouched_socket() {
        let core = Socket::Core {
            labels: json!({"makiba.role": "worker", "makiba.org": OTHER_ORG}),
            holders: this_test_as_holder(),
        };
        let s = Setup::new(vec![("makiba", core), (HOLDER, Socket::Resets)]);
        let said = said(&s.up());
        let refused = format!(
            "approval key: not made: agents on the base may read it: makiba: w1 of organization \
             {OTHER_ORG}"
        );
        assert!(said.contains(&refused), "no {refused:?}: {said}");
        assert!(!s.key().exists(), "the key was made: {said}");
        let c = rusqlite::Connection::open_with_flags(
            s.path("state/makiba/state.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let scan: String = c
            .query_row(
                "SELECT json_extract(context_json, '$.pass.texts.scan') FROM pending
                 WHERE json_extract(context_json, '$.subject') = 'approval_key'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("no entry with a scan: {e}: {said}"));
        let skip = format!(
            "skipped {}: its server (pid {}) belongs to the base of session makiba",
            s.socket(HOLDER),
            std::process::id()
        );
        assert!(scan.lines().any(|l| l == skip), "no {skip:?} in: {scan}");
        tried_and_not_named(&s, 0, &said);
    }

    #[test]
    fn a_socket_no_base_vouches_for_still_blocks_the_key_and_is_named() {
        // The base names this test's process only as an older holder that still runs terminals.
        let core = Socket::Core {
            labels: Value::Null,
            holders: json!([{"pid": std::process::id(), "instance": "h0", "current": false,
                "terminals": 2}]),
        };
        let s = Setup::new(vec![("makiba", core), (HOLDER, Socket::Resets)]);
        let said = said(&s.up());
        let line = format!(
            "approval key: not made: cannot tell whether {} is a base: it did not answer hello as \
             the base (",
            s.socket(HOLDER)
        );
        assert!(said.contains(&line), "no {line:?}: {said}");
        assert!(
            said.contains("and no base of this machine names its server"),
            "{said}"
        );
        assert!(!s.key().exists(), "the key was made: {said}");
    }
}
