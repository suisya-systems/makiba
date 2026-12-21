//! Issue 1926 (follow-up of Issue 1919): with `XDG_RUNTIME_DIR` not set the base keeps each
//! session's socket in a folder of its own, `$XDG_STATE_HOME/herdr-core/<session>/<session>.sock`,
//! beside its holders' sockets (measured on the pinned base, 0.1.22). The approval key step of
//! `makiba up` reads the sessions there: a live agent of another organization or a session that
//! cannot be listed still keeps the key unmade, and a socket there that is not a base is skipped
//! only when a base names the process serving it, as in the runtime layout (Issues 661 and 672,
//! tests/up_approval_key_sessions.rs and tests/up_approval_key_not_sessions.rs, whose stand-ins
//! these are, placed in the state layout).
//!
//! `makiba up` runs with no `XDG_RUNTIME_DIR` (and `MAKIBA_DOOR` set, which #1919 asks for then).
//! `claude` and the base's client are stand-in scripts. Only the key step's lines and the key file
//! are asserted.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const THE_WAY: &str = "run makiba down --secretary, then makiba up";
const SIGNER: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ";
const OTHER_ORG: &str = "/another/org";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// A terminal as the core's `terminal.list` answers it.
fn terminal(name: &str, labels: Value, state: &str) -> Value {
    let exit_code = if state == "finished" {
        json!(0)
    } else {
        Value::Null
    };
    json!({"address": name, "name": name, "labels": labels, "state": state,
        "status": null, "turn": 0, "exit_code": exit_code})
}

/// What a stand-in core answers to `terminal.list`.
#[derive(Clone)]
enum Listing {
    Terminals(Vec<Value>),
    Error,
}

/// One line's answer of a stand-in core: `hello` with the pinned version, `terminal.list` with
/// `listing`, `server.status` with `holders` (its own `pid` is 1, never this test's).
fn answer(r: &Value, listing: &Listing, holders: &Value, lists: &Mutex<usize>) -> Value {
    match (r["method"].as_str(), listing) {
        (Some("hello"), _) => json!({"jsonrpc": "2.0", "id": r["id"],
            "result": {"version": PINNED}}),
        (Some("terminal.list"), Listing::Terminals(items)) => {
            *lists.lock().unwrap() += 1;
            json!({"jsonrpc": "2.0", "id": r["id"], "result": {"terminals": items}})
        }
        (Some("terminal.list"), Listing::Error) => {
            *lists.lock().unwrap() += 1;
            json!({"jsonrpc": "2.0", "id": r["id"],
                "error": {"code": -32000, "message": "the list broke"}})
        }
        (Some("server.status"), _) => json!({"jsonrpc": "2.0", "id": r["id"],
            "result": {"core": {"id": "c1", "name": "c1"}, "version": PINNED, "pid": 1,
                "uptime_ms": 1000, "holders": holders, "live": 1, "finished": 0}}),
        _ => json!({"jsonrpc": "2.0", "id": r["id"],
            "error": {"code": -32601, "message": "not in this stand-in"}}),
    }
}

/// Serve one connection of a stand-in core, line by line.
fn serve<R: std::io::Read, W: Write>(
    read: R,
    mut writer: W,
    listing: &Listing,
    holders: &Value,
    lists: &Mutex<usize>,
) {
    for line in BufReader::new(read).lines() {
        let Ok(line) = line else { return };
        let Ok(r) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        if writeln!(writer, "{}", answer(&r, listing, holders, lists)).is_err() {
            return;
        }
    }
}

/// The root of one run: `bin/` with the stand-in scripts, the person's folders, and the state
/// home `state_home`, under which the base's sockets are.
fn prepare(root: &Path) {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    script(&bin.join("claude"), &format!("echo '{}'", in_range()));
    script(&bin.join("hc"), "exit 0");
}

/// `makiba up --no-secretary` from a login shell of `root`, with no `XDG_RUNTIME_DIR` and the
/// base's state home `state_home`.
fn up(root: &Path, state_home: &Path, test_transport: bool) -> makibad::Makibad {
    let mut c = makibad::up(root);
    c.arg("--no-secretary");
    c.env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(root))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", state_home)
        .env("MAKIBA_STATE_DIR", root.join("state/makiba"))
        .env("HC_BIN", root.join("bin/hc"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0");
    if test_transport {
        c.env(common::stand_in::ENV.0, common::stand_in::ENV.1);
    }
    c
}

/// End a `makibad` that an `up` of `root` started.
fn end_makibad(root: &Path) {
    let pid: Option<i32> = fs::read_to_string(root.join("state/makiba/makibad.lock"))
        .ok()
        .and_then(|s| s.trim().parse().ok());
    if let Some(pid) = pid {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn key(root: &Path) -> PathBuf {
    root.join("config/makiba/approval.key")
}

/// The key step's line when the key was made.
fn created(root: &Path) -> String {
    format!(
        "approval key: {} (created); its line for .github/acceptance-approvers: {SIGNER}",
        key(root).display()
    )
}

/// Cores on the test transport (Issue 945), each at `<state>/herdr-core/<s>/<s>.sock`.
struct Setup {
    root: tempfile::TempDir,
    /// The number of `terminal.list` calls the stand-in cores answered.
    lists: Arc<Mutex<usize>>,
}

impl Setup {
    fn new(sessions: Vec<(&str, Listing)>) -> Setup {
        let root = tempfile::tempdir().unwrap();
        prepare(root.path());
        let lists = Arc::new(Mutex::new(0));
        for (session, listing) in sessions {
            let folder = root.path().join("state/herdr-core").join(session);
            fs::create_dir_all(&folder).unwrap();
            let listener = common::stand_in::listen(&folder.join(format!("{session}.sock")));
            let lists = lists.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    let listing = listing.clone();
                    let lists = lists.clone();
                    std::thread::spawn(move || {
                        let writer = stream.try_clone().unwrap();
                        serve(stream, writer, &listing, &json!([]), &lists);
                    });
                }
            });
        }
        Setup { root, lists }
    }

    fn up(&self) -> Output {
        let root = self.root.path();
        up(root, &root.join("state"), true).output().unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        end_makibad(self.root.path());
    }
}

#[test]
fn a_session_in_its_own_folder_of_no_agent_that_may_read_it_gets_the_key() {
    let s = Setup::new(vec![(
        "makiba",
        Listing::Terminals(vec![terminal("a shell", Value::Null, "running")]),
    )]);
    let out = s.up();
    let said = said(&out);
    let created = created(s.root.path());
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.starts_with(&created)),
        "no line {created:?}: {said}"
    );
    let mode = fs::metadata(key(s.root.path()))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "{said}");
    assert!(
        *s.lists.lock().unwrap() >= 1,
        "the session was not listed: {said}"
    );
}

#[test]
fn a_live_agent_of_another_organization_in_a_session_folder_blocks_the_key() {
    let s = Setup::new(vec![
        (
            "makiba",
            Listing::Terminals(vec![terminal("a shell", Value::Null, "running")]),
        ),
        (
            "other",
            Listing::Terminals(vec![terminal(
                "w1",
                json!({"makiba.role": "worker", "makiba.org": OTHER_ORG}),
                "running",
            )]),
        ),
    ]);
    let out = s.up();
    let said = said(&out);
    assert!(
        said.contains(&format!(
            "approval key: not made: agents on the base may read it: other: w1 of organization \
             {OTHER_ORG}; {THE_WAY}"
        )),
        "{said}"
    );
    assert!(!key(s.root.path()).exists(), "the key was made: {said}");
}

#[test]
fn a_session_in_its_own_folder_that_cannot_be_listed_blocks_the_key() {
    let s = Setup::new(vec![("makiba", Listing::Error)]);
    let out = s.up();
    let said = said(&out);
    assert!(
        said.contains("approval key: not made: cannot list the terminals of session makiba: "),
        "{said}"
    );
    assert!(!key(s.root.path()).exists(), "the key was made: {said}");
}

/// The tests whose subject is the Unix socket (the server's peer pid): CI only (the nextest
/// profile `worker` leaves them out). The state home is a short root (`socket_len`, Issue 946)
/// so that the socket paths fit `sun_path`.
mod unix_socket {
    use super::*;
    use makiba::base::socket_len;
    use std::os::unix::net::UnixListener;

    /// A socket of a session's folder.
    enum Socket {
        /// A core with this listing and these holders.
        Core(Listing, Value),
        /// Accepts, waits, and drops the connection without reading it.
        Resets,
        /// Accepts and keeps the connection open, never answering.
        Silent,
    }

    struct Setup {
        root: tempfile::TempDir,
        /// The state home: a short root, removed when the setup is dropped.
        state: PathBuf,
    }

    impl Setup {
        /// Sockets `<state>/herdr-core/<folder>/<name>.sock`.
        fn new(sockets: Vec<(&str, &str, Socket)>) -> Setup {
            let root = tempfile::tempdir().unwrap();
            prepare(root.path());
            let state = socket_len::make_short_root(&std::env::temp_dir()).unwrap();
            let s = Setup { root, state };
            for (folder, name, socket) in sockets {
                let path = s.socket_path(folder, name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let listener = UnixListener::bind(&path).unwrap();
                std::thread::spawn(move || {
                    let mut kept = Vec::new();
                    let lists = Arc::new(Mutex::new(0));
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { return };
                        match &socket {
                            Socket::Core(listing, holders) => {
                                let (listing, holders) = (listing.clone(), holders.clone());
                                let lists = lists.clone();
                                std::thread::spawn(move || {
                                    let writer = stream.try_clone().unwrap();
                                    serve(stream, writer, &listing, &holders, &lists);
                                });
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

        fn socket_path(&self, folder: &str, name: &str) -> PathBuf {
            let path = self
                .state
                .join("herdr-core")
                .join(folder)
                .join(format!("{name}.sock"));
            socket_len::check(&path).unwrap();
            path
        }

        fn up(&self) -> Output {
            up(self.root.path(), &self.state, false).output().unwrap()
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            end_makibad(self.root.path());
            let _ = fs::remove_dir_all(&self.state);
        }
    }

    /// The holders a core names: this test's process, current, so it vouches for it.
    fn this_test_as_holder() -> Value {
        json!([{"pid": std::process::id(), "instance": "h1", "current": true, "terminals": 0}])
    }

    fn a_shell() -> Listing {
        Listing::Terminals(vec![terminal("a shell", Value::Null, "running")])
    }

    #[test]
    fn holders_beside_a_session_in_its_folder_are_skipped_and_the_key_is_made() {
        let s = Setup::new(vec![
            (
                "makiba",
                "makiba",
                Socket::Core(a_shell(), this_test_as_holder()),
            ),
            ("makiba", "makiba.holder.a", Socket::Resets),
            ("makiba", "makiba.holder.b", Socket::Silent),
        ]);
        let out = s.up();
        let said = said(&out);
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            let created = created(s.root.path());
            assert!(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|l| l.starts_with(&created)),
                "no line {created:?}: {said}"
            );
            for x in ["makiba.holder.a", "makiba.holder.b"] {
                let socket = s.socket_path("makiba", x).display().to_string();
                assert!(!said.contains(&socket), "up names {socket}: {said}");
            }
        } else {
            // No peer pid can be read here: nothing vouches for a socket, so the key is not made.
            assert!(
                said.contains("approval key: not made: cannot tell whether "),
                "{said}"
            );
            assert!(!key(s.root.path()).exists(), "the key was made: {said}");
        }
    }

    #[test]
    fn a_holder_in_a_session_folder_that_no_base_names_blocks_the_key() {
        // The base names this test's process only as an older holder that still runs terminals:
        // whether its list covers them is not known, so that holder vouches for nothing.
        let older = json!([{"pid": std::process::id(), "instance": "h0", "current": false, "terminals": 2}]);
        let s = Setup::new(vec![
            ("makiba", "makiba", Socket::Core(a_shell(), older)),
            ("makiba", "makiba.holder.a", Socket::Resets),
        ]);
        let out = s.up();
        let said = said(&out);
        assert!(
            said.contains(&format!(
                "approval key: not made: cannot tell whether {} is a base: it did not answer \
                 hello as the base (",
                s.socket_path("makiba", "makiba.holder.a").display()
            )),
            "{said}"
        );
        assert!(said.contains(THE_WAY), "{said}");
        assert!(!key(s.root.path()).exists(), "the key was made: {said}");
    }
}
