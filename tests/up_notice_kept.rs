//! Issue 2150: a notice `makiba up` cannot write for the secretary is kept beside the ledger, as
//! a stopping failure is, and the next `up` delivers it. Each case makes one notice's write fail
//! with a trigger on the ledger's messages, sees the record kept, drops the trigger and sees the
//! notice delivered once.
//!
//! The core of the second case is a stand-in on the test transport (Issue 945) in a process of
//! its own: this test binary, copied as `herdr-core` and run as its ignored test
//! `stand_in_core`, as tests/up_replace_empty_core.rs does. `hc` and `claude` are stand-in
//! scripts. Waits are on files and on a process's end; their times are watchdogs only.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::db::StateWriter;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A hang watchdog for a file or a process, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(30);

/// The words a delivered kept record carries.
const KEPT_SINCE: &str = "kept beside the ledger since";

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn claude_stand_in(path: &Path) {
    let (a, b, c) = makiba::agents::version::LOWEST;
    common::exe::write(
        path,
        format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
    );
}

/// Refuse the insert of every message holding `words`, as a ledger that cannot take it.
fn refuse(root: &Path, words: &str) {
    let state = root.join("state/makiba");
    fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.conn()
        .execute_batch(&format!(
            "CREATE TRIGGER refuse_notice BEFORE INSERT ON messages
             WHEN NEW.body LIKE '%{words}%'
             BEGIN SELECT RAISE(ABORT, 'test: notice refused'); END;"
        ))
        .unwrap();
}

fn accept(root: &Path) {
    StateWriter::open(&root.join("state/makiba/state.db"))
        .unwrap()
        .conn()
        .execute_batch("DROP TRIGGER refuse_notice;")
        .unwrap();
}

fn read(root: &Path) -> Connection {
    Connection::open_with_flags(
        root.join("state/makiba/state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

/// The notices of `makiba up` to the secretary, oldest first.
fn notices(root: &Path) -> Vec<String> {
    let c = read(root);
    let mut q = c
        .prepare(
            "SELECT body FROM messages
             WHERE recipient = 'secretary' AND kind = 'notice' AND run_id IS NULL
               AND body LIKE 'makiba up:%' ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The records kept beside the ledger, each read as JSON.
fn kept(root: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(root.join("state/makiba/up-needs-person")) else {
        return Vec::new();
    };
    entries
        .map(|e| {
            let text = fs::read_to_string(e.unwrap().path()).unwrap();
            serde_json::from_str(&text).unwrap()
        })
        .collect()
}

// ---- the approval key step -------------------------------------------------------------------

/// `makiba up --no-secretary` on the stand-in base.
fn up_on_stub(root: &Path) -> Output {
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
        .env("XDG_STATE_HOME", root.join("state"))
        .env("HC_BIN", root.join("bin/hc"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0");
    c.output().unwrap()
}

/// Take `makibad.lock` as a running `makibad` would.
fn hold_lock(root: &Path) -> File {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(root.join("state/makiba/makibad.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    lock
}

/// An ed25519 key made by the system's `ssh-keygen` at `path`, with no `.pub` left beside it.
fn make_key(path: &Path) {
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen: {}", said(&out));
    let _ = fs::remove_file(format!("{}.pub", path.display()));
}

#[test]
fn a_key_notice_that_cannot_be_written_is_delivered_by_the_next_up() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    claude_stand_in(&root.join("bin/claude"));
    common::exe::write(&root.join("bin/hc"), "#!/bin/sh\nexit 0\n");
    // A folder at the key's path: the key step needs the person.
    let key = root.join("config/makiba/approval.key");
    fs::create_dir_all(&key).unwrap();
    refuse(&root, "approval key");
    let _lock = hold_lock(&root);

    let out = up_on_stub(&root);
    assert!(out.status.success(), "{}", said(&out));
    assert!(notices(&root).is_empty(), "{:?}", notices(&root));
    let records = kept(&root);
    assert_eq!(records.len(), 1, "{records:?}\n{}", said(&out));
    assert_eq!(records[0]["subject"], "approval_key", "{records:?}");
    let line = records[0]["lines"][0].as_str().unwrap().to_string();
    assert!(line.starts_with("approval key"), "{line}");

    accept(&root);
    fs::remove_dir(&key).unwrap();
    make_key(&key);
    let out = up_on_stub(&root);
    assert!(out.status.success(), "{}", said(&out));
    let told = notices(&root);
    // The kept notice, then its withdrawal: this `up`'s key step was clean.
    assert_eq!(told.len(), 2, "{told:?}\n{}", said(&out));
    assert!(
        told[0].contains(&line) && told[0].contains(KEPT_SINCE),
        "{}",
        told[0]
    );
    assert!(told[1].contains("withdrawn"), "{}", told[1]);
    assert!(kept(&root).is_empty(), "{:?}", kept(&root));
}

// ---- the core's replacement ------------------------------------------------------------------

/// The stand-in core, when this binary runs as it (`STANDIN_CORE_SOCKET` and `STANDIN_CORE_DIR`
/// set); otherwise nothing. It listens on the test transport at the socket, writes its pid to
/// `<dir>/pid`, answers `hello`, `server.status` (its own pid, no terminal), `terminal.list`
/// (none) and `events.subscribe`, exits on `server.stop` and after 120 s.
#[test]
#[ignore = "run only as the stand-in core of the other tests"]
fn stand_in_core() {
    let (Ok(socket), Ok(dir)) = (
        std::env::var("STANDIN_CORE_SOCKET"),
        std::env::var("STANDIN_CORE_DIR"),
    ) else {
        return;
    };
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        std::process::exit(0);
    });
    fs::create_dir_all(&dir).unwrap();
    let listener = common::stand_in::listen(Path::new(&socket));
    let pid = std::process::id();
    let tmp = Path::new(&dir).join("pid.tmp");
    fs::write(&tmp, pid.to_string()).unwrap();
    fs::rename(&tmp, Path::new(&dir).join("pid")).unwrap();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let socket = socket.clone();
        std::thread::spawn(move || {
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { return };
                let Ok(r) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = r["method"].as_str().unwrap_or_default().to_string();
                let result = match method.as_str() {
                    "hello" => json!({"version": PINNED, "generation": 1}),
                    "server.status" => json!({"version": PINNED, "pid": pid, "uptime_ms": 1,
                        "live": 0, "finished": 0,
                        "holders": [{"pid": pid, "instance": "h1", "current": true,
                                     "terminals": 0}]}),
                    "terminal.list" => {
                        json!({"terminals": [], "hidden_finished": 0, "machines": []})
                    }
                    "events.subscribe" => json!({"seq": 0, "terminals": []}),
                    "server.stop" => json!({"stopped": true}),
                    _ => {
                        let reply = json!({"jsonrpc": "2.0", "id": r["id"],
                            "error": {"code": -32601, "message": "not in this stand-in"}});
                        if writeln!(writer, "{reply}").is_err() {
                            return;
                        }
                        continue;
                    }
                };
                let reply = json!({"jsonrpc": "2.0", "id": r["id"], "result": result});
                if writeln!(writer, "{reply}").is_err() {
                    return;
                }
                if method == "events.subscribe" {
                    // The stream is kept, with a heartbeat every second, until it is closed.
                    let mut beat = writer.try_clone().unwrap();
                    std::thread::spawn(move || {
                        let msg = json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {}});
                        while writeln!(beat, "{msg}").is_ok() {
                            std::thread::sleep(Duration::from_secs(1));
                        }
                    });
                }
                if method == "server.stop" {
                    let _ = fs::remove_file(&socket);
                    std::process::exit(0);
                }
            }
        });
    }
}

/// Whether process `pid` has exited (a zombie has).
fn ended(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        Err(_) => {
            // SAFETY: signal 0 only asks whether the process is there.
            cfg!(target_os = "linux") || unsafe { libc::kill(pid as i32, 0) } != 0
        }
    }
}

struct Core {
    root: tempfile::TempDir,
    /// The core this test started itself.
    child: Option<Child>,
}

impl Core {
    /// The stand-in `hc` starts a core on `server start` when no endpoint file is there.
    fn new() -> Core {
        let root = tempfile::tempdir().unwrap();
        let s = Core { root, child: None };
        for d in ["bin", "core", "foreign", "run/herdr-core"] {
            fs::create_dir_all(s.path(d)).unwrap();
        }
        common::exe::copy(&std::env::current_exe().unwrap(), &s.path("bin/herdr-core"));
        claude_stand_in(&s.path("bin/claude"));
        common::exe::write(
            &s.path("bin/hc"),
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'server start' ] || exit 0\n\
                 [ -e '{sock}' ] && exit 0\n\
                 STANDIN_CORE_SOCKET='{sock}' STANDIN_CORE_DIR='{core}' \
                 MAKIBA_TEST_TRANSPORT=tcp \
                 nohup '{exe}' --exact stand_in_core --ignored --nocapture --test-threads=1 \
                 </dev/null >/dev/null 2>&1 &\n\
                 i=0\nwhile [ ! -s '{core}/pid' ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done\n\
                 exit 0\n",
                sock = s.socket().display(),
                core = s.path("core").display(),
                exe = s.path("bin/herdr-core").display(),
            ),
        );
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn socket(&self) -> PathBuf {
        self.path("run/herdr-core/makiba.sock")
    }

    /// The login environment of the person's shell: no key path, its own `XDG_CONFIG_HOME`.
    fn login_env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.path("home")),
            ("XDG_RUNTIME_DIR", self.path("run")),
            ("XDG_CONFIG_HOME", self.path("config")),
        ]
    }

    /// Start a core with the login environment, as another client does, and wait until it
    /// listens: its pid.
    fn start_foreign_core(&mut self) -> u32 {
        let child = Command::new(self.path("bin/herdr-core"))
            .args(["--exact", "stand_in_core", "--ignored", "--test-threads=1"])
            .env_clear()
            .envs(self.login_env())
            .env("STANDIN_CORE_SOCKET", self.socket())
            .env("STANDIN_CORE_DIR", self.path("foreign"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.child = Some(child);
        let until = Instant::now() + WATCHDOG;
        while Instant::now() < until {
            if let Some(pid) = self.pid("foreign/pid") {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the foreign core never listened");
    }

    fn pid(&self, file: &str) -> Option<u32> {
        fs::read_to_string(self.path(file))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|p| *p > 1)
    }

    /// `makiba up --no-secretary` from a login shell of this root.
    fn up(&self) -> Output {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .envs(self.login_env())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_SHARE_DIR", self.path("share"))
            .env("MAKIBA_PERSON_KEY", self.path("config/person.key"))
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        c.output().unwrap()
    }
}

impl Drop for Core {
    /// Every core and a `makibad` an `up` started are ended here.
    fn drop(&mut self) {
        // A child of this test is reaped, or it stays a zombie.
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for file in ["core/pid", "state/makiba/makibad.lock"] {
            let Some(pid) = self.pid(file).and_then(|p| i32::try_from(p).ok()) else {
                continue;
            };
            // SAFETY: a signal to a process this test started.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && !ended(pid as u32) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn a_core_replacement_notice_that_cannot_be_written_is_delivered_by_the_next_up() {
    let mut s = Core::new();
    let root = s.root.path().to_path_buf();
    refuse(&root, "lacked the environment");
    let foreign = s.start_foreign_core();

    let out = s.up();
    assert!(out.status.success(), "{}", said(&out));
    assert!(
        notices(&root)
            .iter()
            .all(|n| !n.contains("lacked the environment")),
        "{:?}",
        notices(&root)
    );
    let records = kept(&root);
    assert_eq!(records.len(), 1, "{records:?}\n{}", said(&out));
    assert_eq!(records[0]["subject"], "notice", "{records:?}");
    let body = records[0]["lines"][0].as_str().unwrap().to_string();
    assert!(
        body.contains(&format!("(pid {foreign})")) && body.contains("lacked the environment"),
        "{body}"
    );

    accept(&root);
    let out = s.up();
    assert!(out.status.success(), "{}", said(&out));
    let told = notices(&root);
    let replaced: Vec<&String> = told.iter().filter(|n| n.contains(&body)).collect();
    assert_eq!(replaced.len(), 1, "{told:?}\n{}", said(&out));
    assert!(replaced[0].contains(KEPT_SINCE), "{}", replaced[0]);
    assert!(kept(&root).is_empty(), "{:?}", kept(&root));
}
