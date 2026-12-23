//! Issue 1583: the person starts `makiba upgrade` from a program the base starts (the screen's
//! exec, which holds the base's variables and the base's `XDG_CONFIG_HOME`). With the person key
//! the running `makibad` does it, with its own environment; the command returns once makiba is up
//! again, or with one line that says why not. Without the key, and from an agent, nothing happens.
//!
//! A copy of the built `makiba` is installed at `prefix/bin/makiba` and its `up` starts `makibad`
//! from there, with the door on the test transport. The releases are folders read through
//! `file://`; the `makiba` of a release is a script that prints the release's version for
//! `--version` and otherwise runs the built `makiba` with `MAKIBA_BUILD_COMMIT` set to `NEW`, as
//! in tests/upgrade_verb.rs. The base and `claude` are stand-ins, and nothing uses the network.

mod common;

use common::makibad;
use makiba::spec::ErrorKind;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const VERSION: &str = "9.8.7";
const OLD: &str = "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";
const NEW: &str = "1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b";
const WAIT: Duration = Duration::from_secs(60);
const TARGETS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];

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

/// The command failed with `kind`, and the first line on stderr says it: what the screen shows.
fn first_line(o: &Output, kind: ErrorKind) -> String {
    assert_eq!(o.status.code(), Some(kind.exit_code()), "{}", text(o));
    let said = String::from_utf8_lossy(&o.stderr);
    let first = said.lines().next().unwrap_or_default().to_string();
    assert!(
        first.starts_with(&format!("makiba: {}: ", kind.as_str())),
        "{}",
        text(o)
    );
    first
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    fn empty() -> Case {
        let dir = common::exe::private_folder("screen-upgrade-");
        let root = fs::canonicalize(dir.path()).unwrap();
        let c = Case { _dir: dir, root };
        for d in [
            "shims",
            "prefix/bin",
            "tmp",
            "run",
            "base-config",
            "rel/latest/download",
        ] {
            fs::create_dir_all(c.p(d)).unwrap();
        }
        // not an executable: a run folder, kept to its owner
        fs::set_permissions(c.p("run"), fs::Permissions::from_mode(0o700)).unwrap();
        c.claude(makiba::agents::version::LOWEST.2);
        script(&c.p("shims/hc"), ":");
        common::exe::copy(Path::new(MAKIBA), &c.file());
        c
    }

    /// An installed makiba whose `makibad`, of the commit `OLD`, runs from it with its door.
    fn running() -> Case {
        let c = Case::empty();
        let mut up = makibad::up(&c.root);
        let file = c.file();
        up.with(|up| {
            let mut from = Command::new(&file);
            from.args(up.get_args());
            std::mem::swap(up, &mut from);
            c.login(up);
            up.env("MAKIBA_BUILD_COMMIT", OLD);
        });
        let out = up.output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        wait_until("the door", || c.p("run/makiba/door.sock").exists());
        wait_until("the start's record", || {
            c.db()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'dispatcher_started'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .is_ok_and(|n| n > 0)
        });
        c
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn file(&self) -> PathBuf {
        self.p("prefix/bin/makiba")
    }

    fn claude(&self, patch: u64) {
        let (a, b, _) = makiba::agents::version::LOWEST;
        script(
            &self.p("shims/claude"),
            &format!("echo '{a}.{b}.{patch} (Claude Code)'"),
        );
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
            .env(
                "MAKIBA_RELEASES_URL",
                format!("file://{}", self.p("rel").display()),
            )
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null());
    }

    /// What the screen's exec holds: the base's variables, the base's config folder, the key's
    /// place named (`core_environment`), and no releases URL of its own.
    fn screen(&self, args: &[&str]) -> Command {
        let mut c = Command::new(self.file());
        c.args(args);
        self.login(&mut c);
        c.env("HC_SESSION", "makiba")
            .env("HC_SCOPE", "machine")
            .env("XDG_CONFIG_HOME", self.p("base-config"))
            .env("MAKIBA_PERSON_KEY", self.p("config/makiba/person.key"))
            .env("MAKIBA_RELEASES_URL", "file:///nowhere");
        c
    }

    fn upgrade(&self, args: &[&str]) -> Output {
        let mut all = vec!["upgrade"];
        all.extend(args);
        let mut command = self
            .screen(&all)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hang watchdog, not a wait: the panic lets `Drop` print upgrade.log before the test
        // runner ends the test (Issue 2716). What the command writes fits the pipes.
        let until = Instant::now() + Duration::from_secs(120);
        while command.try_wait().unwrap().is_none() {
            if Instant::now() >= until {
                let _ = command.kill();
                let _ = command.wait();
                panic!("upgrade {args:?} had not returned after 120 s");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        command.wait_with_output().unwrap()
    }

    /// A release of `version`, the latest too. `before` is run by every call of its file;
    /// `at_place` by its `--version` once it is the installed file.
    fn release(&self, version: &str, before: &str, at_place: &str) {
        let v = self.p(&format!("rel/download/v{version}"));
        fs::create_dir_all(&v).unwrap();
        let stage = self.p(&format!("stage-{version}"));
        fs::create_dir_all(&stage).unwrap();
        script(
            &stage.join("makiba"),
            &format!(
                "# release {version}\n{before}\n\
                 if [ \"$1\" != --version ]; then\n\
                 MAKIBA_BUILD_COMMIT={NEW} exec '{MAKIBA}' \"$@\"\n\
                 fi\n\
                 case \"$0\" in */prefix/bin/makiba)\n:\n{at_place}\n;; esac\n\
                 echo 'makiba {version}'"
            ),
        );
        for t in TARGETS {
            let st = Command::new("tar")
                .arg("czf")
                .arg(v.join(format!("makiba-{version}-{t}.tar.gz")))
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

    fn db(&self) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(self.p("state/makiba/state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    /// The commit the newest makibad recorded.
    fn commit(&self) -> String {
        self.db()
            .query_row(
                "SELECT json_extract(payload_json, '$.build_commit') FROM events
                 WHERE kind = 'dispatcher_started' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self) -> Value {
        let mut c = Command::new(self.file());
        c.args(["status", "--json"]);
        self.login(&mut c);
        let out = c.output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// The results the runs left, by file name.
    fn results(&self) -> Vec<(PathBuf, Value)> {
        let mut found: Vec<_> = fs::read_dir(self.p("state/makiba/upgrade"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                let v = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap_or(Value::Null);
                (p, v)
            })
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }

    fn installed_is_old(&self) -> bool {
        fs::read(self.file()).ok() == fs::read(MAKIBA).ok()
    }

    /// Nothing was stopped or replaced.
    fn assert_untouched(&self, before: Option<i32>, said: &str) {
        assert!(self.installed_is_old(), "{said}");
        assert!(before.is_some());
        assert_eq!(self.pid(), before, "{said}");
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // A failed test says what the upgrade's run wrote (Issue 2716).
        if std::thread::panicking() {
            let log = self.p("state/makiba/upgrade.log");
            match fs::read_to_string(&log) {
                Ok(said) => eprintln!("{}:\n{said}", log.display()),
                Err(e) => eprintln!("{}: {e}", log.display()),
            }
        }
        let _ = fs::remove_file(self.p("hold"));
        if let Some(pid) = self.pid().filter(|p| *p > 1) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while self.pid().is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn the_screen_upgrades_and_the_command_returns_once_makiba_is_up() {
    let c = Case::running();
    let status = c.status();
    assert_eq!(
        status["makibad"]["version"],
        json!(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(status["makibad"]["can_upgrade"], json!(true), "{status}");
    c.release(VERSION, "", "");
    let before = c.pid();
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    let body = fs::read_to_string(c.file()).unwrap();
    assert!(body.contains(&format!("# release {VERSION}\n")), "{said}");
    let now = c.pid();
    assert!(now.is_some() && now != before, "{said}");
    assert_eq!(c.commit(), NEW, "{said}");
    // The new makibad's environment is the login shell's, not the screen's.
    if cfg!(target_os = "linux") {
        let env = fs::read(format!("/proc/{}/environ", now.unwrap())).unwrap();
        let env: Vec<_> = env
            .split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .collect();
        let login = format!("XDG_CONFIG_HOME={}", c.p("config").display());
        assert!(env.iter().any(|e| *e == login), "{env:?}");
        assert!(!env.iter().any(|e| e.starts_with("HC_SESSION=")), "{env:?}");
    }
    let results = c.results();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].1["state"], "done");
    let mode = fs::metadata(&results[0].0).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The secretary is told of the person's act.
    let told: i64 = c
        .db()
        .query_row(
            "SELECT count(*) FROM messages WHERE body LIKE '%asked makibad to upgrade%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(told, 1);
}

#[test]
fn a_killed_command_does_not_stop_the_upgrade() {
    let c = Case::running();
    c.release(VERSION, "", "sleep 2");
    let before = c.pid();
    let mut command = c
        .screen(&["upgrade", "--version", VERSION])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the run to start", || !c.results().is_empty());
    command.kill().unwrap();
    command.wait().unwrap();
    wait_until("the run to end", || {
        c.results().iter().any(|r| r.1["state"] == "done")
    });
    assert!(c.pid().is_some() && c.pid() != before);
    assert_eq!(c.commit(), NEW);
}

#[test]
fn an_agent_the_operator_no_key_and_a_bad_version_change_nothing() {
    let c = Case::running();
    c.release(VERSION, "", "");
    let before = c.pid();
    let nowhere = c.p("no-key").display().to_string();
    for (k, v) in [
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("CLAUDECODE", "1"),
        ("MAKIBA_ACTOR", "operator"),
        ("MAKIBA_PERSON_KEY", nowhere.as_str()),
    ] {
        let out = c.screen(&["upgrade"]).env(k, v).output().unwrap();
        first_line(&out, ErrorKind::Denied);
        c.assert_untouched(before, &text(&out));
    }
    // Nor by the forms makiba runs itself, from a login shell.
    for args in [
        &["upgrade", "--request", "r1"][..],
        &["upgrade", "--preflight"][..],
    ] {
        let mut run = Command::new(c.file());
        run.args(args);
        c.login(&mut run);
        let out = run.env("MAKIBA_ACTOR", "operator").output().unwrap();
        first_line(&out, ErrorKind::Denied);
        c.assert_untouched(before, &text(&out));
    }
    let out = c.upgrade(&["--version", "1.2"]);
    first_line(&out, ErrorKind::Usage);
    c.assert_untouched(before, &text(&out));
    assert!(c.results().is_empty());
}

#[test]
fn what_cannot_finish_is_refused_before_anything_stops() {
    let c = Case::running();
    let before = c.pid();
    let refused = |args: &[&str], words: &str| {
        let out = c.upgrade(args);
        let line = first_line(&out, ErrorKind::Unavailable);
        assert!(line.contains(words), "no {words:?} in: {}", text(&out));
        c.assert_untouched(before, &text(&out));
    };
    // No release at all.
    refused(&[], "install");
    // One release is kept to be asked for by name after the others.
    c.release("0.0.1", "", "");
    refused(&[], "not newer than");
    // A release made before the check.
    c.release("9.0.0", "[ \"$2\" = --preflight ] && exit 2", "");
    refused(&[], "cannot be checked from here");
    // A release whose own `up` would not find what it needs.
    c.release(VERSION, "", "");
    c.claude(makiba::agents::version::LOWEST.2.saturating_sub(1));
    refused(&[], "cannot be started");
    c.claude(makiba::agents::version::LOWEST.2);
    // A ledger newer than the release knows.
    c.db()
        .execute(
            "INSERT INTO schema_migrations (version, description) VALUES (999, 'later')",
            [],
        )
        .unwrap();
    refused(&[], "the ledger is at version 999");
    // Every refusal kept its own result: a later run removes none that is fresh.
    assert_eq!(c.results().len(), 5);
}

#[test]
fn a_running_makibad_newer_than_the_installed_file_is_not_replaced() {
    let c = Case::running();
    c.release(VERSION, "", "");
    let before = c.pid();
    let mut run = Command::new(c.file());
    run.args(["upgrade", "--request", "r1", "--running-version", "99.0.0"]);
    c.login(&mut run);
    let out = run.output().unwrap();
    let line = first_line(&out, ErrorKind::Unavailable);
    assert!(line.contains("running makiba 99.0.0"), "{line}");
    c.assert_untouched(before, &text(&out));
}

#[test]
fn a_base_of_another_release_is_named_by_the_preflight() {
    let c = Case::running();
    let sockets = c.p("run/herdr-core");
    fs::create_dir_all(&sockets).unwrap();
    let core = common::stand_in::listen(&sockets.join("makiba.sock"));
    std::thread::spawn(move || {
        for stream in core.incoming().flatten() {
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(r) = serde_json::from_str::<Value>(&line.unwrap_or_default()) else {
                    break;
                };
                let hello = json!({"jsonrpc": "2.0", "id": r["id"],
                    "result": {"version": "0.0.1", "generation": 1}});
                if writeln!(writer, "{hello}").is_err() {
                    break;
                }
            }
        }
    });
    let mut check = Command::new(c.file());
    check.args(["upgrade", "--preflight"]);
    c.login(&mut check);
    check.env_remove("MAKIBA_BASE");
    let out = check.output().unwrap();
    let line = first_line(&out, ErrorKind::Unavailable);
    assert!(line.contains("makiba base upgrade"), "{line}");
}

#[test]
fn a_failed_check_starts_the_old_makiba_again() {
    let c = Case::running();
    c.release(VERSION, "", "echo 'makiba 0.0.1'; exit 0");
    let before = c.pid();
    let out = c.upgrade(&[]);
    let line = first_line(&out, ErrorKind::Unavailable);
    assert!(line.contains("the check step"), "{line}");
    assert!(line.contains("the old makiba runs again"), "{line}");
    assert!(c.installed_is_old(), "{line}");
    assert!(c.pid().is_some() && c.pid() != before, "{line}");
    assert_eq!(c.commit(), OLD, "{line}");
}

#[test]
fn an_old_file_that_cannot_be_put_back_is_named_and_nothing_is_started() {
    let c = Case::running();
    c.release(
        VERSION,
        "",
        "rm -f \"$0\"; mkdir \"$0\"; echo 'makiba 0.0.1'; exit 0",
    );
    let out = c.upgrade(&[]);
    let line = first_line(&out, ErrorKind::Unavailable);
    let kept = line
        .split_once("is kept at ")
        .and_then(|(_, rest)| rest.split_once("; move it there"))
        .map(|(path, _)| PathBuf::from(path))
        .unwrap_or_else(|| panic!("no place of the old file in: {line}"));
    assert!(kept.is_file(), "{line}");
    assert_eq!(c.pid(), None, "{line}");
}

#[test]
fn a_failure_to_start_again_is_said_too() {
    let c = Case::running();
    // The check fails, and by then the program the old `up` needs is gone.
    let broken = format!(
        "printf '#!/bin/sh\\necho 0.0.1\\n' > '{}'; echo 'makiba 0.0.1'; exit 0",
        c.p("shims/claude").display()
    );
    c.release(VERSION, "", &broken);
    let out = c.upgrade(&[]);
    let line = first_line(&out, ErrorKind::Unavailable);
    assert!(line.contains("the check step"), "{line}");
    assert!(line.contains("makiba is down"), "{line}");
    assert_eq!(c.pid(), None, "{line}");
}

#[test]
fn a_restart_and_a_second_upgrade_wait_for_the_one_under_way() {
    let c = Case::running();
    let hold = c.p("hold");
    fs::write(&hold, "").unwrap();
    c.release(
        VERSION,
        &format!(
            "if [ \"$2\" = --preflight ]; then while [ -e '{}' ]; do sleep 0.1; done; fi",
            hold.display()
        ),
        "",
    );
    // The run stops once its result is written, before it exits: it still holds the lock while
    // the screen returns.
    fs::write(c.p("state/makiba/makibad.hold-at"), "upgrade_result").unwrap();
    let held = c.p("state/makiba/makibad.held");
    let mut first = c
        .screen(&["upgrade"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the run to start", || !c.results().is_empty());
    let before = c.pid();
    for args in [&["restart"][..], &["upgrade"][..]] {
        let out = c.screen(args).output().unwrap();
        let line = first_line(&out, ErrorKind::Conflict);
        assert!(line.contains("upgrade"), "{line}");
    }
    assert_eq!(c.pid(), before);
    fs::remove_file(&hold).unwrap();
    assert!(first.wait().unwrap().success());
    // The lock went with the run: the new makibad does not hold it. The screen returns when the
    // run writes its result, which is before the run's process exits and lets the lock go, so a
    // lock still held is waited on (it was a flake under load: `WouldBlock`); one held for good
    // fails by the wait.
    wait_until("the run to be held after its result", || held.exists());
    let bin = fs::File::open(c.p("prefix/bin")).unwrap();
    let under = bin.try_lock();
    assert!(
        matches!(under, Err(fs::TryLockError::WouldBlock)),
        "{under:?}"
    );
    // The run goes on only from inside the wait: a lock taken without one meets it held.
    wait_until("the run to let go of the lock", || {
        let _ = fs::remove_file(&held);
        match bin.try_lock() {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => false,
            Err(e) => panic!("the lock: {e}"),
        }
    });
}

/// A door that records the request as `makibad` does, leaves the run's result, and closes without
/// answering.
#[test]
fn a_lost_answer_is_found_in_the_ledger() {
    let c = Case::empty();
    fs::create_dir_all(c.p("run/makiba")).unwrap();
    // not an executable: a run folder, kept to its owner
    fs::set_permissions(c.p("run/makiba"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(c.p("state/makiba")).unwrap();
    fs::create_dir_all(c.p("config/makiba")).unwrap();
    fs::write(c.p("config/makiba/person.key"), "key\n").unwrap();
    makiba::db::writer::StateWriter::open(&c.p("state/makiba/state.db")).unwrap();
    let door = common::stand_in::listen(&c.p("run/makiba/door.sock"));
    let (db, record, bin) = (
        c.p("state/makiba/state.db"),
        c.p("result.json"),
        c.p("prefix/bin"),
    );
    std::thread::spawn(move || {
        for stream in door.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let r: Value = serde_json::from_str(&line).unwrap();
            let answer = json!({"ok": true, "result": {"upgrade": "accepted",
                "record": record, "bin": bin, "log": record}});
            fs::write(
                &record,
                json!({"state": "done", "kind": null, "line": "makiba: found"}).to_string(),
            )
            .unwrap();
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute(
                    "INSERT INTO commands (actor, verb, args_json, idem, status, result_json)
                     VALUES ('person', 'upgrade', '{}', ?1, 'done', ?2)",
                    rusqlite::params![r["idem"].as_str().unwrap(), answer.to_string()],
                )
                .unwrap();
        }
    });
    let out = c.upgrade(&[]);
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("makiba: found"), "{said}");
}
