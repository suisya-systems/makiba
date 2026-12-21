//! Issue 816 (follow-up of Issue 695): the failures that stop `makiba up` reach the next secretary
//! and the person, not only the terminal that ran it, also when they are of kind `internal`, and
//! when `up` is the last step of `makiba base upgrade`. Each is recorded as an `unavailable`
//! failure of `up` is: a notice and an escalated pending entry by `makiba up`, subject `up`, in the
//! ledger when it can be written, otherwise a record kept beside it that the next `up` takes in.
//!
//! One case per entry point: `up`'s own end (`up::failed`) and base upgrade's call of `up::run`.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use makiba::spec::ErrorKind;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// A claude below the lowest version makiba accepts.
const TOO_OLD: &str = "0.0.1 (Claude Code)";

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn read(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The notices of `makiba up` to the secretary in `db`, oldest first.
fn notices(db: &Path) -> Vec<String> {
    let c = read(db);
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

/// Every pending entry in `db`: (id, status, context), oldest first.
fn entries(db: &Path) -> Vec<(i64, String, Value)> {
    let c = read(db);
    let mut q = c
        .prepare("SELECT id, status, context_json FROM pending ORDER BY id")
        .unwrap();
    q.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
        ))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|l| l.as_str().unwrap().to_string())
        .collect()
}

/// The one entry `makiba up` wrote for subject `up`, with `status`, and the notice naming it.
fn assert_one_up_entry(db: &Path, status: &str, said: &str) -> Vec<String> {
    let entries = entries(db);
    assert_eq!(entries.len(), 1, "{entries:?}\n{said}");
    let (id, got, ctx) = &entries[0];
    assert_eq!(got, status, "{ctx}\n{said}");
    assert_eq!(ctx["by"], "makiba up", "{ctx}");
    assert_eq!(ctx["subject"], "up", "{ctx}");
    assert_eq!(ctx["to"], "person", "{ctx}");
    let notices = notices(db);
    assert!(!notices.is_empty(), "no notice\n{said}");
    assert!(
        notices[0].contains(&format!("pending entry {id} ")),
        "{notices:?}"
    );
    strings(&ctx["lines"])
}

// ---- A. an internal failure of `up` ----------------------------------------------------------

/// An organization's folders for `makiba up`: a stand-in base `hc`, a stand-in `claude` and an
/// approval key already made, so that the key step is clean.
struct Up {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Up {
    fn new() -> Up {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let s = Up { _tmp: tmp, root };
        fs::create_dir_all(s.path("bin")).unwrap();
        common::exe::write(
            &s.path("bin/claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        common::exe::write(&s.path("bin/hc"), "#!/bin/sh\nexit 0\n");
        fs::create_dir_all(s.state()).unwrap();
        make_key(&s.path("config/makiba/approval.key"));
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn state(&self) -> PathBuf {
        self.path("state/makiba")
    }

    fn db(&self) -> PathBuf {
        self.state().join("state.db")
    }

    fn up(&self) -> Output {
        let mut c = makibad::up(&self.root);
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0");
        c.output().unwrap()
    }

    /// Take `makibad.lock` as a running `makibad` would, with no pid written: `up` writes the
    /// ledger itself and starts no makibad, and sees no stalled one.
    fn hold_lock(&self) -> File {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.state().join("makibad.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        lock
    }

    /// The records kept beside the ledger: every file in `up-needs-person`, by name.
    fn kept(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = match fs::read_dir(self.state().join("up-needs-person")) {
            Ok(d) => d.map(|e| e.unwrap().path()).collect(),
            Err(_) => Vec::new(),
        };
        files.sort();
        files
    }
}

/// An ed25519 key made by the system's `ssh-keygen` at `path`, with no `.pub` left beside it.
fn make_key(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen: {}", text(&out));
    let _ = fs::remove_file(format!("{}.pub", path.display()));
}

#[test]
fn an_internal_failure_of_up_reaches_the_next_secretary() {
    let s = Up::new();
    let _lock = s.hold_lock();

    // 1. state.db is no SQLite database: up cannot open the ledger and stops with an internal
    // failure. The ledger cannot take its record, so it is kept beside it.
    fs::write(s.db(), vec![b'x'; 4096]).unwrap();
    let failed = s.up();
    assert_eq!(
        failed.status.code(),
        Some(ErrorKind::Internal.exit_code()),
        "{}",
        text(&failed)
    );
    let is_internal = |l: &String| l.starts_with("makiba: internal: cannot open state.db");
    let kept = s.kept();
    assert_eq!(kept.len(), 1, "{kept:?}\n{}", text(&failed));
    let record: Value = serde_json::from_str(&fs::read_to_string(&kept[0]).unwrap()).unwrap();
    assert_eq!(record["subject"], "up", "{record}");
    assert!(
        strings(&record["lines"]).iter().any(is_internal),
        "{record}"
    );

    // 2. The person removes the broken file; the clean up takes the record in as the notice and
    // the entry, and, having run to its end, withdraws the entry.
    fs::remove_file(s.db()).unwrap();
    let out = s.up();
    assert!(out.status.success(), "{}", text(&out));
    let lines = assert_one_up_entry(&s.db(), "withdrawn", &text(&out));
    assert!(lines.iter().any(is_internal), "{lines:?}");
    assert_eq!(notices(&s.db()).len(), 2, "{}", text(&out));
    assert!(s.kept().is_empty(), "{:?}", s.kept());
}

// ---- B. a failed `up::run` of `makiba base upgrade` -----------------------------------------

fn older() -> String {
    let p: Vec<u64> = PINNED.split('.').map(|x| x.parse().unwrap()).collect();
    match (p[0], p[1], p[2]) {
        (a, b, c) if c > 0 => format!("{a}.{b}.{}", c - 1),
        (a, b, _) if b > 0 => format!("{a}.{}.0", b - 1),
        (a, _, _) => format!("{}.0.0", a - 1),
    }
}

/// The script a release of `version` holds as its `herdr-core`: `--version` prints it. Nothing
/// here starts a server: the case stops before the start.
fn core_script(version: &str) -> String {
    format!("#!/bin/sh\ncase \"$1\" in\n  --version) echo \"herdr-core {version}\" ;;\nesac\n")
}

fn sha256(p: &Path) -> String {
    let out = Command::new("sha256sum").arg(p).output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)[..64].to_string()
}

/// A release of `version` at `<root>/releases/core/<version>`, its archive holding the release's
/// `herdr-core`.
fn release(root: &Path, version: &str) {
    let src = root.join(format!("src-{version}"));
    let dir = root.join("releases/core").join(version);
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(src.join("herdr-core"), core_script(version)).unwrap();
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

#[test]
fn a_failed_up_run_of_base_upgrade_reaches_the_next_secretary() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let o = older();
    for v in [PINNED.to_string(), o.clone()] {
        release(&root, &v);
    }
    // The stand-in claude answers what `<root>/claude.version` holds, in range at first.
    let inst = root.join("inst/bin");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(&inst).unwrap();
    let version_file = root.join("claude.version");
    fs::write(&version_file, format!("{}\n", in_range())).unwrap();
    common::exe::write(
        &root.join("bin/claude"),
        format!("#!/bin/sh\ncat '{}'\n", version_file.display()),
    );
    // The installed base, older than the pin, with `hc` a link to it; its core is stopped (no
    // endpoint file), so the verb replaces the file and starts the core with `up`.
    common::exe::write(&inst.join("herdr-core"), core_script(&o));
    std::os::unix::fs::symlink("herdr-core", inst.join("hc")).unwrap();
    fs::create_dir_all(root.join("run/herdr-core")).unwrap();

    let mut c = Command::new(MAKIBA);
    c.args(["base", "upgrade", "--no-secretary"])
        .env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env(
            "PATH",
            format!(
                "{}:{}:/usr/bin:/bin",
                root.join("bin").display(),
                inst.display()
            ),
        )
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("TMPDIR", std::env::temp_dir())
        .env(
            "HERDR_RELEASES_URL",
            format!("file://{}/releases", root.display()),
        )
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
    let (mut master, slave) = pty();
    c.stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let said = Arc::new(Mutex::new(String::new()));
    let mut readers = Vec::new();
    let streams: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for mut s in streams {
        let said = Arc::clone(&said);
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    return;
                }
                said.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        }));
    }
    let now = || said.lock().unwrap().clone();

    // The question, asked once S0 and S1 passed; a hang watchdog only.
    let until = Instant::now() + Duration::from_secs(120);
    while !now().contains("[y/N]") {
        if child.try_wait().unwrap().is_some() || Instant::now() > until {
            let _ = child.kill();
            panic!("no question: {}", now());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // While the question waits, claude becomes too old: S5's `up::run` stops at its check.
    fs::write(&version_file, format!("{TOO_OLD}\n")).unwrap();
    master.write_all(b"y\n").unwrap();
    master.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(180);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > until {
            let _ = child.kill();
            panic!("makiba base upgrade did not end: {}", now());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for r in readers {
        let _ = r.join();
    }
    let said = now();
    assert_eq!(
        status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{said}"
    );
    assert!(said.contains("0.0.1"), "{said}");

    // The failure is in the ledger for the next secretary: the entry escalated for the person,
    // and the notice naming it.
    let db = root.join("state/makiba/state.db");
    assert!(db.exists(), "no ledger written: {said}");
    let lines = assert_one_up_entry(&db, "escalated", &said);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("makiba: unavailable: ") && l.contains("0.0.1")),
        "{lines:?}\n{said}"
    );
    assert_eq!(notices(&db).len(), 1, "{said}");
}
