//! Issue 1588: `makibad` reads the newest release at its start and then at its interval, records
//! the version when it changes, and the screen model names that release before the person updates:
//! `update.next_words`, the id typed, and so the line `makiba upgrade --version X.Y.Z`. A release
//! not newer than what runs offers nothing; a read that failed leaves the offer of `latest`.
//!
//! A copy of the built `makiba` is installed at `prefix/bin/makiba` and its `up` starts `makibad`
//! from there. `curl` is a stand-in first in `PATH`, which writes down every call and answers with
//! the manifest the test wrote, or fails while there is none. The base and `claude` are stand-ins,
//! and nothing uses the network. Waits are on records and on that list of calls; the time cap only
//! ends a hang. `makibad` reads one release at a time and starts the next read only once the last
//! result is written, so two calls made after a moment mean a whole read after it was taken in.

mod common;

use common::makibad;
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const RUNNING: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://example.com/releases";
const WAIT: Duration = Duration::from_secs(60);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
}

impl Case {
    /// A `makiba` at `installed` under the case's folder, not started yet.
    fn at(installed: &str) -> Case {
        let dir = common::exe::private_folder("release-named-");
        let root = fs::canonicalize(dir.path()).unwrap();
        let file = root.join(installed);
        let c = Case {
            _dir: dir,
            root,
            file,
        };
        for d in ["shims", "tmp", "run"] {
            fs::create_dir_all(c.p(d)).unwrap();
        }
        fs::create_dir_all(c.file.parent().unwrap()).unwrap();
        // not an executable: a run folder, kept to its owner
        let owner = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        fs::set_permissions(c.p("run"), owner).unwrap();
        let (a, b, patch) = makiba::agents::version::LOWEST;
        c.script("claude", &format!("echo '{a}.{b}.{patch} (Claude Code)'"));
        c.script("hc", ":");
        c.script(
            "curl",
            &format!(
                "echo \"$@\" >> '{calls}'\ncat '{manifest}' 2>/dev/null || exit 22",
                calls = c.p("calls").display(),
                manifest = c.p("manifest.json").display(),
            ),
        );
        common::exe::copy(std::path::Path::new(MAKIBA), &c.file);
        c
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.p("shims").join(name);
        common::exe::write(&path, format!("#!/bin/sh\n{body}\n"));
    }

    /// The person's login shell: only what is set here.
    fn login(&self, c: &mut Command) {
        let path = format!(
            "{}:{}",
            self.p("shims").display(),
            std::env::var("PATH").unwrap()
        );
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", path)
            .env("TMPDIR", self.p("tmp"))
            .env("HOME", self.p("home"))
            .env("XDG_CONFIG_HOME", self.p("config"))
            .env("XDG_STATE_HOME", self.p("state"))
            .env("XDG_RUNTIME_DIR", self.p("run"))
            .env("HC_BIN", self.p("shims/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_RELEASES_URL", RELEASES)
            .env("MAKIBA_RELEASE_READ_INTERVAL_MS", "100")
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null());
    }

    /// `up` by the installed file, once `makibad` recorded its start.
    fn up(&self) {
        let mut up = makibad::up(&self.root);
        up.with(|up| {
            let mut from = Command::new(&self.file);
            from.args(up.get_args());
            std::mem::swap(up, &mut from);
            self.login(up);
        });
        let out = up.output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        wait_until("the start's record", || {
            self.db()
                .query_row(
                    "SELECT count(*) FROM events WHERE kind = 'dispatcher_started'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .is_ok_and(|n| n > 0)
        });
    }

    fn db(&self) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(self.p("state/makiba/state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    /// The release named `version` is the latest from now on.
    fn latest(&self, version: &str) {
        let new = self.p("manifest.new");
        fs::write(&new, json!({"version": version}).to_string()).unwrap();
        fs::rename(new, self.p("manifest.json")).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Wait until a whole read made after this moment was taken in.
    fn read_again(&self) {
        let before = self.calls().len();
        wait_until("two more reads", || self.calls().len() >= before + 2);
    }

    /// The versions recorded, oldest first.
    fn records(&self) -> Vec<Option<String>> {
        let db = self.db();
        let mut q = db
            .prepare(
                "SELECT json_extract(payload_json, '$.version') FROM events
                 WHERE kind = 'release_read' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn recorded(&self, expected: &[Option<&str>]) {
        let expected: Vec<_> = expected.iter().map(|v| v.map(str::to_string)).collect();
        wait_until(&format!("the records {expected:?}"), || {
            self.records().len() >= expected.len()
        });
        assert_eq!(self.records(), expected);
    }

    /// What the installed `makiba` prints for `args`, as JSON.
    fn json(&self, args: &[&str]) -> Value {
        let mut c = Command::new(&self.file);
        c.args(args);
        self.login(&mut c);
        let out = c.output().unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr)))
    }

    fn update(&self) -> Value {
        self.json(&["screen", "model", "--lang", "en"])["model"]["update"].clone()
    }

    /// The line `screen confirm` gives for the control `update` and the text `typed`.
    fn line(&self, update: &Value, typed: &str) -> Value {
        let control = update.to_string();
        self.json(&["screen", "confirm", "--control", &control, "--typed", typed])["line"].clone()
    }

    fn pid(&self) -> Option<i32> {
        let lock = self.p("state/makiba/makibad.lock");
        let f = fs::File::open(&lock).ok()?;
        match f.try_lock() {
            Err(fs::TryLockError::WouldBlock) => fs::read_to_string(lock).ok()?.trim().parse().ok(),
            _ => None,
        }
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        if let Some(pid) = self.pid().filter(|p| *p > 1) {
            // SAFETY: a signal to the makibad this case started, which holds its lock.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while self.pid().is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[track_caller]
fn names(update: &Value, version: &str) {
    assert_eq!(
        update["next_words"],
        format!("New version: {version}"),
        "{update}"
    );
    assert_eq!(update["confirm"], json!({"act": "update", "id": version}));
    assert_eq!(
        update["words"]["type_words"],
        format!("Type {version} to update.")
    );
    assert_eq!(
        update["words"]["mismatch"],
        format!("What you typed is not {version}: nothing was done.")
    );
}

#[track_caller]
fn unnamed(update: &Value) {
    assert_eq!(update["next_words"], Value::Null, "{update}");
    assert_eq!(update["confirm"], json!({"act": "update", "id": "latest"}));
}

#[test]
fn the_newest_release_is_named_before_the_person_updates() {
    let c = Case::at("prefix/bin/makiba");
    c.latest("9.8.7");
    c.up();
    c.recorded(&[Some("9.8.7")]);
    assert_eq!(
        c.calls()[0].split(' ').next_back().unwrap(),
        format!("{RELEASES}/latest/download/manifest.json")
    );
    assert_eq!(
        c.json(&["status", "--json"])["makibad"]["latest_release"],
        "9.8.7"
    );
    let update = c.update();
    names(&update, "9.8.7");
    assert_eq!(c.line(&update, "9.8.7"), "makiba upgrade --version 9.8.7");
    assert_eq!(c.line(&update, "latest"), Value::Null);

    // The same release read again is not recorded again.
    c.read_again();
    c.recorded(&[Some("9.8.7")]);

    c.latest("9.8.8");
    c.recorded(&[Some("9.8.7"), Some("9.8.8")]);
    names(&c.update(), "9.8.8");
    // The control shown before still installs what it named.
    assert_eq!(c.line(&update, "9.8.7"), "makiba upgrade --version 9.8.7");

    // What runs is the newest, or newer than it: nothing is offered.
    c.latest(RUNNING);
    c.recorded(&[Some("9.8.7"), Some("9.8.8"), Some(RUNNING)]);
    assert_eq!(c.update(), Value::Null);
    c.latest("0.0.1");
    c.recorded(&[Some("9.8.7"), Some("9.8.8"), Some(RUNNING), Some("0.0.1")]);
    assert_eq!(c.update(), Value::Null);

    // A read that fails leaves the version out.
    fs::remove_file(c.p("manifest.json")).unwrap();
    let all = [
        Some("9.8.7"),
        Some("9.8.8"),
        Some(RUNNING),
        Some("0.0.1"),
        None,
    ];
    c.recorded(&all);
    unnamed(&c.update());
    c.read_again();
    c.recorded(&all);
}

#[test]
fn a_first_read_that_gives_no_version_records_nothing() {
    let c = Case::at("prefix/bin/makiba");
    // Not a version: as unreadable as no manifest.
    c.latest("9.8; rm");
    c.up();
    c.read_again();
    assert_eq!(c.records(), Vec::<Option<String>>::new());
    unnamed(&c.update());
}

#[test]
fn a_makibad_that_cannot_update_itself_reads_no_release() {
    let c = Case::at("prefix/other/makiba");
    c.latest("9.8.7");
    c.up();
    // Two later heartbeats: the loop has gone round since its start.
    let beat = || -> String {
        c.db()
            .query_row("SELECT heartbeat_at FROM dispatcher", [], |r| r.get(0))
            .unwrap()
    };
    for _ in 0..2 {
        let last = beat();
        wait_until("a heartbeat", || beat() != last);
    }
    assert_eq!(c.calls(), Vec::<String>::new());
    assert_eq!(c.records(), Vec::<Option<String>>::new());
}

#[test]
fn the_model_reads_the_release_against_the_running_version() {
    let model = |version: Value, latest: Value, lang: &str| {
        let status = json!({"makibad": {"running": true, "can_upgrade": true, "version": version,
                                        "latest_release": latest}});
        screen::model(&status, 0, &Words::new(lang))["update"].clone()
    };
    // Compared as numbers, not as text.
    names(&model(json!("0.9.0"), json!("0.10.0"), "en"), "0.10.0");
    assert_eq!(model(json!("0.10.0"), json!("0.9.0"), "en"), Value::Null);
    // A running version that cannot be read hides no release.
    names(&model(Value::Null, json!("1.0.0"), "en"), "1.0.0");
    unnamed(&model(json!("0.3.0"), json!("v1.0.0"), "en"));
    // The Japanese is written as escapes: tools/check_language.py allows none here.
    assert_eq!(
        model(json!("0.3.0"), json!("9.8.7"), "ja")["next_words"],
        "\u{65b0}\u{3057}\u{3044}\u{30d0}\u{30fc}\u{30b8}\u{30e7}\u{30f3}: 9.8.7"
    );
}
