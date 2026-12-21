//! Issue 968 (M1 and M2 of #944): every connection on the TCP test transport opens with a mutual
//! challenge over the endpoint file's token. A client that did not read the 0600 endpoint file is
//! not served (the stand-in for the Unix socket's user id check), a client sends nothing of its own
//! (no key) to a port that cannot prove the token, and the listener never gives the token away.
//! No case opens a Unix socket; every wait has a watchdog only.

mod common;

use common::makibad;
use makiba::transport::{self, Stream};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// A hang watchdog for a daemon's start, a command or a read, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(60);
/// How long a plain client waits for an answer it must not get: a read timeout, after which the
/// case asserts that no answer came (the listener's own deadline is far shorter).
const NO_ANSWER: Duration = Duration::from_secs(10);
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const PERSON_KEY: &str = "person-key-of-the-impostor-case-5f3a";

fn folders(root: &Path) {
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
}

/// The environment of a binary run in `root`.
fn env(c: &mut Command, root: &Path) {
    c.env("HOME", root.join("home"))
        .env("MAKIBA_STATE_DIR", root.join("state"))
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
        .env_remove("MAKIBA_DOOR")
        .env_remove("MAKIBA_ACTOR");
}

/// A `makibad` killed when the test ends, so a failed test leaves nothing running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stderr_of(root: &Path) -> PathBuf {
    root.join("makibad.stderr")
}

/// `makiba daemon` in `root`, its door at `door` over the test transport, on the stand-in base.
fn door_daemon(root: &Path, door: &Path) -> Daemon {
    let mut c = makibad::daemon(root);
    c.with(|c| env(c, root));
    c.env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", door)
        .env(transport::ENV, "tcp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(stderr_of(root)).unwrap());
    Daemon(c.spawn().unwrap())
}

/// Until the endpoint at `door` proves its own token (the mark of a door that serves).
fn wait_live(door: &Path, daemon: &mut Daemon) {
    transport::allow_test_endpoints();
    let until = Instant::now() + WATCHDOG;
    loop {
        if let Some(e) = transport::read_endpoint(door)
            && transport::probe(&e) == transport::Probe::Live
        {
            return;
        }
        if let Some(st) = daemon.0.try_wait().unwrap() {
            panic!("makibad ended ({st}) before its door served");
        }
        assert!(Instant::now() < until, "watchdog: the door never served");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The rows of `commands` for the verb `pending`.
fn pending_rows(root: &Path) -> i64 {
    let db = Connection::open_with_flags(
        root.join("state/state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM commands WHERE verb = 'pending'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// What a plain client reads after its request: every byte until the peer closes, or until
/// `NO_ANSWER` passes with nothing more. The caller sets that limit right after it connects and
/// before it writes: macOS refuses a timeout once the peer has closed (Issue 2590).
fn read_answer(s: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    let mut b = [0u8; 4096];
    loop {
        match s.read(&mut b) {
            Ok(0) | Err(_) => return got,
            Ok(n) => got.extend_from_slice(&b[..n]),
        }
    }
}

/// M1: a client that did not read the endpoint file is not served by the door, even with the
/// person key; the same request after the challenge is served.
#[test]
fn the_door_serves_no_client_that_did_not_prove_the_token() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let door = root.join("run/makiba/door.sock");
    let mut daemon = door_daemon(root, &door);
    wait_live(&door, &mut daemon);
    let key = std::fs::read_to_string(root.join("config/person.key")).unwrap();
    let request = json!({
        "v": 1,
        "verb": "pending",
        "args": {"action": "list"},
        "key": key.trim(),
    });

    let e = transport::read_endpoint(&door).unwrap();
    let mut plain = TcpStream::connect(e.addr).unwrap();
    plain.set_read_timeout(Some(NO_ANSWER)).unwrap();
    // The door refuses this client after the first 60 bytes and closes with the rest of the request
    // unread, which resets the connection: a reset or broken pipe on this write is that refusal.
    if let Err(err) = writeln!(plain, "{request}") {
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
            ),
            "{err}"
        );
    }
    let got = read_answer(&mut plain);
    assert!(
        !String::from_utf8_lossy(&got).contains("\"ok\""),
        "a plain client was answered: {}",
        String::from_utf8_lossy(&got)
    );
    assert_eq!(
        pending_rows(root),
        0,
        "a plain client's request was recorded"
    );

    // The positive control: the same request through the transport is served and recorded.
    let mut s = transport::connect(&door).unwrap();
    s.set_read_timeout(Some(WATCHDOG)).unwrap();
    writeln!(s, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(answer["ok"], json!(true), "{line}");
    assert_eq!(pending_rows(root), 1, "{line}");
}

/// Write an endpoint line at `path` naming `addr` with `TOKEN`, mode 0600.
fn write_endpoint(path: &Path, addr: SocketAddr) {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600) // not an executable: the endpoint file, owner only
        .open(path)
        .unwrap();
    // not an executable: the endpoint file, owner only
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .unwrap();
    writeln!(f, "makiba-test-endpoint tcp {addr} {TOKEN}").unwrap();
}

/// M2: an impostor on the port an endpoint file names, which cannot prove the token, gets neither
/// the person key nor the token from the person's command.
#[test]
fn the_person_command_sends_no_key_to_a_port_that_cannot_prove_the_token() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    folders(root);
    let key_file = root.join("config/person.key");
    std::fs::write(&key_file, format!("{PERSON_KEY}\n")).unwrap();
    let door = root.join("door.sock");

    let impostor = TcpListener::bind("127.0.0.1:0").unwrap();
    write_endpoint(&door, impostor.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let r = received.clone();
    std::thread::spawn(move || {
        for s in impostor.incoming().flatten() {
            let r = r.clone();
            std::thread::spawn(move || {
                let mut s = s;
                s.set_read_timeout(Some(NO_ANSWER)).unwrap();
                let mut answered = false;
                let mut b = [0u8; 4096];
                loop {
                    match s.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => r.lock().unwrap().extend_from_slice(&b[..n]),
                    }
                    if !answered && r.lock().unwrap().contains(&b'\n') {
                        answered = true;
                        let _ = writeln!(s, "makiba-test-endpoint {}", "0".repeat(32));
                    }
                }
            });
        }
    });

    let mut c = Command::new(MAKIBA);
    env(&mut c, root);
    let out = c
        .env("MAKIBA_DOOR", &door)
        .env(transport::ENV, "tcp")
        .args(["pending", "list"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    let got = String::from_utf8_lossy(&received.lock().unwrap()).into_owned();
    assert!(
        !got.contains(PERSON_KEY),
        "the person key reached the impostor: {got:?}"
    );
    assert!(
        !got.contains(TOKEN),
        "the token reached the impostor: {got:?}"
    );
}

/// The listener never answers with its token: not to the line that asked for it before Issue 968,
/// nor to a well-formed challenge.
#[test]
fn the_listener_gives_its_token_to_no_one() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let listener = transport::listen(&tmp.path().join("x.sock")).unwrap();
    let token = listener.published().token;
    let addr = listener.local_addr();
    std::thread::spawn(move || listener.serve(|_| {}));

    for line in [
        "makiba-test-endpoint-probe\n".to_string(),
        format!("makiba-test-endpoint-probe {}\n", "a".repeat(32)),
    ] {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(NO_ANSWER)).unwrap();
        s.write_all(line.as_bytes()).unwrap();
        let got = String::from_utf8_lossy(&read_answer(&mut s)).into_owned();
        assert!(
            !got.contains(&token),
            "{line:?} was answered with the token: {got:?}"
        );
    }
}

/// The listener hands on only a connection whose client proved the token, and the challenge takes
/// none of the client's own bytes.
#[test]
fn the_listener_serves_only_a_client_that_proved_the_token() {
    transport::allow_test_endpoints();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.sock");
    let listener = transport::listen(&path).unwrap();
    let addr = listener.local_addr();
    let served = Arc::new(AtomicUsize::new(0));
    let n = served.clone();
    std::thread::spawn(move || {
        listener.serve(move |s: Stream| {
            n.fetch_add(1, Ordering::SeqCst);
            let _ = s.set_read_timeout(Some(WATCHDOG));
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut w = &s;
            let _ = write!(w, "echo {line}");
        })
    });

    // A request with no challenge.
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(NO_ANSWER)).unwrap();
    s.write_all(b"{\"v\":1,\"verb\":\"pending\"}\n").unwrap();
    let got = read_answer(&mut s);
    assert!(got.is_empty(), "{}", String::from_utf8_lossy(&got));

    // A challenge, then a wrong proof.
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(NO_ANSWER)).unwrap();
    s.write_all(format!("makiba-test-endpoint-probe {}\n", "b".repeat(32)).as_bytes())
        .unwrap();
    s.write_all(format!("makiba-test-endpoint-proof {}\n", "c".repeat(32)).as_bytes())
        .unwrap();
    // The listener closes on the wrong proof; a reset on this write is that refusal.
    if let Err(err) = s.write_all(b"{\"v\":1}\n") {
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
            ),
            "{err}"
        );
    }
    let got = String::from_utf8_lossy(&read_answer(&mut s)).into_owned();
    assert!(!got.contains("echo"), "{got:?}");
    assert_eq!(served.load(Ordering::SeqCst), 0);

    // Through the transport: served, the request line read whole.
    let mut s = transport::connect(&path).unwrap();
    s.set_read_timeout(Some(WATCHDOG)).unwrap();
    writeln!(s, "{{\"v\":1}}").unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    assert_eq!(line, "echo {\"v\":1}\n");
    assert_eq!(served.load(Ordering::SeqCst), 1);
}
