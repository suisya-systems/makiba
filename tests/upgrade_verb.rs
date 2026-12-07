//! Issue 1431: `makiba upgrade` takes a release of makiba in one command: it checks the release,
//! stops makiba, replaces the installed file, starts makiba and prints the new build's commit.
//!
//! A copy of the built `makiba` is installed at `prefix/bin/makiba`. The releases are folders read
//! through `file://`. The `makiba` of a release is a script that prints the release's version for
//! `--version` and otherwise runs the built `makiba` with `MAKIBA_BUILD_COMMIT` set to the commit
//! `NEW`, so a `makibad` of that commit was started by the release's file. The base, `claude` and
//! `hc` are stand-ins, as in tests/up.rs, and nothing here uses the network.

mod common;

use common::makibad;
use makiba::spec::{ErrorKind, Role, Verb};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const VERSION: &str = "9.8.7";
const OLD: &str = "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";
const NEW: &str = "1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b";
const TARGETS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// An installed makiba whose makibad, of the commit `OLD`, runs.
    fn running() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let c = Case {
            root: fs::canonicalize(dir.path()).unwrap(),
            _dir: dir,
        };
        for d in ["shims", "prefix/bin", "tmp", "rel/latest/download"] {
            fs::create_dir_all(c.p(d)).unwrap();
        }
        c.claude(makiba::agents::version::LOWEST.2);
        script(&c.p("shims/hc"), ":");
        common::exe::copy(Path::new(MAKIBA), &c.file());
        let mut up = makibad::up(&c.root);
        up.with(|up| c.env(up)).env("MAKIBA_BUILD_COMMIT", OLD);
        let out = up.output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        c
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn file(&self) -> PathBuf {
        self.p("prefix/bin/makiba")
    }

    /// The stand-in `claude` prints the lowest supported version with its last part `patch`.
    fn claude(&self, patch: u64) {
        let (a, b, _) = makiba::agents::version::LOWEST;
        script(
            &self.p("shims/claude"),
            &format!("echo '{a}.{b}.{patch} (Claude Code)'"),
        );
    }

    /// Only what is set here: the person's environment is cleared.
    fn env(&self, c: &mut Command) {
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
            .env("HC_BIN", self.p("shims/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env(
                "MAKIBA_RELEASES_URL",
                format!("file://{}", self.p("rel").display()),
            )
            .stdin(Stdio::null());
    }

    fn command(&self, file: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(file);
        c.args(args);
        self.env(&mut c);
        c
    }

    fn upgrade(&self, args: &[&str]) -> Output {
        let mut all = vec!["upgrade"];
        all.extend(args);
        self.command(&self.file(), &all).output().unwrap()
    }

    /// A release of `version`, the latest too. `at_place` is run by its `--version` once it is the
    /// installed file, before it prints the version.
    fn release(&self, version: &str, at_place: &str) {
        let v = self.p(&format!("rel/download/v{version}"));
        fs::create_dir_all(&v).unwrap();
        let stage = self.p(&format!("stage-{version}"));
        fs::create_dir(&stage).unwrap();
        script(
            &stage.join("makiba"),
            &format!(
                "# release {version}\n\
                 if [ \"$1\" != --version ]; then\n\
                 MAKIBA_BUILD_COMMIT={NEW} exec '{MAKIBA}' \"$@\"\n\
                 fi\n\
                 case \"$0\" in */prefix/bin/makiba)\n{at_place}\n;; esac\n\
                 echo 'makiba {version}'"
            ),
        );
        for t in TARGETS {
            let st = Command::new("tar")
                .arg("czf")
                .arg(self.archive(version, t))
                .arg("-C")
                .arg(&stage)
                .arg("makiba")
                .status()
                .unwrap();
            assert!(st.success());
        }
        let out = Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-manifest.sh"))
            .args(["make", version, &format!("file://{}", v.display())])
            .arg(&v)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        fs::write(
            self.p("rel/latest/download/manifest.json"),
            fs::read(v.join("manifest.json")).unwrap(),
        )
        .unwrap();
    }

    fn archive(&self, version: &str, target: &str) -> PathBuf {
        self.p(&format!(
            "rel/download/v{version}/makiba-{version}-{target}.tar.gz"
        ))
    }

    fn lock(&self) -> PathBuf {
        self.p("state/makiba/makibad.lock")
    }

    /// The pid of the running makibad.
    fn pid(&self) -> Option<i32> {
        let f = fs::File::open(self.lock()).ok()?;
        match f.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                fs::read_to_string(self.lock()).ok()?.trim().parse().ok()
            }
            _ => None,
        }
    }

    /// The commit the newest makibad recorded.
    fn commit(&self) -> String {
        rusqlite::Connection::open(self.p("state/makiba/state.db"))
            .unwrap()
            .query_row(
                "SELECT json_extract(payload_json, '$.build_commit') FROM events
                 WHERE kind = 'dispatcher_started' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The installed file is the one `running` installed, not a release's.
    fn assert_old_file(&self, said: &str) {
        assert!(
            fs::read(self.file()).unwrap() == fs::read(MAKIBA).unwrap(),
            "the installed file is not the old one: {said}"
        );
    }

    fn assert_release(&self, version: &str, said: &str) {
        let body = fs::read_to_string(self.file()).unwrap_or_default();
        assert!(
            body.contains(&format!("# release {version}\n")),
            "the installed file is not release {version}: {said}"
        );
    }

    /// The bin folder holds `makiba` and nothing else.
    fn assert_no_staging(&self) {
        let names: Vec<_> = fs::read_dir(self.p("prefix/bin"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["makiba"]);
    }

    /// The message names the command `<file> <verb>`, and it succeeds.
    fn assert_named_command_works(&self, verb: &str, said: &str) {
        let line = format!("{} {verb}", self.file().display());
        assert!(said.contains(&line), "no {line:?} in: {said}");
        let out = self.command(&self.file(), &[verb]).output().unwrap();
        assert!(out.status.success(), "{verb}: {}", text(&out));
    }
}

impl Drop for Case {
    /// A `makibad` this test started is ended by this test.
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

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\n{}{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn assert_kind(o: &Output, kind: ErrorKind) {
    assert_eq!(o.status.code(), Some(kind.exit_code()), "{}", text(o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(&format!("makiba: {}: ", kind.as_str())),
        "{}",
        text(o)
    );
}

#[test]
fn one_command_takes_the_latest_release_and_prints_the_running_build() {
    let c = Case::running();
    c.release(VERSION, "");
    let before = c.pid().expect("makibad runs");
    assert_eq!(c.commit(), OLD);
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    c.assert_release(VERSION, &said);
    let after = c.pid().expect("makibad runs after the upgrade");
    assert_ne!(before, after, "{said}");
    assert_eq!(c.commit(), NEW, "{said}");
    for line in [
        "makibad: stopped",
        &format!("makiba: {VERSION} installed at {}", c.file().display()),
        "makibad: started",
    ] {
        assert!(said.contains(line), "no {line:?} in: {said}");
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().last(),
        Some(format!("build: {NEW}").as_str()),
        "{said}"
    );
    c.assert_no_staging();
}

#[test]
fn a_named_version_is_taken_instead_of_the_latest() {
    let c = Case::running();
    c.release("9.8.6", "");
    c.release(VERSION, "");
    let out = c.upgrade(&["--version", "9.8.6"]);
    assert!(out.status.success(), "{}", text(&out));
    c.assert_release("9.8.6", &text(&out));
}

#[test]
fn a_version_that_is_not_one_is_a_usage_error_and_changes_nothing() {
    let c = Case::running();
    let before = c.pid();
    let out = c.upgrade(&["--version", "newest"]);
    assert_kind(&out, ErrorKind::Usage);
    assert!(text(&out).contains("nothing installed"), "{}", text(&out));
    c.assert_old_file(&text(&out));
    assert_eq!(c.pid(), before);
}

#[test]
fn a_refused_release_keeps_the_old_file_and_the_running_makibad() {
    let c = Case::running();
    c.release(VERSION, "");
    for t in TARGETS {
        let mut bytes = fs::read(c.archive(VERSION, t)).unwrap();
        bytes.push(0);
        fs::write(c.archive(VERSION, t), bytes).unwrap();
    }
    let before = c.pid().expect("makibad runs");
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(said.contains("sha256 of"), "{said}");
    assert!(said.contains("stopped at the install step"), "{said}");
    assert!(
        said.contains(&format!("run {} upgrade again", c.file().display())),
        "{said}"
    );
    c.assert_old_file(&said);
    assert_eq!(c.pid(), Some(before), "{said}");
    c.assert_no_staging();
}

#[test]
fn a_file_that_prints_another_version_in_place_is_put_back() {
    let c = Case::running();
    c.release(VERSION, "echo 'makiba 0.0.1'; exit 0");
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(said.contains("stopped at the check step"), "{said}");
    c.assert_old_file(&said);
    c.assert_no_staging();
    assert_eq!(c.pid(), None, "{said}");
    c.assert_named_command_works("up", &said);
    assert!(c.pid().is_some());
}

#[test]
fn an_old_file_that_cannot_be_put_back_is_kept_where_the_message_says() {
    let c = Case::running();
    // A folder where the file was: the old file cannot be renamed over it.
    c.release(
        VERSION,
        "rm -f \"$0\"; mkdir \"$0\"; echo 'makiba 0.0.1'; exit 0",
    );
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(said.contains("stopped at the check step"), "{said}");
    let kept = said
        .split_once("is kept at ")
        .and_then(|(_, rest)| rest.split_once("; move it there"))
        .map(|(path, _)| PathBuf::from(path))
        .unwrap_or_else(|| panic!("no place of the old file in: {said}"));
    // What the message asks for: the old file moved back, then `up`.
    fs::remove_dir(c.file()).unwrap();
    fs::rename(&kept, c.file()).unwrap();
    c.assert_old_file(&said);
    c.assert_named_command_works("up", &said);
    assert!(c.pid().is_some());
}

#[test]
fn a_failed_up_leaves_the_new_file_and_names_the_command() {
    let c = Case::running();
    c.release(VERSION, "");
    let patch = makiba::agents::version::LOWEST.2;
    c.claude(patch - 1);
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(said.contains("stopped at the up step"), "{said}");
    // The cause `up` gave is passed on.
    assert!(
        said.contains(makiba::agents::version::SUPPORTED),
        "up's own line is not in: {said}"
    );
    c.assert_release(VERSION, &said);
    c.assert_no_staging();
    c.claude(patch);
    c.assert_named_command_works("up", &said);
    assert!(c.pid().is_some());
    assert_eq!(c.commit(), NEW);
}

#[test]
fn a_makibad_started_meanwhile_is_not_taken_for_the_new_one() {
    let c = Case::running();
    c.release(
        VERSION,
        &format!("MAKIBA_BUILD_COMMIT={OLD} '{MAKIBA}' up --no-secretary >/dev/null 2>&1"),
    );
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(said.contains("a makibad was started meanwhile"), "{said}");
    assert!(!said.contains("build: "), "{said}");
    c.assert_release(VERSION, &said);
    c.assert_named_command_works("down", &said);
    c.assert_named_command_works("up", &said);
    assert_eq!(c.commit(), NEW);
}

#[test]
fn a_closed_standard_output_does_not_stop_it_halfway() {
    let c = Case::running();
    c.release(VERSION, "");
    let before = c.pid().expect("makibad runs");
    let mut child = c
        .command(&c.file(), &["upgrade"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    c.assert_release(VERSION, &said);
    assert!(c.pid().is_some_and(|p| p != before), "{said}");
    assert_eq!(c.commit(), NEW, "{said}");
}

#[test]
fn an_agent_the_operator_and_a_second_upgrade_are_refused_with_nothing_changed() {
    let c = Case::running();
    c.release(VERSION, "");
    let before = c.pid();
    for (k, v) in [
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("HC_SESSION", "makiba"),
        ("MAKIBA_ACTOR", "operator"),
    ] {
        let out = c
            .command(&c.file(), &["upgrade"])
            .env(k, v)
            .output()
            .unwrap();
        assert_kind(&out, ErrorKind::Denied);
        c.assert_old_file(&text(&out));
        assert_eq!(c.pid(), before, "{k}");
    }

    let held = fs::File::open(c.p("prefix/bin")).unwrap();
    held.try_lock().unwrap();
    let out = c.upgrade(&[]);
    assert_kind(&out, ErrorKind::Conflict);
    assert!(text(&out).contains("another makiba upgrade"));
    c.assert_old_file(&text(&out));
    assert_eq!(c.pid(), before);
    c.assert_no_staging();

    let verb = Verb::ALL
        .iter()
        .find(|v| v.as_str() == "upgrade")
        .expect("upgrade is a verb");
    for role in [Role::Secretary, Role::Worker, Role::Curator] {
        assert!(!role.verbs().contains(verb), "{role:?}");
    }
}

#[test]
fn a_makiba_that_the_installer_did_not_place_is_not_replaced() {
    let c = Case::running();
    c.release(VERSION, "");
    let before = c.pid();
    fs::create_dir(c.p("debug")).unwrap();
    let built = c.p("debug/makiba");
    common::exe::copy(Path::new(MAKIBA), &built);
    let out = c.command(&built, &["upgrade"]).output().unwrap();
    assert_kind(&out, ErrorKind::Unavailable);
    assert!(text(&out).contains("DIR/bin/makiba"), "{}", text(&out));
    assert!(fs::read(&built).unwrap() == fs::read(MAKIBA).unwrap());
    assert_eq!(c.pid(), before);
}
