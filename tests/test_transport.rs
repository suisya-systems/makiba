//! Issue 944 (docs/design/test-transports.md, B1): the test transport. With
//! `MAKIBA_TEST_TRANSPORT=tcp` (or `transport::allow_test_endpoints()` in process) the place of a
//! socket may hold an endpoint file naming a loopback port, and every connection to the base or the
//! door reaches that port; without it, nothing reads the file. No case opens a Unix socket for a
//! stand-in, so the file runs in a sandbox that refuses `socket(AF_UNIX)`; where a command falls
//! back to a Unix connect to a regular file, only its failure is asserted, not its error kind.

mod common;

use common::makibad;
use makiba::transport::{self, DEADLINE, Listener, Stream};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// A hang watchdog for a daemon's start or stop, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(60);
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const OTHER_TOKEN: &str = "fedcba9876543210fedcba9876543210";

/// Write an endpoint line at `path` with `mode`, replacing what is there.
fn write_endpoint(path: &Path, addr: &str, token: &str, mode: u32) {
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode) // not an executable: an endpoint file of mode 0600 or 0644
        .open(path)
        .unwrap();
    // not an executable: an endpoint file of mode 0600 or 0644
    f.set_permissions(std::fs::Permissions::from_mode(mode))
        .unwrap();
    writeln!(f, "makiba-test-endpoint tcp {addr} {token}").unwrap();
}

/// The port an endpoint file at `path` names, read as text.
fn named_addr(path: &Path) -> Option<SocketAddr> {
    let text = std::fs::read_to_string(path).ok()?;
    text.split(' ').nth(2)?.parse().ok()
}

/// The token an endpoint file at `path` names, read as text.
fn named_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.trim_end().split(' ').nth(3)?.to_string())
}

/// A stand-in core served through the transport: it counts the connections it is handed and the
/// `hello` and `events.subscribe` requests it reads, answers `hello` with `version` and a
/// subscription with an empty snapshot (keeping that connection open), and anything else with an
/// empty list.
struct Core {
    connections: Arc<AtomicUsize>,
    hellos: Arc<AtomicUsize>,
    subscribes: Arc<AtomicUsize>,
    addr: SocketAddr,
}

fn serve_core(listener: Listener, version: &'static str) -> Core {
    let connections = Arc::new(AtomicUsize::new(0));
    let hellos = Arc::new(AtomicUsize::new(0));
    let subscribes = Arc::new(AtomicUsize::new(0));
    let addr = listener.local_addr();
    let (c, h, sub) = (connections.clone(), hellos.clone(), subscribes.clone());
    std::thread::spawn(move || {
        listener.serve(move |s: Stream| {
            c.fetch_add(1, Ordering::SeqCst);
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            let result = match request["method"].as_str() {
                Some("hello") => {
                    h.fetch_add(1, Ordering::SeqCst);
                    json!({
                        "generation": 1,
                        "core": {"name": "herdr-core", "version": version},
                        "methods": [],
                        "features": [],
                    })
                }
                Some("events.subscribe") => {
                    sub.fetch_add(1, Ordering::SeqCst);
                    json!({"seq": 0, "terminals": []})
                }
                _ => json!({"terminals": []}),
            };
            let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            let mut w = &s;
            let _ = writeln!(w, "{reply}");
            if request["method"] == "events.subscribe" {
                // Held open, as a core's stream is, until the subscriber goes.
                let _ = s.set_read_timeout(None);
                let mut rest = Vec::new();
                let _ = (&s).read_to_end(&mut rest);
            }
        });
    });
    Core {
        connections,
        hellos,
        subscribes,
        addr,
    }
}

/// Serve `listener` with a handler that drops every connection (the probe is answered by the
/// transport before any handler).
fn serve_nothing(listener: Listener) {
    std::thread::spawn(move || listener.serve(|_| {}));
}

/// What a plain listener does with a connection.
type Act = fn(&mut std::net::TcpStream);

/// A plain TCP listener (not the transport's) that does `act` with every connection, in a thread
/// of its own, keeping the connection open until the test process ends.
fn plain_listener(act: Act) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        for s in l.incoming().flatten() {
            let mut s = s;
            act(&mut s);
            kept.push(s);
        }
    });
    addr
}

fn folders(root: &Path) {
    for d in [
        "home",
        "state",
        "state2",
        "config",
        "data",
        "run",
        "xdg-state",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
}

/// The environment of a binary run in `root`, with `state` as its state folder. No case calls the
/// agents' door, so makibad's port is the system's choice at its own bind (Issue 1174).
fn env(c: &mut Command, root: &Path, state: &str) {
    c.env("HOME", root.join("home"))
        .env("MAKIBA_STATE_DIR", root.join(state))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_PERSON_KEY", root.join("config/person.key"))
        .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
        .env_remove(transport::ENV)
        .env_remove("MAKIBA_BASE")
        .env_remove("MAKIBA_BASE_SESSION")
        .env_remove("MAKIBA_DOOR");
}

/// A `makibad` killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `makiba daemon` in `root` on the state folder `state`, its door at `door` over the test
/// transport, on the stand-in base.
fn door_daemon(root: &Path, state: &str, door: &Path) -> makibad::Makibad {
    let mut c = makibad::daemon(root);
    c.with(|c| env(c, root, state));
    c.env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", door)
        .env(transport::ENV, "tcp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(stderr_of(root, state)).unwrap());
    c
}

/// Where `door_daemon` writes the standard error of a makibad on the state folder `state`.
fn stderr_of(root: &Path, state: &str) -> PathBuf {
    root.join(format!("{state}.stderr"))
}

/// Until the endpoint at `door` answers the probe as its own (the mark of a door that serves).
fn wait_live(door: &Path, child: &mut Child) {
    // The test process reads the endpoint itself.
    transport::allow_test_endpoints();
    let until = Instant::now() + WATCHDOG;
    loop {
        if let Some(e) = transport::read_endpoint(door)
            && transport::probe(&e) == transport::Probe::Live
        {
            return;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) before its door served");
        }
        assert!(Instant::now() < until, "watchdog: the door never served");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let until = Instant::now() + WATCHDOG;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st;
        }
        assert!(Instant::now() < until, "watchdog: makibad did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn output_text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// `makiba daemon` against the core of session `t1` in `root/run`, without a door, so its first
/// base call is `hello` (src/daemon/mod.rs); with `tcp`, over the test transport.
fn core_daemon(root: &Path, tcp: bool) -> Output {
    let mut c = makibad::daemon(root);
    c.with(|c| env(c, root, "state"));
    c.env("MAKIBA_BASE_SESSION", "t1")
        .env("MAKIBA_DOOR", "none");
    if tcp {
        c.env(transport::ENV, "tcp");
    }
    c.stdin(Stdio::null()).output().unwrap()
}

#[test]
fn the_binary_reaches_a_stand_in_core_through_the_endpoint_only_with_the_variable() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let socket = root.join("run/herdr-core/t1.sock");
    // A version no makiba supports: the daemon stops right after its hello.
    let core = serve_core(transport::listen(&socket).unwrap(), "0.0.1");

    let out = core_daemon(root, true);
    let text = output_text(&out);
    assert!(!out.status.success(), "{text}");
    assert_eq!(core.hellos.load(Ordering::SeqCst), 1, "{text}");
    assert!(
        text.contains("the base refused") && text.contains("UnsupportedVersion"),
        "{text}"
    );

    // Without the variable the file is not read: nothing reaches the stand-in.
    let before = core.connections.load(Ordering::SeqCst);
    let out = core_daemon(root, false);
    let text = output_text(&out);
    assert!(!out.status.success(), "{text}");
    assert_eq!(core.connections.load(Ordering::SeqCst), before, "{text}");
    assert!(
        text.contains("the base refused") && text.contains("Unavailable"),
        "{text}"
    );

    // An endpoint has no peer credentials: no server pid is read through it (server_process).
    assert_eq!(makiba::base::socket_server_pid(&socket), None);
}

#[test]
fn the_event_stream_of_a_stand_in_core_is_subscribed_through_the_endpoint() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let socket = root.join("run/herdr-core/t1.sock");
    let core = serve_core(
        transport::listen(&socket).unwrap(),
        makiba::base::version::PINNED,
    );
    let mut c = makibad::daemon(root);
    c.with(|c| env(c, root, "state"));
    let mut daemon = Daemon(
        c.env("MAKIBA_BASE_SESSION", "t1")
            .env("MAKIBA_DOOR", "none")
            .env(transport::ENV, "tcp")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(stderr_of(root, "state")).unwrap())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + WATCHDOG;
    while core.subscribes.load(Ordering::SeqCst) == 0 {
        if let Some(st) = daemon.0.try_wait().unwrap() {
            let err = std::fs::read_to_string(stderr_of(root, "state")).unwrap_or_default();
            panic!("makibad ended ({st}) before it subscribed: {err}");
        }
        assert!(Instant::now() < until, "watchdog: no events.subscribe");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(core.hellos.load(Ordering::SeqCst) >= 1);
}

#[test]
fn the_person_command_reaches_the_door_through_the_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let door = root.join("run/makiba/door.sock");
    let mut daemon = Daemon(door_daemon(root, "state", &door).spawn().unwrap());
    wait_live(&door, &mut daemon.0);

    let mut c = Command::new(MAKIBA);
    env(&mut c, root, "state");
    let out = c
        .env("MAKIBA_DOOR", &door)
        .env(transport::ENV, "tcp")
        .args(["pending", "list"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));

    let db = Connection::open_with_flags(
        root.join("state/state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let recorded: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM commands WHERE verb = 'pending' AND actor = 'person'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 1, "{}", output_text(&out));

    // Without the variable the person's command does not read the endpoint: it fails, and the
    // door records nothing more.
    let mut c = Command::new(MAKIBA);
    env(&mut c, root, "state");
    let out = c
        .env("MAKIBA_DOOR", &door)
        .args(["pending", "list"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", output_text(&out));
    let recorded: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM commands WHERE verb = 'pending'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 1, "{}", output_text(&out));
}

#[test]
fn a_foreign_address_a_symbolic_link_and_a_loose_mode_are_not_followed() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let core = serve_core(transport::listen(&dir.join("real.sock")).unwrap(), "0.1.0");
    let port = core.addr.port();

    let foreign = dir.join("foreign.sock");
    // 0.0.0.0 would reach the stand-in on Linux if it were followed.
    write_endpoint(&foreign, &format!("0.0.0.0:{port}"), TOKEN, 0o600);
    let link = dir.join("link.sock");
    std::os::unix::fs::symlink(dir.join("real.sock"), &link).unwrap();
    let loose = dir.join("loose.sock");
    write_endpoint(&loose, &format!("127.0.0.1:{port}"), TOKEN, 0o644);

    for path in [&foreign, &link, &loose] {
        assert!(
            transport::read_endpoint(path).is_none(),
            "{} was read",
            path.display()
        );
        assert!(
            transport::connect(path).is_err(),
            "{} connected",
            path.display()
        );
    }
    assert_eq!(core.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn a_live_endpoint_refuses_a_second_listener_and_keeps_its_file() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.sock");
    let first = transport::listen(&path).unwrap();
    let addr = first.local_addr();
    serve_nothing(first);
    let bytes = std::fs::read(&path).unwrap();
    let e = transport::listen(&path).unwrap_err();
    assert!(e.contains("something already answers"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(named_addr(&path), Some(addr));
}

#[test]
fn of_two_listeners_started_at_once_exactly_one_publishes() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    for round in 0..20 {
        let path = Arc::new(tmp.path().join(format!("x{round}.sock")));
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    transport::listen(&path).map(|l| {
                        let token = l.published().token;
                        serve_nothing(l);
                        token
                    })
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let won: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(won.len(), 1, "round {round}: {results:?}");
        // The file is whole and names the one that won.
        assert!(transport::read_endpoint(&path).is_some(), "round {round}");
        assert_eq!(named_token(&path).as_ref(), Some(won[0]), "round {round}");
    }
}

#[test]
fn a_stale_endpoint_is_replaced() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.sock");
    let old = transport::listen(&path).unwrap();
    let old_addr = old.local_addr();
    let old_token = old.published().token;
    drop(old); // its port now refuses, and its file stays
    assert_eq!(named_addr(&path), Some(old_addr));
    let e = transport::read_endpoint(&path).unwrap();
    assert_eq!(transport::probe(&e), transport::Probe::Stale);
    let new = transport::listen(&path).unwrap();
    assert_ne!(named_token(&path), Some(old_token));
    assert_eq!(named_token(&path), Some(new.published().token));

    // A port that answers with another endpoint's token is stale too.
    let other = plain_listener(|s| {
        let mut line = String::new();
        let _ = BufReader::new(&*s).read_line(&mut line);
        let _ = writeln!(s, "makiba-test-endpoint {OTHER_TOKEN}");
    });
    let path2 = tmp.path().join("y.sock");
    write_endpoint(&path2, &other.to_string(), TOKEN, 0o600);
    let replaced = transport::listen(&path2).unwrap();
    assert_eq!(named_token(&path2), Some(replaced.published().token));
}

#[test]
fn a_symbolic_link_or_a_foreign_file_at_the_path_is_refused_and_left() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("target");
    std::fs::write(&target, "not an endpoint\n").unwrap();
    let link = tmp.path().join("link.sock");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let e = transport::listen(&link).unwrap_err();
    assert!(e.contains("is not this user's endpoint"), "{e}");
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"not an endpoint\n");

    let file = tmp.path().join("file.sock");
    std::fs::write(&file, "something else\n").unwrap();
    let e = transport::listen(&file).unwrap_err();
    assert!(e.contains("is not this user's endpoint"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), b"something else\n");
}

#[test]
fn removal_takes_only_the_file_that_names_this_endpoint() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.sock");
    let l = transport::listen(&path).unwrap();
    let published = l.published();
    published.remove();
    assert!(!path.exists());

    let l2 = transport::listen(&path).unwrap();
    let p2 = l2.published();
    write_endpoint(&path, &p2.addr.to_string(), OTHER_TOKEN, 0o600);
    p2.remove();
    assert!(path.exists(), "a file of another token was removed");
    write_endpoint(&path, "127.0.0.1:1", &p2.token, 0o600);
    p2.remove();
    assert!(path.exists(), "a file of another port was removed");
}

/// The probe's unclear answers: each start is refused within the deadline and the file is left.
#[test]
fn an_unclear_answer_refuses_within_the_deadline_and_keeps_the_file() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let cases: [(&str, Act); 6] = [
        ("silent", |_| {}),
        ("closes", |s| {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }),
        ("hello", |s| {
            let _ = s.write_all(b"hello\n");
        }),
        ("long", |s| {
            let _ = s.write_all(&[b'x'; 64]);
        }),
        // Without end: only a bound on what is read ends the probe.
        ("endless", |s| while s.write_all(&[b'x'; 1024]).is_ok() {}),
        // A byte every 100 ms, no line for 20 s: only the one deadline ends the probe.
        ("drip", |s| {
            for _ in 0..200 {
                if s.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }),
    ];
    for (name, act) in cases {
        let addr = plain_listener(act);
        let path = tmp.path().join(format!("{name}.sock"));
        write_endpoint(&path, &addr.to_string(), TOKEN, 0o600);
        let bytes = std::fs::read(&path).unwrap();
        let started = Instant::now();
        // In a thread of its own, so a probe that never ends fails this test at the bound
        // instead of holding it.
        let (tx, rx) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(transport::listen(&p).map(|_| ()));
        });
        let e = match rx.recv_timeout(DEADLINE + Duration::from_secs(3)) {
            Ok(r) => r.unwrap_err(),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("{name}: the probe did not end within its deadline")
            }
            // The sender is dropped unsent only when the probe thread panicked.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{name}: the probe thread panicked before it answered")
            }
        };
        let took = started.elapsed();
        assert!(e.contains("cannot tell whether"), "{name}: {e}");
        assert!(
            took < DEADLINE + Duration::from_secs(3),
            "{name}: took {took:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
    }
}

#[test]
fn the_door_refuses_a_second_start_removes_its_file_at_a_stop_and_a_killed_ones_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let door = root.join("run/makiba/door.sock");
    let mut first = Daemon(door_daemon(root, "state", &door).spawn().unwrap());
    wait_live(&door, &mut first.0);
    let bytes = std::fs::read(&door).unwrap();

    // A second makibad of its own state folder and port, on the same door path.
    let mut second = Daemon(door_daemon(root, "state2", &door).spawn().unwrap());
    let st = wait_exit(&mut second.0);
    let err = std::fs::read_to_string(stderr_of(root, "state2")).unwrap();
    assert!(!st.success(), "{err}");
    assert!(
        err.contains("something already answers") && err.contains(&door.display().to_string()),
        "{err}"
    );
    assert_eq!(std::fs::read(&door).unwrap(), bytes);

    // An orderly stop removes the file.
    // SAFETY: a signal to a child of this process.
    unsafe { libc::kill(first.0.id() as i32, libc::SIGTERM) };
    let st = wait_exit(&mut first.0);
    let err = std::fs::read_to_string(stderr_of(root, "state")).unwrap();
    assert!(st.success(), "{st}: {err}");
    assert!(!door.exists(), "the endpoint file stayed after a stop");

    // A killed door leaves its file; the next start replaces it.
    let mut killed = Daemon(door_daemon(root, "state", &door).spawn().unwrap());
    wait_live(&door, &mut killed.0);
    let left = named_token(&door).unwrap();
    killed.0.kill().unwrap();
    killed.0.wait().unwrap();
    assert_eq!(named_token(&door).as_ref(), Some(&left));
    let mut next = Daemon(door_daemon(root, "state", &door).spawn().unwrap());
    wait_live(&door, &mut next.0);
    assert_ne!(named_token(&door), Some(left));
}
