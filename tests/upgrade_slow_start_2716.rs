//! Issue 2716: the command that asked `makibad` to upgrade says `the upgrade did not start` only
//! of a run that has ended. The run holds the lock of the installed file's folder from before it
//! starts (`makibad` hands it over), so while that lock is held a run without a result is still
//! starting, however long that takes, and can still go on to replace the file.
//!
//! The door here is a stand-in that accepts the request and plays the run: it holds the lock or
//! not, and writes the result or not.

mod common;

use makiba::spec::ErrorKind;
use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Longer than any bound on the start alone that the command has had (30 s). It is how long the
/// stand-in run takes to write its result, not a wait for anything.
const SLOW: Duration = Duration::from_secs(33);

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// An installed makiba, a person key, and the folders the door and the run use.
    fn new() -> Case {
        let dir = common::exe::private_folder("slow-upgrade-");
        let root = fs::canonicalize(dir.path()).unwrap();
        let c = Case { _dir: dir, root };
        for d in ["prefix/bin", "run/makiba", "config/makiba", "state/makiba"] {
            fs::create_dir_all(c.p(d)).unwrap();
        }
        for d in ["run", "run/makiba"] {
            // not an executable: a run folder, kept to its owner
            fs::set_permissions(c.p(d), fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(c.p("config/makiba/person.key"), "key\n").unwrap();
        common::exe::copy(
            Path::new(env!("CARGO_BIN_EXE_makiba")),
            &c.p("prefix/bin/makiba"),
        );
        c
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// The door: it accepts one request, naming `record`, the lock's folder and the log, and hands
    /// the lock of that folder to `run` when `locked`, as `makibad` hands it to the run.
    fn door(&self, locked: bool, run: impl FnOnce(PathBuf, Option<fs::File>) + Send + 'static) {
        let door = common::stand_in::listen(&self.p("run/makiba/door.sock"));
        let (record, bin, log) = (
            self.p("result.json"),
            self.p("prefix/bin"),
            self.p("state/makiba/upgrade.log"),
        );
        std::thread::spawn(move || {
            for mut stream in door.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let lock = locked.then(|| {
                    let f = fs::File::open(&bin).unwrap();
                    f.try_lock().unwrap();
                    f
                });
                let answer = json!({"ok": true, "result": {"upgrade": "accepted",
                    "record": record, "bin": bin, "log": log}});
                writeln!(stream, "{answer}").unwrap();
                drop(stream);
                run(record, lock);
                break;
            }
        });
    }

    /// `makiba upgrade` as the screen's exec starts it: a base's variable and the person key.
    fn upgrade(&self) -> Output {
        Command::new(self.p("prefix/bin/makiba"))
            .arg("upgrade")
            .env_clear()
            .env("HOME", self.p("home"))
            .env("XDG_CONFIG_HOME", self.p("config"))
            .env("XDG_STATE_HOME", self.p("state"))
            .env("XDG_RUNTIME_DIR", self.p("run"))
            .env("MAKIBA_PERSON_KEY", self.p("config/makiba/person.key"))
            .env("HC_SESSION", "makiba")
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\n{}{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_run_that_is_slow_to_record_its_start_is_waited_for() {
    let c = Case::new();
    c.door(true, |record, lock| {
        std::thread::sleep(SLOW);
        fs::write(
            record,
            json!({"state": "done", "kind": null, "line": "makiba: slow"}).to_string(),
        )
        .unwrap();
        drop(lock);
    });
    let out = c.upgrade();
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("makiba: slow"), "{said}");
    // Meanwhile the person was told once, on standard output (the first line of standard error is
    // what the screen shows of a failure), that it is still waited for and which log to read.
    let meanwhile: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("has not started yet"))
        .map(str::to_string)
        .collect();
    assert_eq!(meanwhile.len(), 1, "{said}");
    assert!(meanwhile[0].contains("upgrade.log"), "{said}");
}

#[test]
fn a_run_that_ended_without_a_record_did_not_start() {
    let c = Case::new();
    c.door(false, |_, _| {});
    let out = c.upgrade();
    let said = text(&out);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{said}"
    );
    assert!(said.contains("the upgrade did not start; see "), "{said}");
    assert!(said.contains("upgrade.log"), "{said}");
}
