//! Issue 672 (follow-up of Issue 661): the approval key step of `makiba up` tells a session of the
//! base from another socket of the base's socket folder by what it answers, not by its file name.
//! A socket counts as a session only when it answers `hello` as the pinned base. A socket that does
//! not is skipped only when a base that answered names the process serving it (`server.status`:
//! its `pid`, or a holder that is current or runs no terminal); any other socket keeps the key
//! unmade, so a real base that fails during `hello` never lets the key be made.
//!
//! The cores and the sockets that are not sessions are stand-ins on Unix sockets in the base's
//! socket folder under a temporary `XDG_RUNTIME_DIR`, served by threads of this test, so the
//! process serving each is this test's. `claude` and the base's client are stand-in scripts. Only
//! the key step's lines and the key file are asserted.
//!
//! The subject is the Unix socket (the server's peer pid, `SO_PEERCRED`), so the tests live in
//! `unix_socket` and run in CI only (Issue 945); the runtime folder is a short root
//! (`socket_len::make_short_root`, Issue 946) so that the socket paths fit `sun_path`.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

const THE_WAY: &str = "run makiba down --secretary, then makiba up";
const SIGNER: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ";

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

    /// What a stand-in core answers to `terminal.list`.
    enum Listing {
        AShell,
        Error,
    }

    /// A socket of the folder.
    enum Socket {
        /// A core answering `hello` with the pinned version, `terminal.list` and `server.status`
        /// (the `holders` given; its own `pid` is 1, never this test's).
        Core(Listing, Value),
        /// Accepts, waits, and drops the connection without reading it.
        Resets,
        /// Accepts and keeps the connection open, never answering.
        Silent,
    }

    fn serve_core(stream: UnixStream, listing: &Listing, holders: &Value) {
        let mut writer = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(r) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let reply = match (r["method"].as_str(), listing) {
                (Some("hello"), _) => {
                    json!({"jsonrpc": "2.0", "id": r["id"], "result": {"version": PINNED}})
                }
                (Some("terminal.list"), Listing::AShell) => json!({"jsonrpc": "2.0", "id": r["id"],
                    "result": {"terminals": [{"address": "t1", "name": "a shell", "labels": null,
                        "state": "running", "status": null, "turn": 0, "exit_code": null}]}}),
                (Some("terminal.list"), Listing::Error) => json!({"jsonrpc": "2.0", "id": r["id"],
                    "error": {"code": -32000, "message": "the list broke"}}),
                (Some("server.status"), _) => json!({"jsonrpc": "2.0", "id": r["id"],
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
    }

    impl Setup {
        fn new(sockets: Vec<(&str, Socket)>) -> Setup {
            let root = tempfile::tempdir().unwrap();
            let run = socket_len::make_short_root(&std::env::temp_dir()).unwrap();
            let s = Setup { root, run };
            let bin = s.path("bin");
            fs::create_dir(&bin).unwrap();
            script(&bin.join("claude"), &format!("echo '{}'", in_range()));
            script(&bin.join("hc"), "exit 0");
            fs::create_dir_all(s.run.join("herdr-core")).unwrap();
            for (name, socket) in sockets {
                let path = match socket {
                    Socket::Core(..) => socket_len::core_socket(&s.run, name).unwrap(),
                    _ => s.socket_path(name),
                };
                let listener = UnixListener::bind(path).unwrap();
                std::thread::spawn(move || {
                    let mut kept = Vec::new();
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { return };
                        match &socket {
                            Socket::Core(listing, holders) => {
                                let holders = holders.clone();
                                let listing = match listing {
                                    Listing::AShell => Listing::AShell,
                                    Listing::Error => Listing::Error,
                                };
                                std::thread::spawn(move || serve_core(stream, &listing, &holders));
                            }
                            Socket::Resets => {
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(200));
                                    drop(stream);
                                });
                            }
                            Socket::Silent => kept.push(stream),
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
    fn this_test_as_holder() -> Value {
        json!([{"pid": std::process::id(), "instance": "h1", "current": true, "terminals": 0}])
    }

    #[test]
    fn sockets_that_are_not_bases_beside_a_session_are_skipped_and_the_key_is_made() {
        let s = Setup::new(vec![
            (
                "makiba",
                Socket::Core(Listing::AShell, this_test_as_holder()),
            ),
            ("holder.a", Socket::Resets),
            ("holder.b", Socket::Silent),
        ]);
        let out = s.up();
        let said = said(&out);
        if cfg!(target_os = "linux") {
            let created = format!(
                "approval key: {} (created); its line for .github/acceptance-approvers: {SIGNER}",
                s.key().display()
            );
            assert!(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|l| l.starts_with(&created)),
                "no line {created:?}: {said}"
            );
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(s.key()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{said}");
            for x in ["holder.a", "holder.b"] {
                let start = format!(
                    "approval key: skipped {}: it did not answer hello as the base (",
                    s.socket(x)
                );
                assert!(
                    said.lines().any(|l| l.starts_with(&start)
                        && l.ends_with("belongs to the base of session makiba")),
                    "no line starting {start:?}: {said}"
                );
            }
            assert!(
                !said.contains("cannot list the terminals of session holder."),
                "{said}"
            );
        } else {
            // No peer pid can be read here: nothing vouches for a socket, so the key is not made.
            assert!(
                said.contains("approval key: not made: cannot tell whether "),
                "{said}"
            );
            assert!(!s.key().exists(), "the key was made: {said}");
        }
    }

    #[test]
    fn a_session_that_cannot_be_listed_beside_sockets_that_are_not_bases_still_blocks_the_key() {
        let s = Setup::new(vec![
            (
                "makiba",
                Socket::Core(Listing::Error, this_test_as_holder()),
            ),
            ("holder.a", Socket::Resets),
            ("holder.b", Socket::Silent),
        ]);
        let out = s.up();
        let said = said(&out);
        assert!(
            said.contains("approval key: not made: cannot list the terminals of session makiba: "),
            "{said}"
        );
        assert!(!s.key().exists(), "the key was made: {said}");
    }

    #[test]
    fn a_socket_that_is_not_a_base_and_that_no_base_names_blocks_the_key() {
        // The base names this test's process only as an older holder that still runs terminals:
        // whether its list covers them is not known, so that holder vouches for nothing.
        let older = json!([{"pid": std::process::id(), "instance": "h0", "current": false, "terminals": 2}]);
        let s = Setup::new(vec![
            ("makiba", Socket::Core(Listing::AShell, older)),
            ("holder.a", Socket::Resets),
        ]);
        let out = s.up();
        let said = said(&out);
        assert!(
            said.contains(&format!(
                "approval key: not made: cannot tell whether {} is a base: it did not answer hello \
                 as the base (",
                s.socket("holder.a")
            )),
            "{said}"
        );
        assert!(
            said.contains("and no base of this machine names its server"),
            "{said}"
        );
        assert!(said.contains(THE_WAY), "{said}");
        assert!(!s.key().exists(), "the key was made: {said}");
    }
}
