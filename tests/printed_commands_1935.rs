//! Issue 1935: a value put into a command the person copies is quoted.
//!
//! Each printed command is built with a value holding a space, both quotes, `$`, `;` and a
//! newline, then read by `sh`: the value has to arrive as one argument, as it was. Where a line
//! is made with its control characters taken out (the `chmod` and `.` lines), or where a value
//! with one gets no line (a typed setting), the case says so.
//!
//! A command no case here reaches is held by `no_command_names_this_makiba_unquoted`, which
//! reads the sources.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::prereq::{self, Family, Problem};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// No `/`, so it can name a folder too.
const VALUE: &str = "a b'c\"d $x;e\nf";

/// The words `sh` reads in `command`.
fn words(command: &str) -> Vec<String> {
    let script = format!("set -- {command}\nfor a; do printf '%s\\0' \"$a\"; done");
    let out = Command::new("sh").args(["-c", &script]).output().unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "sh does not read {command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8(out.stdout).unwrap();
    said.split_terminator('\0').map(String::from).collect()
}

/// The backticked commands of `text` that hold [`VALUE`].
fn ticked(text: &str) -> Vec<&str> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|c| c.contains("e\nf"))
        .collect()
}

/// What is between the last `before` of `text` and the `after` that follows it.
fn between<'a>(text: &'a str, before: &str, after: &str) -> &'a str {
    let (_, rest) = text
        .rsplit_once(before)
        .unwrap_or_else(|| panic!("no {before:?} in: {text}"));
    let (found, _) = rest
        .split_once(after)
        .unwrap_or_else(|| panic!("no {after:?} after {before:?} in: {text}"));
    found
}

#[test]
fn the_lines_that_name_the_base_session() {
    let attach = makiba::base::attach_command(VALUE, "secretary");
    let session = format!("HC_SESSION={VALUE}");
    assert_eq!(words(&attach), [&session, "hc", "attach", "secretary"]);

    let app = makiba::base::app_register_command(VALUE);
    assert_eq!(
        words(&app),
        [
            "hc.exe",
            "machine",
            "add",
            "wsl",
            "--name",
            VALUE,
            "--session",
            VALUE
        ]
    );

    // A plain name is printed as it was.
    assert_eq!(
        makiba::base::attach_command("makiba", "secretary"),
        "HC_SESSION=makiba hc attach secretary"
    );
    assert_eq!(
        makiba::base::app_register_command("makiba"),
        "hc.exe machine add wsl --name makiba --session makiba"
    );
}

#[test]
fn the_ways_out_of_a_core_name_this_makiba_as_one_word() {
    let both = [vec![VALUE, "down", "--stop-base"], vec![VALUE, "up"]];

    let lacks = makiba::base::lacks_environment("makiba", 7, &[], VALUE);
    let said: Vec<_> = ticked(&lacks).into_iter().map(words).collect();
    assert_eq!(said, both, "{lacks}");

    let started = makiba::base::started_other_version("makiba", "0.0.1", VALUE);
    let said: Vec<_> = ticked(&started).into_iter().map(words).collect();
    assert_eq!(said, both, "{started}");
}

#[test]
fn the_lines_of_what_up_misses() {
    let open = Problem::RuntimeOpen(PathBuf::from(VALUE), true);
    let said = prereq::lines(Family::Other, &[open]);
    // A control character of this path is made a space before it is quoted.
    assert_eq!(
        words(between(&format!("{}\0", said[1]), "you can read: ", "\0")),
        ["chmod", "700", &VALUE.replace('\n', " ")]
    );

    let who = Problem::Identity {
        name: Some(VALUE.into()),
        email: Some(VALUE.into()),
        proposed: true,
    };
    let said: Vec<_> = prereq::lines(Family::Other, &[who])
        .iter()
        .filter_map(|l| l.strip_prefix("    "))
        .map(words)
        .collect();
    let set = |key| vec!["git", "config", "--global", key, VALUE];
    assert_eq!(said, [set("user.name"), set("user.email")]);
}

#[test]
fn the_line_that_reads_the_login_profile() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let home = root.join(VALUE);
    fs::create_dir_all(&home).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    fs::write(
        home.join(".profile"),
        "export XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"\n",
    )
    .unwrap();
    let out = makibad::up(&root)
        .env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&root))
        .env("PATH", root.join("bin"))
        .env("HOME", &home)
        .env("SHELL", "/bin/bash")
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    // A control character of this path is made a space before it is quoted.
    let profile = home.join(".profile").display().to_string();
    assert_eq!(
        words(between(&said, "or run ", " in this one")),
        [".", &profile.replace('\n', " ")]
    );
}

#[test]
fn the_line_of_a_typed_setting() {
    let control = json!({"confirm": {"act": "setting", "key": "notify_command", "project": null}});
    let typed = VALUE.replace('\n', " ");
    let line = makiba::screen::confirmed(&control, &typed);
    assert_eq!(
        words(line.as_str().unwrap()),
        ["makiba", "config", "set", "notify_command", &typed]
    );
    // A value with a newline gets no line at all.
    assert_eq!(makiba::screen::confirmed(&control, VALUE), Value::Null);
}

#[test]
fn the_line_that_reads_a_setup_again() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let args = json!({"action": "show", "repo": VALUE, "read": 1});
    let Err(refused) = door.handle(Some(&person), "setup", args, None, false) else {
        panic!("a read that was never made is shown");
    };
    // The refusal writes the newline of the name out, in the command too.
    assert_eq!(
        words(between(&refused.message, "run makiba", " again")).as_slice(),
        ["setup", &VALUE.replace('\n', "\\n")],
        "{}",
        refused.message
    );
}

/// A root of the test's own whose installed `makiba` is under a folder named [`VALUE`].
struct Installed {
    _dir: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
}

impl Installed {
    fn new() -> Installed {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let file = root.join(VALUE).join("bin/makiba");
        for d in [file.parent().unwrap(), &root.join("shims")] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir(root.join("tmp")).unwrap();
        common::exe::copy(Path::new(MAKIBA), &file);
        let (a, b, c) = makiba::agents::version::LOWEST;
        script(
            &root.join("shims/claude"),
            &format!("echo '{a}.{b}.{c} (Claude Code)'"),
        );
        script(&root.join("shims/hc"), ":");
        Installed {
            _dir: dir,
            root,
            file,
        }
    }

    /// What the installed file says to `verb`, with only what is set here.
    fn says(&self, verb: &str, extra: &[(&str, String)]) -> String {
        let p = |rel: &str| self.root.join(rel);
        let path = std::env::var("PATH").unwrap();
        let out = Command::new(&self.file)
            .arg(verb)
            .env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", format!("{}:{path}", p("shims").display()))
            .env("TMPDIR", p("tmp"))
            .env("HOME", p("home"))
            .env("XDG_CONFIG_HOME", p("config"))
            .env("XDG_STATE_HOME", p("state"))
            .env("XDG_RUNTIME_DIR", p("run"))
            .env("HC_BIN", p("shims/hc"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .envs(extra.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn name(&self) -> String {
        self.file.display().to_string()
    }
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// A release 9.8.7 under `rel` that the installer takes.
fn release(root: &Path) -> String {
    let rel = root.join("rel");
    let v = rel.join("download/v9.8.7");
    let stage = root.join("stage");
    for d in [&v, &stage, &rel.join("latest/download")] {
        fs::create_dir_all(d).unwrap();
    }
    script(&stage.join("makiba"), "echo 'makiba 9.8.7'");
    for t in [
        "linux-x86_64",
        "linux-aarch64",
        "macos-aarch64",
        "macos-x86_64",
    ] {
        let st = Command::new("tar")
            .arg("czf")
            .arg(v.join(format!("makiba-9.8.7-{t}.tar.gz")))
            .arg("-C")
            .arg(&stage)
            .arg("makiba")
            .status()
            .unwrap();
        assert!(st.success());
    }
    let out = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-manifest.sh"))
        .args(["make", "9.8.7", &format!("file://{}", v.display())])
        .arg(&v)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let manifest = fs::read(v.join("manifest.json")).unwrap();
    fs::write(rel.join("latest/download/manifest.json"), manifest).unwrap();
    format!("file://{}", rel.display())
}

#[test]
fn an_upgrade_that_stops_names_the_installed_file_as_one_word() {
    let i = Installed::new();
    let nowhere = format!("file://{}", i.root.join("nowhere").display());
    let said = i.says("upgrade", &[("MAKIBA_RELEASES_URL", nowhere)]);
    assert!(said.contains("stopped at the install step"), "{said}");
    // `upgrade` prints its failure on one line: a newline of the name is a space there.
    let name = i.name().replace('\n', " ");
    assert_eq!(
        words(between(&said, "; run ", " again")),
        [&name, "upgrade"],
        "{said}"
    );

    // The release is taken; `down` then fails, as nothing was ever started here.
    let url = release(&i.root);
    let said = i.says("upgrade", &[("MAKIBA_RELEASES_URL", url)]);
    assert!(said.contains("stopped at the down step"), "{said}");
    assert_eq!(
        words(between(&format!("{said}\0"), "; run ", "\n\0")),
        [&name, "up"],
        "{said}"
    );
}

/// A stand-in core of session `makiba` under `root/run` that runs `version`.
fn core(root: &Path, version: &'static str) {
    let sockets = root.join("run/herdr-core");
    fs::create_dir_all(&sockets).unwrap();
    let listener = common::stand_in::listen(&sockets.join("makiba.sock"));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let r: Value = serde_json::from_str(&line).unwrap_or_default();
                let reply =
                    json!({"jsonrpc": "2.0", "id": r["id"], "result": {"version": version}});
                if writeln!(writer, "{reply}").is_err() {
                    break;
                }
            }
        }
    });
}

#[test]
fn up_on_an_older_core_names_this_makiba_as_one_word() {
    let i = Installed::new();
    core(&i.root, "0.0.1");
    let (k, v) = common::stand_in::ENV;
    let said = i.says("up", &[(k, v.to_string())]);
    let commands = ticked(&said);
    assert_eq!(commands.len(), 1, "{said}");
    assert_eq!(words(commands[0]), [&i.name(), "base", "upgrade"]);
}

/// The commands no case above reaches (`makiba base upgrade`'s way back, a core whose
/// environment cannot be read, the later steps of an upgrade) hold the quoted name too: no
/// source puts the name as it is into a command.
#[test]
fn no_command_names_this_makiba_unquoted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw = ["`{exe} ", "run {at} ", "then {at} ", "{at} up", "{at} down"];
    let mut found = Vec::new();
    for file in [
        "src/up.rs",
        "src/upgrade.rs",
        "src/base/mod.rs",
        "src/base/herdr.rs",
        "src/base/upgrade.rs",
    ] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        for (n, line) in text.lines().enumerate() {
            if raw.iter().any(|r| line.contains(r)) {
                found.push(format!("{file}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "unquoted:\n{}", found.join("\n"));
}
