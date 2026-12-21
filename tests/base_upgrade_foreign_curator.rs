//! Issue 955 (follow-up of Issue 553; docs/design/base-upgrade.md S2): another organization's
//! curator in the session does not refuse `makiba base upgrade`. S2 lists it as "another
//! organization's curator", the question is asked, and the person's "y" ends it with the stop of
//! the core; makiba never ends it by name.
//!
//! The stand-ins are those of tests/base_upgrade.rs, trimmed to this case: `claude` is a script,
//! the releases are `file://` folders whose archives hold a `herdr-core` script, the installed base
//! is `<root>/inst/bin/herdr-core` with `hc` a link to it, and the core of the session is a thread
//! on the test transport. Unlike that file's core, this one records the terminal a `terminal.kill`
//! or `terminal.rm` names, marks a `terminal.list` with no labels (the session-wide inventory), and
//! ends every terminal at `server.stop`, as a real core's stop does.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

fn older() -> String {
    let p: Vec<u64> = PINNED.split('.').map(|x| x.parse().unwrap()).collect();
    match (p[0], p[1], p[2]) {
        (a, b, c) if c > 0 => format!("{a}.{b}.{}", c - 1),
        (a, b, _) if b > 0 => format!("{a}.{}.0", b - 1),
        (a, _, _) => format!("{}.0.0", a - 1),
    }
}

fn wait_for(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn lines(p: &Path) -> Vec<String> {
    fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

// ---- the stand-in core ---------------------------------------------------------------------

#[derive(Default)]
struct CoreState {
    /// The version it answers with while it listens; `None` while it is down.
    version: Option<String>,
    /// Bumped at every start and stop: an acceptor of an older life ends.
    life: u64,
    terminals: Vec<Value>,
    /// Every method called (`terminal.kill <id>`, `terminal.rm <id>`, `terminal.list *` for a
    /// list with no labels), and `BIND <version>` / `STOPPED` at each start and stop.
    log: Vec<String>,
    subscribers: Vec<TcpStream>,
}

#[derive(Clone)]
struct Core {
    socket: PathBuf,
    state: Arc<Mutex<CoreState>>,
}

impl Core {
    /// The core of session `makiba` under `<root>/run`, listening at once with `version`, and
    /// started again with the version of each new line of `start.rec` while it is down.
    fn start(root: &Path, version: &str) -> Core {
        let dir = root.join("run/herdr-core");
        fs::create_dir_all(&dir).unwrap();
        let core = Core {
            socket: dir.join("makiba.sock"),
            state: Arc::new(Mutex::new(CoreState::default())),
        };
        core.bind(version);
        let rec = root.join("start.rec");
        let seen = lines(&rec).len();
        let watcher = core.clone();
        std::thread::spawn(move || {
            let mut seen = seen;
            loop {
                std::thread::sleep(Duration::from_millis(20));
                let all = lines(&rec);
                for line in all.iter().skip(seen) {
                    let down = watcher.state.lock().unwrap().version.is_none();
                    if down && let Some(v) = line.split_whitespace().nth(1) {
                        watcher.bind(v);
                    }
                }
                seen = all.len();
            }
        });
        core
    }

    fn bind(&self, version: &str) {
        let _ = fs::remove_file(&self.socket);
        let listener = common::stand_in::listen(&self.socket);
        let life = {
            let mut s = self.state.lock().unwrap();
            s.version = Some(version.to_string());
            s.life += 1;
            s.log.push(format!("BIND {version}"));
            s.life
        };
        let core = self.clone();
        std::thread::spawn(move || {
            loop {
                if core.state.lock().unwrap().life != life {
                    return;
                }
                match listener.try_accept() {
                    Some(stream) => {
                        let core = core.clone();
                        std::thread::spawn(move || core.serve(stream));
                    }
                    None => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
    }

    fn serve(&self, stream: TcpStream) {
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let Ok(r) = serde_json::from_str::<Value>(&line) else {
                return;
            };
            line.clear();
            let method = r["method"].as_str().unwrap_or("").to_string();
            let mut stop = false;
            let result = {
                let mut s = self.state.lock().unwrap();
                let Some(version) = s.version.clone() else {
                    return;
                };
                let named = r["params"]["terminal"].as_str().unwrap_or("").to_string();
                match method.as_str() {
                    "terminal.kill" | "terminal.rm" => s.log.push(format!("{method} {named}")),
                    "terminal.list" if r["params"]["labels"].is_null() => {
                        s.log.push("terminal.list *".into())
                    }
                    _ => s.log.push(method.clone()),
                }
                match method.as_str() {
                    "hello" => Some(json!({"version": version})),
                    "terminal.list" => {
                        let want = r["params"]["labels"].as_object().cloned();
                        let items: Vec<Value> = s
                            .terminals
                            .iter()
                            .filter(|t| {
                                want.as_ref().is_none_or(|w| {
                                    w.iter().all(|(k, v)| t["labels"].get(k) == Some(v))
                                })
                            })
                            .cloned()
                            .collect();
                        Some(json!({"terminals": items}))
                    }
                    "terminal.kill" => Some(json!({})),
                    "terminal.rm" => {
                        s.terminals.retain(|t| t["id"] != named.as_str());
                        Some(json!({}))
                    }
                    "server.stop" => {
                        stop = true;
                        Some(json!({}))
                    }
                    "events.subscribe" => {
                        let reply = json!({"jsonrpc": "2.0", "id": r["id"],
                            "result": {"seq": 0, "terminals": s.terminals}});
                        let _ = writeln!(writer, "{reply}");
                        s.subscribers.push(writer.try_clone().unwrap());
                        None
                    }
                    _ => None,
                }
            };
            let reply = match (&result, method.as_str()) {
                (Some(v), _) => json!({"jsonrpc": "2.0", "id": r["id"], "result": v}),
                (None, "events.subscribe") => continue,
                (None, _) => json!({"jsonrpc": "2.0", "id": r["id"],
                    "error": {"code": -32601, "message": "not in this stand-in"}}),
            };
            let _ = writeln!(writer, "{reply}");
            if stop {
                self.stop();
                return;
            }
        }
    }

    /// The core stops, and every terminal of it ends.
    fn stop(&self) {
        let mut s = self.state.lock().unwrap();
        s.version = None;
        s.life += 1;
        s.terminals.clear();
        s.log.push("STOPPED".into());
        for c in s.subscribers.drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
        let _ = fs::remove_file(&self.socket);
    }

    fn add(&self, id: &str, name: &str, labels: Value) {
        self.state
            .lock()
            .unwrap()
            .terminals
            .push(json!({"id": id, "name": name, "labels": labels, "status": "idle"}));
    }

    fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }

    fn has(&self, id: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .terminals
            .iter()
            .any(|t| t["id"] == id)
    }
}

// ---- the pseudo-terminal -------------------------------------------------------------------

/// (master, slave) of a new pseudo-terminal, neither inherited by a program another test starts.
fn pty() -> (File, File) {
    let (mut m, mut s) = (0, 0);
    // SAFETY: openpty(3) with no name, termios or size; it fills both descriptors.
    let r = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(r, 0, "openpty");
    for fd in [m, s] {
        // SAFETY: fcntl(2) on a descriptor this process owns.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both descriptors were just opened and are owned by nothing else.
    unsafe { (File::from_raw_fd(m), File::from_raw_fd(s)) }
}

/// A running `makiba base upgrade`: its output so far, and the terminal to answer it on.
struct Verb {
    child: Child,
    master: File,
    out: Arc<Mutex<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl Verb {
    fn said(&self) -> String {
        self.out.lock().unwrap().clone()
    }

    /// Wait until the question is shown; false if the verb ended first.
    fn wait_question(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until {
            if self.said().contains("[y/N]") {
                return true;
            }
            if self.child.try_wait().unwrap().is_some() {
                // Let the readers take the rest of the output.
                std::thread::sleep(Duration::from_millis(100));
                return self.said().contains("[y/N]");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no question after 120 s: {}", self.said());
    }

    fn answer(&mut self, a: &str) {
        self.master.write_all(format!("{a}\n").as_bytes()).unwrap();
        self.master.flush().unwrap();
    }

    /// Wait for the end; its exit code and everything it said.
    fn finish(mut self) -> (Option<i32>, String) {
        let until = Instant::now() + Duration::from_secs(180);
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            if Instant::now() > until {
                let _ = self.child.kill();
                panic!("makiba base upgrade did not end: {}", self.said());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
        (status.code(), self.said())
    }
}

// ---- the setup -----------------------------------------------------------------------------

/// The script a release of `version` holds as its `herdr-core`; its `server start` records
/// `<its path> <version>` in `rec`, `<root>/start.rec`, and returns once the session's socket
/// listens, as a real start does (up to 10 s).
fn core_script(rec: &Path, version: &str) -> String {
    let sockets = rec.with_file_name("run").join("herdr-core");
    format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
         \x20 --version) echo \"herdr-core {version}\" ;;\n\
         \x20 server)\n\
         \x20   if [ \"$2\" = start ]; then\n\
         \x20     echo \"$(readlink -f \"$0\") {version}\" >> {rec}\n\
         \x20     n=0\n\
         \x20     while [ ! -e {sockets}/\"${{HC_SESSION:-makiba}}\".sock ] && [ $n -lt 200 ]; do sleep 0.05; n=$((n+1)); done\n\
         \x20   fi ;;\n\
         esac\n",
        rec = rec.display(),
        sockets = sockets.display()
    )
}

fn sha256(p: &Path) -> String {
    let out = Command::new("sha256sum").arg(p).output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)[..64].to_string()
}

/// A release of `version` at `<root>/releases/core/<version>`, its archive holding `script` as
/// `herdr-core`.
fn release(root: &Path, version: &str, script: &str) {
    let src = root.join(format!("src-{version}"));
    let dir = root.join("releases/core").join(version);
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(src.join("herdr-core"), script).unwrap();
    let archive = dir.join("herdr-core.tar.gz");
    let status = Command::new("tar")
        .arg("czf")
        .arg(&archive)
        .arg("-C")
        .arg(&src)
        .arg("herdr-core")
        .status()
        .unwrap();
    assert!(status.success());
    let sha = sha256(&archive);
    let targets: serde_json::Map<String, Value> = [
        "linux-x86_64",
        "linux-aarch64",
        "macos-aarch64",
        "macos-x86_64",
    ]
    .iter()
    .map(|t| {
        (
            t.to_string(),
            json!({"url": format!("file://{}", archive.display()), "sha256": sha}),
        )
    })
    .collect();
    fs::write(
        dir.join("manifest.json"),
        json!({"targets": targets}).to_string(),
    )
    .unwrap();
}

/// An older core running and an older file installed, with the releases of PINNED and the older
/// version to fetch.
struct Setup {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    core: Core,
}

impl Setup {
    fn new() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let (a, b, c) = makiba::agents::version::LOWEST;
        common::exe::write(
            &bin.join("claude"),
            format!("#!/bin/sh\necho '{a}.{b}.{c} (Claude Code)'\n"),
        );
        let rec = root.join("start.rec");
        let old = older();
        for v in [PINNED, old.as_str()] {
            release(&root, v, &core_script(&rec, v));
        }
        let inst = root.join("inst/bin");
        fs::create_dir_all(&inst).unwrap();
        common::exe::write(&inst.join("herdr-core"), core_script(&rec, &old));
        std::os::unix::fs::symlink("herdr-core", inst.join("hc")).unwrap();
        Setup {
            core: Core::start(&root, &old),
            _tmp: tmp,
            root,
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    /// The canonical state folder: this organization's `makiba.org` tag.
    fn org(&self) -> String {
        fs::create_dir_all(self.state()).unwrap();
        fs::canonicalize(self.state())
            .unwrap()
            .display()
            .to_string()
    }

    /// `makiba base upgrade --no-secretary` with a pseudo-terminal as its standard input.
    fn verb(&self) -> Verb {
        let mut c = Command::new(MAKIBA);
        c.args(["base", "upgrade", "--no-secretary"]).env_clear();
        let vars: Vec<(&str, std::ffi::OsString)> = vec![
            (
                makibad::KNOWLEDGE_ENV,
                makibad::knowledge(&self.root).into(),
            ),
            (
                "PATH",
                format!(
                    "{}:{}:/usr/bin:/bin",
                    self.path("bin").display(),
                    self.path("inst/bin").display()
                )
                .into(),
            ),
            ("HOME", self.path("home").into()),
            ("XDG_CONFIG_HOME", self.path("config").into()),
            ("XDG_STATE_HOME", self.path("state").into()),
            ("XDG_RUNTIME_DIR", self.path("run").into()),
            ("TMPDIR", std::env::temp_dir().into()),
            (
                "HERDR_RELEASES_URL",
                format!("file://{}/releases", self.root.display()).into(),
            ),
            ("MAKIBA_DOOR", "none".into()),
            ("MAKIBA_PORT", "0".into()),
            (common::stand_in::ENV.0, common::stand_in::ENV.1.into()),
        ];
        for (k, v) in vars {
            c.env(k, v);
        }
        let (master, slave) = pty();
        c.stdin(Stdio::from(slave));
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        let out = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        let streams: Vec<Box<dyn Read + Send>> = vec![
            Box::new(child.stdout.take().unwrap()),
            Box::new(child.stderr.take().unwrap()),
        ];
        for mut s in streams {
            let out = Arc::clone(&out);
            readers.push(std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        return;
                    }
                    out.lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }));
        }
        Verb {
            child,
            master,
            out,
            readers,
        }
    }
}

impl Drop for Setup {
    /// The `makibad` the upgrade started is ended here.
    fn drop(&mut self) {
        let pid: Option<i32> = fs::read_to_string(self.state().join("makibad.lock"))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        if let Some(pid) = pid {
            // SAFETY: kill(2) of the pid makibad wrote into its own lock file.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            wait_for(10, || unsafe { libc::kill(pid, 0) } != 0);
        }
    }
}

// ---- the case ------------------------------------------------------------------------------

#[test]
fn another_organizations_curator_passes_s2_and_yes_ends_it() {
    let s = Setup::new();
    let org = s.org();
    let other_dir = s.path("other-state");
    fs::create_dir_all(&other_dir).unwrap();
    let other_org = fs::canonicalize(&other_dir).unwrap().display().to_string();
    s.core.add(
        "t1",
        "w1",
        json!({"makiba.org": org, "makiba.role": "worker"}),
    );
    s.core.add(
        "t9",
        "cur",
        json!({"makiba.org": other_org, "makiba.role": "curator"}),
    );
    let r = s.path("inst/bin/herdr-core");

    // S2 is not refused: the question is asked, and names the curator as another organization's.
    let mut v = s.verb();
    assert!(v.wait_question(), "no question: {}", v.said());
    let q = v.said();
    for needle in ["another organization's curator: cur", "worker 1"] {
        assert!(q.contains(needle), "{needle} not in the question: {q}");
    }
    let before = s.core.log();
    assert!(
        !before.iter().any(|m| m.starts_with("terminal.kill")
            || m.starts_with("terminal.rm")
            || m == "server.stop"),
        "something was ended before the answer: {before:?}"
    );
    assert!(s.core.has("t9"), "the curator ended before the answer");

    // The person's "y": the re-read inventory passes too, and the stop of the core ends it.
    v.answer("y");
    let (c, said) = v.finish();
    assert_eq!(c, Some(0), "{said}");
    assert!(!said.contains("of another organization"), "{said}");
    let log = s.core.log();
    let stop = log
        .iter()
        .position(|m| m == "server.stop")
        .unwrap_or_else(|| panic!("no server.stop: {log:?}\n{said}"));
    let inventories = log[..stop]
        .iter()
        .filter(|m| *m == "terminal.list *")
        .count();
    assert!(inventories >= 2, "{inventories} inventories: {log:?}");
    assert!(
        log[..stop].iter().any(|m| m == "terminal.kill t1"),
        "this organization's worker was not ended: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|m| m == "terminal.kill t9" || m == "terminal.rm t9"),
        "the curator was ended by name: {log:?}"
    );
    assert!(!s.core.has("t9"), "the curator outlived the stop: {log:?}");
    assert_eq!(
        fs::read(&r).unwrap(),
        fs::read(s.path(&format!("src-{PINNED}/herdr-core"))).unwrap(),
        "{said}"
    );
}
