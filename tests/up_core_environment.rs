//! Issue 1236 (follow-up of Issue 1229): `makiba up` starts the base's core with the environment
//! its programs inherit (`XDG_CONFIG_HOME` set to makiba's base folder and the four key paths),
//! but `hc server start` leaves a core that already runs as it is. A core another client started
//! (herdr-app's connect, with the login environment), found running or started between `up`'s
//! probe and its `hc server start`, must not pass silently: `up` refuses, with a notice and a
//! pending entry, before it resumes a run or starts makibad, and does not stop the core. A core
//! that `up`'s own `hc server start` started passes.
//!
//! The core is a stand-in on the test transport (Issue 945) in a process of its own: this test
//! binary, copied as `herdr-core` and run as its ignored test `stand_in_core`, which publishes its
//! endpoint file at the base's socket of session `makiba` under a temporary `XDG_RUNTIME_DIR`,
//! answers `hello` with the pinned version and `server.status` with its own pid, and writes its
//! pid to a file. `hc` and `claude` are stand-in scripts. Waits are on files; their times are
//! watchdogs only.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::spec::ErrorKind;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A hang watchdog for a file to appear, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(30);

/// The words of the refusal that every case of a foreign core shows.
const REFUSED: &str = "does not carry the environment `makiba up` gives the core";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// The stand-in core, when this binary runs as it (`STANDIN_CORE_SOCKET` and `STANDIN_CORE_DIR`
/// set); otherwise nothing. It listens on the test transport at the socket, writes its pid to
/// `STANDIN_CORE_DIR/pid`, answers `hello`, `server.status` (its own pid) and `terminal.list`
/// (none), anything else with an error, and exits after 120 s.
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
    let listener = common::stand_in::listen(Path::new(&socket));
    let pid = std::process::id();
    let tmp = Path::new(&dir).join("pid.tmp");
    fs::write(&tmp, pid.to_string()).unwrap();
    fs::rename(&tmp, Path::new(&dir).join("pid")).unwrap();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        std::thread::spawn(move || {
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { return };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(r) = serde_json::from_str::<Value>(&line) else {
                    return;
                };
                let reply = match r["method"].as_str().unwrap_or_default() {
                    "hello" => json!({"jsonrpc": "2.0", "id": r["id"],
                        "result": {"version": PINNED, "generation": 1}}),
                    "server.status" => json!({"jsonrpc": "2.0", "id": r["id"],
                        "result": {"version": PINNED, "pid": pid, "holders": []}}),
                    "terminal.list" => json!({"jsonrpc": "2.0", "id": r["id"],
                        "result": {"terminals": []}}),
                    _ => json!({"jsonrpc": "2.0", "id": r["id"],
                        "error": {"code": -32601, "message": "not in this stand-in"}}),
                };
                if writeln!(writer, "{reply}").is_err() {
                    return;
                }
            }
        });
    }
}

/// How the stand-in `hc` starts the core on `server start` when none runs.
#[derive(Clone, Copy)]
enum Start {
    /// With the environment `up` gave `hc`, as `hc server start` does.
    Inherited,
    /// With a login environment, as another client that started one meanwhile leaves it.
    Login,
}

struct Setup {
    root: tempfile::TempDir,
    /// The core this test started itself, waited for when it ends.
    child: std::cell::RefCell<Option<std::process::Child>>,
}

impl Setup {
    fn new(start: Start) -> Setup {
        let root = tempfile::tempdir().unwrap();
        let s = Setup {
            root,
            child: std::cell::RefCell::new(None),
        };
        for d in ["bin", "core", "run/herdr-core"] {
            fs::create_dir_all(s.path(d)).unwrap();
        }
        common::exe::copy(&std::env::current_exe().unwrap(), &s.path("bin/herdr-core"));
        common::exe::write(
            &s.path("bin/claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        let launch = match start {
            Start::Inherited => String::new(),
            Start::Login => format!("env -i {} ", s.login_env_words()),
        };
        common::exe::write(
            &s.path("bin/hc"),
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'server start' ] || exit 0\n\
                 [ -e '{sock}' ] && exit 0\n\
                 {launch}STANDIN_CORE_SOCKET='{sock}' STANDIN_CORE_DIR='{core}' \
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
    fn login_env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.path("home").display().to_string()),
            ("XDG_RUNTIME_DIR", self.path("run").display().to_string()),
            ("XDG_CONFIG_HOME", self.path("config").display().to_string()),
        ]
    }

    fn login_env_words(&self) -> String {
        self.login_env()
            .iter()
            .map(|(k, v)| format!("{k}='{v}'"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Start the core with the login environment, as herdr-app's connect does, and wait for it.
    fn start_core_as_another_client(&self) {
        let child = Command::new(self.path("bin/herdr-core"))
            .args(["--exact", "stand_in_core", "--ignored", "--test-threads=1"])
            .env_clear()
            .envs(self.login_env())
            .env("STANDIN_CORE_SOCKET", self.socket())
            .env("STANDIN_CORE_DIR", self.path("core"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        *self.child.borrow_mut() = Some(child);
        self.core_pid();
    }

    fn pid(&self, file: &str) -> Option<i32> {
        fs::read_to_string(self.path(file))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    /// The stand-in core's pid, once it listens.
    fn core_pid(&self) -> i32 {
        let until = Instant::now() + WATCHDOG;
        while Instant::now() < until {
            if let Some(pid) = self.pid("core/pid") {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the stand-in core wrote no pid");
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
    /// The stand-in core and a `makibad` an `up` started are ended here.
    fn drop(&mut self) {
        // A child of this test is reaped, or it stays a zombie that `kill(pid, 0)` still finds.
        if let Some(mut child) = self.child.borrow_mut().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for file in ["core/pid", "state/makiba/makibad.lock"] {
            let Some(pid) = self.pid(file).filter(|p| *p > 1) else {
                continue;
            };
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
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

/// What every refusal of a core without makiba's environment shows: the exit code, the core's
/// pid, the gaps, the way out, the notice and the entry, no makibad, and the core left running.
fn assert_refused(s: &Setup, out: &Output) {
    let all = said(out);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{all}"
    );
    let pid = s.core_pid();
    let base = s.path("config/makiba/base");
    for part in [
        REFUSED.to_string(),
        format!("(pid {pid})"),
        "MAKIBA_PERSON_KEY is not set".to_string(),
        "MAKIBA_GATE_KEY is not set".to_string(),
        format!(
            "XDG_CONFIG_HOME is {}, not {}",
            s.path("config").display(),
            base.display()
        ),
        "down --stop-base".to_string(),
    ] {
        assert!(err.contains(&part), "{part:?} is not said: {all}");
    }
    assert!(
        !s.path("state/makiba/makibad.log").exists(),
        "makibad was started: {all}"
    );
    assert!(!all.contains("makibad: started"), "{all}");
    assert!(!all.contains("resumed:"), "{all}");
    let lines = s.up_entry_lines();
    assert!(
        lines.iter().any(|l| l.contains(REFUSED)),
        "no pending entry of subject up holds the refusal: {lines:?}\n{all}"
    );
    assert!(
        !s.up_notices().is_empty(),
        "no notice of makiba up to the secretary: {all}"
    );
    // `up` never stops a core.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "the core is gone: {all}");
}

#[test]
fn a_core_started_without_makibas_environment_is_refused() {
    let s = Setup::new(Start::Inherited);
    s.start_core_as_another_client();
    let out = s.up();
    assert_refused(&s, &out);
}

#[test]
fn a_core_started_during_up_without_makibas_environment_is_refused() {
    let s = Setup::new(Start::Login);
    let out = s.up();
    assert_refused(&s, &out);
}

#[test]
fn a_core_makiba_up_started_is_not_refused() {
    let s = Setup::new(Start::Inherited);
    let out = s.up();
    let all = said(&out);
    s.core_pid();
    assert!(!all.contains(REFUSED), "{all}");
    assert!(!all.contains("was not checked"), "{all}");
    // `up` went past the check: the app's line is printed right after it.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("app: to see this organization"),
        "{all}"
    );
}
