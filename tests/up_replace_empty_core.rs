//! Issue 1259 (follow-up of Issue 1236): a core another client started (herdr-app's connect, with
//! the login environment) lacks the environment `makiba up` gives the core, and #1236 refuses it.
//! When that core holds no terminal (`terminal.list` with `all` lists none, and `server.status`
//! counts none, every count present), `up` stops it on the connection it read it on, starts the
//! base again, judges the new core once more and sends the secretary a notice. A core that may
//! hold a terminal is refused as before and never stopped; a core another client starts in place
//! of the stopped one is refused after that one stop, with no loop; a core that names another
//! pid on the connection `up` would stop it on is not stopped.
//!
//! The core is a stand-in on the test transport (Issue 945) in a process of its own: this test
//! binary, copied as `herdr-core` and run as its ignored test `stand_in_core`, which publishes its
//! endpoint file at the base's socket of session `makiba` under a temporary `XDG_RUNTIME_DIR`,
//! writes its pid to `<dir>/pid` and, on `server.stop`, appends its pid to `<dir>/stops`. `hc`
//! and `claude` are stand-in scripts. Waits are on files and on a process's end; their times
//! are watchdogs only.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::spec::ErrorKind;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A hang watchdog for a file or a process, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(30);

/// The words of #1236's refusal.
const REFUSED: &str = "does not carry the environment `makiba up` gives the core";

/// The words `up` prints once it stopped an empty core (Issue 1259).
const STOPPED: &str = "held no terminal when read; `up` stopped it and starts the base again";

/// The words of the notice once the new core carries the environment.
const REPLACED: &str =
    "held no terminal when read, so makiba up stopped it and started the base again";

/// The sentence added to the refusal of a core started in place of the stopped one.
const IN_ITS_PLACE: &str = "this one was started in its place by another client";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// Whether the process `pid` has ended: the system shows no file it runs. A zombie shows none on
/// Linux (its `/proc/<pid>/exe` is gone once its memory is released). On macOS that a zombie shows
/// none through `proc_pidpath` is not measured; a reaped process shows none on either system.
fn ended(pid: u32) -> bool {
    makiba::base::process::exe(pid).is_none()
}

/// Whether every thread of the process `pid` has ended, so that its descriptors are closed: it
/// has `ended` and `/proc/<pid>/task` (Linux only; where it is not there, `ended` is all) lists no
/// thread but its zombie main thread. A main thread
/// reads as a zombie while the process's other threads still exit and hold its descriptors, its
/// listener among them (Issue 1289).
fn all_threads_ended(pid: u32) -> bool {
    ended(pid) && fs::read_dir(format!("/proc/{pid}/task")).map_or(true, |tasks| tasks.count() <= 1)
}

/// The stand-in core, when this binary runs as it (`STANDIN_CORE_SOCKET` and `STANDIN_CORE_DIR`
/// set); otherwise nothing. `STANDIN_HOLDS`: `none` (no terminal listed, every count 0),
/// `listed` (one terminal listed, `live: 1`) or `holder` (none listed, a holder that runs one).
/// `STANDIN_ON_STOP`: `exit` (remove its endpoint file and exit) or `successor` (start another
/// stand-in in its place with its own environment, in `STANDIN_CORE_DIR/succ`, then exit).
/// `STANDIN_PID_FLIP=1`: `server.status` that is not the first request of its connection names
/// another pid. `STANDIN_WAIT_PID`: listen only once every thread of that process has ended. It
/// answers `events.subscribe` with an empty snapshot and keeps the stream; anything it does not
/// know with an error. It exits after 120 s.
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
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let holds = var("STANDIN_HOLDS");
    let on_stop = var("STANDIN_ON_STOP");
    let flip = var("STANDIN_PID_FLIP") == "1";
    if let Ok(p) = var("STANDIN_WAIT_PID").parse::<u32>() {
        let until = Instant::now() + WATCHDOG;
        while !all_threads_ended(p) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fs::create_dir_all(&dir).unwrap();
    let listener = common::stand_in::listen(Path::new(&socket));
    let pid = std::process::id();
    let tmp = Path::new(&dir).join("pid.tmp");
    fs::write(&tmp, pid.to_string()).unwrap();
    fs::rename(&tmp, Path::new(&dir).join("pid")).unwrap();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (holds, on_stop, socket, dir) =
            (holds.clone(), on_stop.clone(), socket.clone(), dir.clone());
        std::thread::spawn(move || {
            let mut writer = stream.try_clone().unwrap();
            let mut asked = 0;
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { return };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(r) = serde_json::from_str::<Value>(&line) else {
                    return;
                };
                asked += 1;
                let method = r["method"].as_str().unwrap_or_default().to_string();
                let result = match method.as_str() {
                    "hello" => json!({"version": PINNED, "generation": 1}),
                    "server.status" => {
                        let named = if flip && asked > 1 {
                            pid + 1_000_000
                        } else {
                            pid
                        };
                        let live = u64::from(holds == "listed");
                        let holder_terminals = u64::from(holds == "holder");
                        json!({"version": PINNED, "pid": named, "uptime_ms": 1,
                               "live": live, "finished": 0,
                               "holders": [{"pid": pid, "instance": "h1", "current": true,
                                            "terminals": holder_terminals}]})
                    }
                    "terminal.list" => {
                        let terminals = if holds == "listed" {
                            json!([{"address": "t1", "name": "t1", "labels": {},
                                    "state": "live", "argv": ["sh"], "cwd": "/"}])
                        } else {
                            json!([])
                        };
                        json!({"terminals": terminals, "hidden_finished": 0, "machines": []})
                    }
                    "events.subscribe" => json!({"seq": 0, "terminals": []}),
                    "server.stop" => {
                        let mut f = fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(Path::new(&dir).join("stops"))
                            .unwrap();
                        writeln!(f, "{pid}").unwrap();
                        json!({"stopped": true})
                    }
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
                    if on_stop == "successor" {
                        // Another client starts a core in its place, as herdr-app's reconnect does:
                        // it listens once this one has ended, so its endpoint file replaces ours.
                        // This process exits at once, so the successor is not its to wait for:
                        // it is reparented, and the test's drop ends it by its pid file.
                        #[allow(clippy::zombie_processes)]
                        Command::new(std::env::current_exe().unwrap())
                            .args(["--exact", "stand_in_core", "--ignored", "--test-threads=1"])
                            .env("STANDIN_CORE_DIR", Path::new(&dir).join("succ"))
                            .env("STANDIN_ON_STOP", "exit")
                            .env("STANDIN_PID_FLIP", "")
                            .env("STANDIN_WAIT_PID", pid.to_string())
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                            .unwrap();
                    } else {
                        let _ = fs::remove_file(&socket);
                    }
                    std::process::exit(0);
                }
            }
        });
    }
}

struct Setup {
    root: tempfile::TempDir,
    /// The core this test started itself.
    child: std::cell::RefCell<Option<Child>>,
}

impl Setup {
    /// The stand-in `hc` starts a core on `server start` when no endpoint file is there, with
    /// the environment `up` gave it, as `hc server start` does.
    fn new() -> Setup {
        let root = tempfile::tempdir().unwrap();
        let s = Setup {
            root,
            child: std::cell::RefCell::new(None),
        };
        for d in ["bin", "core", "foreign", "run/herdr-core"] {
            fs::create_dir_all(s.path(d)).unwrap();
        }
        common::exe::copy(&std::env::current_exe().unwrap(), &s.path("bin/herdr-core"));
        common::exe::write(
            &s.path("bin/claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        common::exe::write(
            &s.path("bin/hc"),
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'server start' ] || exit 0\n\
                 [ -e '{sock}' ] && exit 0\n\
                 STANDIN_CORE_SOCKET='{sock}' STANDIN_CORE_DIR='{core}' \
                 STANDIN_HOLDS=none STANDIN_ON_STOP=exit MAKIBA_TEST_TRANSPORT=tcp \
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
    fn login_env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.path("home").display().to_string()),
            ("XDG_RUNTIME_DIR", self.path("run").display().to_string()),
            ("XDG_CONFIG_HOME", self.path("config").display().to_string()),
        ]
    }

    /// Start a core with the login environment, as herdr-app's connect does, in `foreign/`,
    /// holding `holds` and doing `on_stop` on `server.stop`; wait until it listens.
    fn start_foreign_core(&self, holds: &str, on_stop: &str, flip: bool) -> u32 {
        let child = Command::new(self.path("bin/herdr-core"))
            .args(["--exact", "stand_in_core", "--ignored", "--test-threads=1"])
            .env_clear()
            .envs(self.login_env())
            .env("STANDIN_CORE_SOCKET", self.socket())
            .env("STANDIN_CORE_DIR", self.path("foreign"))
            .env("STANDIN_HOLDS", holds)
            .env("STANDIN_ON_STOP", on_stop)
            .env("STANDIN_PID_FLIP", if flip { "1" } else { "" })
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        *self.child.borrow_mut() = Some(child);
        self.wait_pid("foreign/pid")
    }

    fn pid(&self, file: &str) -> Option<u32> {
        fs::read_to_string(self.path(file))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|p| *p > 1)
    }

    /// The pid in `file`, once a core wrote it.
    fn wait_pid(&self, file: &str) -> u32 {
        let until = Instant::now() + WATCHDOG;
        while Instant::now() < until {
            if let Some(pid) = self.pid(file) {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("no core wrote {file}");
    }

    /// The pids each `server.stop` reached, in `dir`.
    fn stops(&self, dir: &str) -> Vec<u32> {
        fs::read_to_string(self.path(dir).join("stops"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    /// Whether the core this test started has exited: its child is waited for, within the
    /// watchdog.
    fn foreign_core_exited(&self) -> bool {
        let mut child = self.child.borrow_mut();
        let Some(c) = child.as_mut() else {
            return false;
        };
        let until = Instant::now() + WATCHDOG;
        while Instant::now() < until {
            if c.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// `makiba up --no-secretary` from a login shell of this root, on the stand-in core.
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
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_SHARE_DIR", self.path("share"))
            .env("MAKIBA_PERSON_KEY", self.path("config/person.key"))
            .env("MAKIBA_DOCS_DIR", self.path("docs"))
            .env("MAKIBA_WORKERS_DIR", self.path("workers"))
            .env("MAKIBA_REPOS_DIR", self.path("repos"))
            // A WSL shell: only there `up` prints the app line (Issue 1913).
            .env("WSL_DISTRO_NAME", "Ubuntu")
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
        c.output().unwrap()
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(
            self.path("state/makiba/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The lines of every escalated pending entry of subject `up`.
    fn up_entry_lines(&self) -> Vec<String> {
        let c = self.read();
        let mut q = c
            .prepare("SELECT context_json FROM pending WHERE status = 'escalated'")
            .unwrap();
        let contexts: Vec<String> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        contexts
            .iter()
            .map(|t| serde_json::from_str::<Value>(t).unwrap())
            .filter(|ctx| ctx["subject"] == "up")
            .flat_map(|ctx| {
                ctx["lines"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|l| l.as_str().map(String::from))
            })
            .collect()
    }

    /// The notices of `makiba up` to the secretary.
    fn up_notices(&self) -> Vec<String> {
        let c = self.read();
        let mut q = c
            .prepare(
                "SELECT body FROM messages
                 WHERE recipient = 'secretary' AND kind = 'notice' AND body LIKE 'makiba up:%'",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

impl Drop for Setup {
    /// Every core and a `makibad` an `up` started are ended here.
    fn drop(&mut self) {
        // A child of this test is reaped, or it stays a zombie.
        if let Some(mut child) = self.child.borrow_mut().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for file in [
            "core/pid",
            "foreign/pid",
            "foreign/succ/pid",
            "state/makiba/makibad.lock",
        ] {
            let Some(pid) = self.pid(file) else {
                continue;
            };
            let Ok(pid) = i32::try_from(pid) else {
                continue;
            };
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && !ended(pid as u32) {
                std::thread::sleep(Duration::from_millis(50));
            }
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

/// #1236's refusal of the core `pid`, kept running: the exit code, the words, the entry, no
/// makibad.
fn assert_refused(s: &Setup, out: &Output, pid: u32) {
    let all = said(out);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{all}"
    );
    assert!(err.contains(REFUSED), "the refusal is not said: {all}");
    assert!(err.contains(&format!("(pid {pid})")), "{all}");
    assert!(
        !s.path("state/makiba/makibad.log").exists(),
        "makibad was started: {all}"
    );
    let lines = s.up_entry_lines();
    assert!(
        lines.iter().any(|l| l.contains(REFUSED)),
        "no pending entry of subject up holds the refusal: {lines:?}\n{all}"
    );
    assert!(!ended(pid), "the core {pid} is gone: {all}");
}

#[test]
fn an_empty_core_without_makibas_environment_is_replaced() {
    let s = Setup::new();
    let foreign = s.start_foreign_core("none", "exit", false);
    let out = s.up();
    let all = said(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(s.stops("foreign"), vec![foreign], "{all}");
    assert!(
        s.foreign_core_exited(),
        "the foreign core still runs: {all}"
    );
    let new = s.wait_pid("core/pid");
    assert_ne!(new, foreign, "{all}");
    assert!(!ended(new), "the core up started is gone: {all}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("(pid {foreign})")) && stdout.contains(STOPPED),
        "{all}"
    );
    assert!(stdout.contains("app: to see this organization"), "{all}");
    assert!(stdout.contains("makibad: started"), "{all}");
    assert!(!all.contains(REFUSED), "{all}");
    let notices = s.up_notices();
    assert_eq!(
        notices.iter().filter(|n| n.contains(REPLACED)).count(),
        1,
        "{notices:?}\n{all}"
    );
    assert!(
        s.up_entry_lines().is_empty(),
        "a pending entry of subject up: {:?}\n{all}",
        s.up_entry_lines()
    );
}

#[test]
fn a_core_listing_a_terminal_is_refused_and_kept() {
    let s = Setup::new();
    let foreign = s.start_foreign_core("listed", "exit", false);
    let out = s.up();
    assert_refused(&s, &out, foreign);
    assert!(s.stops("foreign").is_empty(), "{}", said(&out));
}

#[test]
fn a_core_whose_holder_counts_a_terminal_is_refused_and_kept() {
    let s = Setup::new();
    let foreign = s.start_foreign_core("holder", "exit", false);
    let out = s.up();
    assert_refused(&s, &out, foreign);
    assert!(s.stops("foreign").is_empty(), "{}", said(&out));
}

#[test]
fn a_core_another_client_starts_in_its_place_is_refused_after_one_stop() {
    let s = Setup::new();
    let foreign = s.start_foreign_core("none", "successor", false);
    let out = s.up();
    let all = said(&out);
    assert_eq!(s.stops("foreign"), vec![foreign], "{all}");
    let successor = s.wait_pid("foreign/succ/pid");
    assert_refused(&s, &out, successor);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(IN_ITS_PLACE), "{all}");
    assert!(err.contains(&format!("(pid {foreign})")), "{all}");
    assert!(s.stops("foreign/succ").is_empty(), "{all}");
    assert!(s.stops("core").is_empty(), "{all}");
}

#[test]
fn a_core_that_names_another_pid_on_the_stop_connection_is_not_stopped() {
    let s = Setup::new();
    let foreign = s.start_foreign_core("none", "exit", true);
    let out = s.up();
    assert_refused(&s, &out, foreign);
    assert!(s.stops("foreign").is_empty(), "{}", said(&out));
}
