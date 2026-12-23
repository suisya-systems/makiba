//! Issue 2737: started from a Mac's desktop, the base's core comes from a one-shot launchd job. Its
//! process shows launchd's environment, while its programs get the one the core was handed. `makiba
//! up` read the process alone, so it stopped such a core, started it again and refused it. Now it
//! asks the core what its programs get where the process does not show makiba's environment. A core
//! whose programs lack it is refused as before (Issue 1236) or, empty, replaced once (Issue 1259);
//! so is one that gives no answer that counts.
//!
//! The core is a stand-in on the test transport (Issue 945) in a process of its own, with `PATH` and
//! `HOME` alone as a launchd job has them (`Shown::Launchd`): this test binary, copied as
//! `herdr-core` and run as its test `stand_in_core`. It answers `machine.exec` by running
//! the program it is given as a child with the environment kept in a file, which the stand-in `hc`
//! wrote from its own at `server start`. No desktop session and no launchd is needed. Waits are on
//! files and on a process's end; their times are watchdogs only.

mod common;

use common::makibad;
use makiba::base::process::Variables;
use makiba::base::version::PINNED;
use makiba::base::{self, CoreEnvironment};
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

/// The words of Issue 1236's refusal.
const REFUSED: &str = "does not carry the environment `makiba up` gives the core";
/// The words added where the core did not tell what its programs get.
const NOT_TOLD: &str = "asked what its programs get, the core gave no answer that counts";
/// The words `up` prints once it stopped an empty core (Issue 1259).
const STOPPED: &str = "held no terminal when read; `up` stopped it and starts the base again";
/// The words of the notice of that (Issue 1259).
const REPLACED: &str =
    "held no terminal when read, so makiba up stopped it and started the base again";

/// Standard base64, as the base answers a program's output.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for three in bytes.chunks(3) {
        let n = three.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - three.len()));
        for i in 0..4 {
            out.push(if i <= three.len() {
                DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// The environment kept in the file `kept`, as `env -0` wrote it.
fn kept_environment(kept: &Path) -> Vec<(String, String)> {
    String::from_utf8(fs::read(kept).unwrap())
        .unwrap()
        .split('\0')
        .filter_map(|w| w.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The answer of `machine.exec` to `r`: the program really runs, as a child of the core, with the
/// environment the core was handed. `answers` breaks the answer in one way.
fn exec(r: &Value, dir: &Path, answers: &str) -> Value {
    let argv: Vec<&str> = r["params"]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let out = Command::new(argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(kept_environment(&dir.join("handed")))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut stdout = out.stdout;
    if answers == "cut" {
        stdout.truncate(stdout.len() - 1);
    }
    json!({"code": if answers == "code" { 1 } else { 0 }, "signal": null, "ms": 1,
           "stdout": base64(&stdout), "stderr": "",
           "timed_out": answers == "timed_out", "truncated": answers == "truncated"})
}

/// The stand-in core, when this binary runs as it (`STANDIN_CORE_SOCKET` and `STANDIN_CORE_DIR`
/// set); otherwise nothing, and it passes (the acceptance check takes no ignored test).
/// `STANDIN_HOLDS`: `none` or `listed` (one terminal). `STANDIN_ANSWERS`:
/// how `machine.exec` is answered: `whole`, broken as `exec` says, or `error`. `STANDIN_PID_FLIP=1`:
/// `server.status` names another pid from its third answer on: `up` reads the first two before it
/// asks, the second to find the process it judges. It appends its pid to
/// `<dir>/pids` and `<dir>/stops`, a line to `<dir>/asked` for each `machine.exec`, and exits after
/// 120 s.
#[test]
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
    let (listed, answers) = (var("STANDIN_HOLDS") == "listed", var("STANDIN_ANSWERS"));
    let flip = var("STANDIN_PID_FLIP") == "1";
    let dir = PathBuf::from(dir);
    let listener = common::stand_in::listen(Path::new(&socket));
    let pid = std::process::id();
    append(&dir.join("pids"), pid);
    // The `server.status` requests answered so far.
    let count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (dir, socket, answers, count) =
            (dir.clone(), socket.clone(), answers.clone(), count.clone());
        std::thread::spawn(move || {
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { return };
                let Ok(r) = serde_json::from_str::<Value>(&line) else {
                    return;
                };
                let method = r["method"].as_str().unwrap_or_default().to_string();
                let live = u64::from(listed);
                let result = match method.as_str() {
                    "hello" => json!({"version": PINNED, "generation": 1}),
                    "server.status" => {
                        let nth = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let named = if flip && nth > 1 {
                            pid + 1_000_000
                        } else {
                            pid
                        };
                        json!({"version": PINNED, "pid": named, "uptime_ms": 1, "live": live,
                               "finished": 0, "holders": []})
                    }
                    "terminal.list" if listed => json!({"terminals": [{"address": "t1",
                        "name": "t1", "labels": {}, "state": "live", "argv": ["sh"], "cwd": "/"}]}),
                    "terminal.list" => json!({"terminals": []}),
                    "events.subscribe" => json!({"seq": 0, "terminals": []}),
                    "machine.exec" => {
                        append(&dir.join("asked"), pid);
                        if answers == "error" {
                            Value::Null
                        } else {
                            exec(&r, &dir, &answers)
                        }
                    }
                    "server.stop" => {
                        append(&dir.join("stops"), pid);
                        json!({"stopped": true})
                    }
                    _ => Value::Null,
                };
                let reply = if result.is_null() {
                    json!({"jsonrpc": "2.0", "id": r["id"],
                           "error": {"code": -32601, "message": "not in this stand-in"}})
                } else {
                    json!({"jsonrpc": "2.0", "id": r["id"], "result": result})
                };
                if writeln!(writer, "{reply}").is_err() {
                    return;
                }
                if method == "events.subscribe" {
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

/// One line of `pid` more in the file at `path`.
fn append(path: &Path, pid: u32) {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{pid}").unwrap();
}

/// What the core's own process shows.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    /// `PATH` and `HOME` alone, as the process of a launchd job does.
    Launchd,
    /// What it was handed, as a core started directly does.
    Handed,
}

struct Setup {
    root: tempfile::TempDir,
    /// The core this test started itself.
    child: std::cell::RefCell<Option<Child>>,
}

impl Setup {
    /// The stand-in `hc` starts a core on `server start` when none is there, handing it the
    /// environment `up` gave `hc`; the core's process shows it as `shown` says.
    fn new(shown: Shown) -> Setup {
        let s = Setup {
            root: tempfile::tempdir().unwrap(),
            child: std::cell::RefCell::new(None),
        };
        for d in ["bin", "core", "foreign", "run/herdr-core"] {
            fs::create_dir_all(s.path(d)).unwrap();
        }
        common::exe::copy(&std::env::current_exe().unwrap(), &s.path("bin/herdr-core"));
        let (a, b, c) = makiba::agents::version::LOWEST;
        common::exe::write(
            &s.path("bin/claude"),
            format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
        );
        let clean = match shown {
            Shown::Launchd => "env -i PATH=/usr/bin:/bin HOME=/",
            Shown::Handed => "env",
        };
        common::exe::write(
            &s.path("bin/hc"),
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'server start' ] || exit 0\n\
                 [ -e '{sock}' ] && exit 0\n\
                 env -0 > '{core}/handed'\n\
                 {clean} STANDIN_CORE_SOCKET='{sock}' STANDIN_CORE_DIR='{core}' \
                 STANDIN_ANSWERS=whole {var}={val} \
                 nohup '{exe}' --exact stand_in_core --nocapture --test-threads=1 \
                 </dev/null >/dev/null 2>&1 &\n\
                 i=0\nwhile [ ! -s '{core}/pids' ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done\n\
                 exit 0\n",
                sock = s.socket().display(),
                core = s.path("core").display(),
                exe = s.path("bin/herdr-core").display(),
                var = common::stand_in::ENV.0,
                val = common::stand_in::ENV.1,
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

    /// Another client starts a core through launchd from the person's login environment: neither
    /// its process nor its programs have makiba's. Its pid, once it listens.
    fn start_foreign_core(&self, holds: &str, answers: &str, flip: bool) -> u32 {
        let config = self.path("config");
        fs::write(
            self.path("foreign/handed"),
            format!("PATH=/usr/bin:/bin\0XDG_CONFIG_HOME={}\0", config.display()),
        )
        .unwrap();
        let child = Command::new(self.path("bin/herdr-core"))
            .args(["--exact", "stand_in_core", "--test-threads=1"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/")
            .env("STANDIN_CORE_SOCKET", self.socket())
            .env("STANDIN_CORE_DIR", self.path("foreign"))
            .env("STANDIN_HOLDS", holds)
            .env("STANDIN_ANSWERS", answers)
            .env("STANDIN_PID_FLIP", if flip { "1" } else { "" })
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        *self.child.borrow_mut() = Some(child);
        let until = Instant::now() + WATCHDOG;
        while self.pids("foreign/pids").is_empty() {
            assert!(Instant::now() < until, "the foreign core does not listen");
            std::thread::sleep(Duration::from_millis(50));
        }
        pid
    }

    /// The pids in `file`, one a line; none when it is not there.
    fn pids(&self, file: &str) -> Vec<u32> {
        fs::read_to_string(self.path(file))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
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
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .output()
            .unwrap()
    }

    /// Every text of a query on the ledger that answers one column.
    fn texts(&self, sql: &str) -> Vec<String> {
        let c = Connection::open_with_flags(
            self.path("state/makiba/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut q = c.prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The context of every escalated pending entry `makiba up` wrote for a failure.
    fn up_entries(&self) -> Vec<String> {
        self.texts(
            "SELECT context_json FROM pending WHERE status = 'escalated'
             AND json_extract(context_json, '$.subject') = 'up'",
        )
    }

    fn up_notices(&self) -> Vec<String> {
        self.texts(
            "SELECT body FROM messages
             WHERE recipient = 'secretary' AND kind = 'notice' AND body LIKE 'makiba up:%'",
        )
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
        for file in ["core/pids", "state/makiba/makibad.lock"] {
            for pid in self.pids(file) {
                let Some(target) = i32::try_from(pid).ok().filter(|p| *p > 1) else {
                    continue;
                };
                // SAFETY: a signal to a process this test started.
                unsafe { libc::kill(target, libc::SIGTERM) };
                let until = Instant::now() + Duration::from_secs(10);
                while Instant::now() < until && base::process::exe(pid).is_some() {
                    std::thread::sleep(Duration::from_millis(50));
                }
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

/// The core `pid` is refused as Issue 1236 says and kept: the exit code, the words, the entry, no
/// makibad, no `server.stop`.
fn assert_refused_and_kept(s: &Setup, out: &Output, pid: u32) {
    let all = said(out);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{all}"
    );
    assert!(all.contains(REFUSED), "{all}");
    assert!(all.contains(&format!("(pid {pid})")), "{all}");
    assert!(!s.path("state/makiba/makibad.log").exists(), "{all}");
    assert!(s.pids("foreign/stops").is_empty(), "{all}");
    assert!(base::process::exe(pid).is_some(), "the core is gone: {all}");
    let entries = s.up_entries();
    assert!(
        entries.iter().any(|e| e.contains(REFUSED)),
        "{entries:?}\n{all}"
    );
}

#[test]
fn a_core_from_launchd_whose_programs_get_makibas_environment_is_kept() {
    let s = Setup::new(Shown::Launchd);
    let out = s.up();
    let all = said(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(all.contains("makibad: started"), "{all}");
    let core = s.pids("core/pids");
    // Its own process does not show the environment, so this is the case of the Issue.
    let shown = base::process::environment(core[0]).unwrap();
    assert!(
        !shown.iter().any(|(k, _)| k == b"MAKIBA_PERSON_KEY"),
        "{shown:?}"
    );
    let again = s.up();
    let all = format!("{all}{}", said(&again));
    assert_eq!(again.status.code(), Some(0), "{all}");
    for words in [REFUSED, STOPPED, NOT_TOLD, "was not checked"] {
        assert!(!all.contains(words), "{words:?}: {all}");
    }
    assert_eq!(s.pids("core/pids"), core, "another core was started: {all}");
    assert!(s.pids("core/stops").is_empty(), "{all}");
    assert!(s.up_entries().is_empty(), "{:?}", s.up_entries());
    assert!(
        s.up_notices().iter().all(|n| !n.contains(REPLACED)),
        "{all}"
    );
}

#[test]
fn a_core_from_launchd_whose_programs_lack_it_is_refused_and_kept() {
    let s = Setup::new(Shown::Launchd);
    let foreign = s.start_foreign_core("listed", "whole", false);
    let out = s.up();
    assert_refused_and_kept(&s, &out, foreign);
    let all = said(&out);
    // The gaps are those of its programs: its process shows no `XDG_CONFIG_HOME` at all.
    for gap in [
        format!(
            "XDG_CONFIG_HOME is {}, not {}",
            s.path("config").display(),
            s.path("config/makiba/base").display()
        ),
        "MAKIBA_PERSON_KEY is not set".to_string(),
        "MAKIBA_GATE_KEY is not set".to_string(),
    ] {
        assert!(all.contains(&gap), "{gap:?}: {all}");
    }
    assert!(!all.contains(NOT_TOLD), "{all}");
}

#[test]
fn an_empty_core_whose_programs_lack_it_is_replaced_by_one_from_launchd() {
    let s = Setup::new(Shown::Launchd);
    let foreign = s.start_foreign_core("none", "whole", false);
    let out = s.up();
    let all = said(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(s.pids("foreign/stops"), [foreign], "{all}");
    assert!(all.contains(STOPPED), "{all}");
    assert!(all.contains("makibad: started"), "{all}");
    assert!(!all.contains(REFUSED), "{all}");
    assert_eq!(s.pids("core/pids").len(), 1, "{all}");
    assert!(s.pids("core/stops").is_empty(), "{all}");
    let notices = s.up_notices();
    assert_eq!(
        notices.iter().filter(|n| n.contains(REPLACED)).count(),
        1,
        "{notices:?}"
    );
    assert!(s.up_entries().is_empty(), "{:?}", s.up_entries());
}

#[test]
fn a_core_that_gives_no_answer_that_counts_is_refused_and_says_so() {
    for answers in ["error", "code", "timed_out", "truncated", "cut"] {
        let s = Setup::new(Shown::Launchd);
        let foreign = s.start_foreign_core("listed", answers, false);
        let out = s.up();
        assert_refused_and_kept(&s, &out, foreign);
        let all = said(&out);
        assert_eq!(s.pids("foreign/asked"), [foreign], "{answers}: {all}");
        assert!(all.contains(NOT_TOLD), "{answers}: {all}");
    }
}

#[test]
fn a_core_that_names_another_pid_is_not_asked() {
    let s = Setup::new(Shown::Launchd);
    let foreign = s.start_foreign_core("listed", "whole", true);
    let out = s.up();
    let all = said(&out);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{all}"
    );
    assert!(all.contains(REFUSED), "{all}");
    assert!(
        all.contains("another process answers at its socket"),
        "{all}"
    );
    assert!(s.pids("foreign/asked").is_empty(), "{all}");
    assert!(base::process::exe(foreign).is_some(), "{all}");
}

#[test]
fn a_core_whose_process_shows_makibas_environment_is_not_asked() {
    let s = Setup::new(Shown::Handed);
    let out = s.up();
    let all = said(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert_eq!(s.pids("core/pids").len(), 1, "{all}");
    assert!(s.pids("core/asked").is_empty(), "{all}");
}

/// What `up` does where the system shows nothing of the core's process (macOS alone answers so)
/// and the core answers `asked`.
fn up_on_nothing_shown(
    asked: Result<Variables, String>,
) -> Result<Option<String>, (ErrorKind, String)> {
    let own = CoreEnvironment::Withheld { pid: 42 };
    let found = base::or_as_programs_get(own, |pid| {
        assert_eq!(pid, 42);
        asked
    });
    makiba::up::judged("s1", found, None)
}

#[test]
fn a_core_whose_process_shows_nothing_is_judged_by_what_its_programs_get() {
    use makiba::cli;
    use std::os::unix::ffi::OsStringExt;
    let whole: Variables = [
        ("XDG_CONFIG_HOME", cli::base_config_home()),
        ("MAKIBA_PERSON_KEY", cli::person_key_path()),
        ("MAKIBA_APPROVAL_KEY", cli::approval_key_path()),
        ("MAKIBA_OPERATOR_KEY", cli::operator_key_path()),
        ("MAKIBA_GATE_KEY", cli::gate_key_path()),
    ]
    .into_iter()
    .map(|(name, path)| {
        let path = std::path::absolute(path).unwrap();
        (name.into(), path.into_os_string().into_vec())
    })
    .collect();
    // Carried: `up` goes on, and says nothing of a check left out.
    assert_eq!(up_on_nothing_shown(Ok(whole)), Ok(None));
    let (kind, why) = up_on_nothing_shown(Ok(Vec::new())).unwrap_err();
    assert_eq!(kind, ErrorKind::Unavailable, "{why}");
    assert!(why.contains(REFUSED), "{why}");
    let line = up_on_nothing_shown(Err("no answer".into())).unwrap();
    assert!(line.expect("a line to print").contains("was not checked"));
}

/// The case on the base's own Unix socket, which a worker's sandbox refuses (Issue 945).
mod unix_socket {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// On the real base only: a program it runs with no terminal has the core's environment.
    #[test]
    fn the_real_base_runs_a_program_with_the_environment_of_its_core() {
        if !common::real_wanted() {
            return;
        }
        let fixture = common::base();
        let place = fixture.place.clone().expect("a real base has a place");
        let hc = std::env::var_os("HC_BIN").unwrap_or_else(|| "hc".into());
        let mut start = Command::new(hc);
        for v in base::TERMINAL_VARS {
            start.env_remove(v);
        }
        let started = start
            .args(["server", "start"])
            .env("HC_SESSION", &place.session)
            .env("XDG_CONFIG_HOME", &place.config_home)
            .env("XDG_STATE_HOME", &place.state_home)
            .env("XDG_RUNTIME_DIR", &place.runtime_dir)
            .output()
            .unwrap();
        assert!(started.status.success(), "{started:?}");
        let socket = place
            .runtime_dir
            .join("herdr-core")
            .join(format!("{}.sock", place.session));
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(WATCHDOG)).unwrap();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "machine.exec",
            "params": {"argv": ["/bin/sh", "-c", "printf %s \"$XDG_CONFIG_HOME\""], "cwd": "/",
                       "timeout": 5}});
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        let said = &reply["result"];
        assert_eq!(said["code"], 0, "{reply}");
        assert_eq!(said["timed_out"], false, "{reply}");
        assert_eq!(said["truncated"], false, "{reply}");
        let want = base64(place.config_home.to_str().unwrap().as_bytes());
        assert_eq!(said["stdout"], want.as_str(), "{reply}");
    }
}
