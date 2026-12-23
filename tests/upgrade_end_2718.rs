//! Issue 2718: `makibad` writes how an upgrade run ended to `upgrade.log`, so a run that dies
//! before its first record is named there.
//!
//! A copy of the built `makiba` is installed at `prefix/bin/makiba` and its `up` starts `makibad`
//! from there, with the door on the test transport, as in tests/upgrade_from_screen.rs. Then the
//! installed file is replaced by a script that writes one line and ends itself by a signal, so the
//! run that `makibad` starts is that script. The base and `claude` are stand-ins.

mod common;

use common::makibad;
use makiba::spec::ErrorKind;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// An installed makiba whose `makibad` runs from it with its door.
    fn running() -> Case {
        let dir = common::exe::private_folder("upgrade-end-");
        let root = fs::canonicalize(dir.path()).unwrap();
        let c = Case { _dir: dir, root };
        for d in ["shims", "prefix/bin", "tmp", "run"] {
            fs::create_dir_all(c.p(d)).unwrap();
        }
        // not an executable: a run folder, kept to its owner
        fs::set_permissions(c.p("run"), fs::Permissions::from_mode(0o700)).unwrap();
        let (a, b, patch) = makiba::agents::version::LOWEST;
        common::exe::write(
            &c.p("shims/claude"),
            format!("#!/bin/sh\necho '{a}.{b}.{patch} (Claude Code)'\n"),
        );
        common::exe::write(&c.p("shims/hc"), "#!/bin/sh\n:\n");
        common::exe::copy(Path::new(MAKIBA), &c.file());
        let mut up = makibad::up(&c.root);
        let file = c.file();
        up.with(|up| {
            let mut from = Command::new(&file);
            from.args(up.get_args());
            std::mem::swap(up, &mut from);
            c.login(up);
        });
        let out = up.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        wait_until("the door", || c.p("run/makiba/door.sock").exists());
        c
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn file(&self) -> PathBuf {
        self.p("prefix/bin/makiba")
    }

    /// The person's login shell: only what is set here.
    fn login(&self, c: &mut Command) {
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.p("shims").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("TMPDIR", self.p("tmp"))
            .env("HOME", self.p("home"))
            .env("XDG_CONFIG_HOME", self.p("config"))
            .env("XDG_STATE_HOME", self.p("state"))
            .env("XDG_RUNTIME_DIR", self.p("run"))
            .env("HC_BIN", self.p("shims/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_PORT", "0")
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.p("state/makiba/upgrade.log")).unwrap_or_default()
    }

    /// The pid of the running makibad.
    fn pid(&self) -> Option<i32> {
        let lock = self.p("state/makiba/makibad.lock");
        match fs::File::open(&lock).ok()?.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                fs::read_to_string(&lock).ok()?.trim().parse().ok()
            }
            _ => None,
        }
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        if let Some(pid) = self.pid().filter(|p| *p > 1) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while self.pid().is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Wait for a mark; the time cap is only a hang watchdog.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_run_ended_by_a_signal_before_its_first_record_is_named_in_the_log() {
    let c = Case::running();
    common::exe::write(
        &c.file(),
        "#!/bin/sh\necho before-the-kill\nkill -KILL $$\n",
    );

    let mut upgrade = Command::new(MAKIBA);
    upgrade.arg("upgrade");
    c.login(&mut upgrade);
    let out = upgrade
        .env("HC_SESSION", "makiba")
        .env("HC_SCOPE", "machine")
        .env("MAKIBA_PERSON_KEY", c.p("config/makiba/person.key"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{said}"
    );
    assert!(said.contains("the upgrade did not start; see "), "{said}");

    // `makibad` writes its line after the run ended, which may be after the command returned.
    wait_until("the run's end in upgrade.log", || {
        c.log().contains("signal: 9")
    });
    let log = c.log();
    let run = log.find("before-the-kill");
    let end = log.find("makibad: the upgrade run ended: signal: 9");
    assert!(run.is_some() && run < end, "{log}");
}
