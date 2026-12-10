//! Issue 1895 (goal G10, "It installs as one binary"): the installer ends by naming `makiba up`,
//! and `makiba` with no argument, before the first `up`, says the same first.
//!
//! The installer runs against a release folder read through `file://`, whose `makiba` is a small
//! script; the bare command is the built one, on a temporary state folder.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const TARGETS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];
const NEXT: &str = "next, in your own login shell, run:";

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn sha256(file: &Path) -> String {
    let out = Command::new("sha256sum")
        .arg(file)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(file)
                .output()
        })
        .expect("sha256sum or shasum");
    stdout(&out)[..64].to_string()
}

/// A release of 1.2.3 whose `makiba` is the script `body`.
fn release(body: &str) -> tempfile::TempDir {
    let dir = common::exe::private_folder("makiba-1895-");
    let at = |rel: &str| dir.path().join(rel);
    let folder = at("rel/latest/download");
    for d in [&folder, &at("stage"), &at("scratch")] {
        fs::create_dir_all(d).unwrap();
    }
    common::exe::write(&at("stage/makiba"), body);
    let archive = folder.join("archive");
    let tar = Command::new("tar")
        .arg("czf")
        .arg(&archive)
        .arg("-C")
        .arg(at("stage"))
        .arg("makiba")
        .status()
        .expect("tar runs");
    assert!(tar.success());
    let sha = sha256(&archive);
    let entries = TARGETS.map(|t| {
        let file = folder.join(format!("makiba-1.2.3-{t}.tar.gz"));
        fs::hard_link(&archive, &file).unwrap();
        format!(
            r#""{t}": {{"url": "file://{}", "sha256": "{sha}"}}"#,
            file.display()
        )
    });
    fs::write(
        folder.join("manifest.json"),
        format!(
            r#"{{"version": "1.2.3", "targets": {{{}}}}}"#,
            entries.join(",")
        ),
    )
    .unwrap();
    dir
}

const PLAIN: &str = "#!/bin/sh\necho 'makiba 1.2.3'\n";

/// `sh install.sh` run in the release's folder, with `ahead` first on PATH when given.
fn install(dir: &Path, args: &[&str], ahead: Option<&Path>) -> Output {
    let path = std::env::var("PATH").unwrap_or_default();
    let path = match ahead {
        Some(a) => format!("{}:{path}", a.display()),
        None => path,
    };
    Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh"))
        .args(args)
        .current_dir(dir)
        .env("PATH", path)
        .env("TMPDIR", dir.join("scratch"))
        .env(
            "MAKIBA_RELEASES_URL",
            format!("file://{}", dir.join("rel").display()),
        )
        .output()
        .expect("sh runs")
}

fn last_line(o: &Output) -> String {
    assert_eq!(o.status.code(), Some(0), "{}", stderr(o));
    stdout(o).lines().last().unwrap_or_default().to_string()
}

#[test]
fn the_installer_ends_with_makiba_up_when_its_folder_is_in_path() {
    let r = release(PLAIN);
    let prefix = r.path().join("prefix");
    let out = install(
        r.path(),
        &["--prefix", prefix.to_str().unwrap()],
        Some(&prefix.join("bin")),
    );
    assert_eq!(last_line(&out), format!("install.sh: {NEXT} makiba up"));
}

#[test]
fn the_installer_names_the_full_path_when_its_folder_is_not_in_path() {
    let r = release(PLAIN);
    let prefix = r.path().join("prefix");
    let out = install(r.path(), &["--prefix", prefix.to_str().unwrap()], None);
    assert_eq!(
        last_line(&out),
        format!("install.sh: {NEXT} {}/bin/makiba up", prefix.display())
    );
}

/// The line is run as it is printed: it must reach the installed file.
#[test]
fn the_full_path_runs_as_printed_when_it_needs_quotes_or_was_given_relative() {
    let r = release("#!/bin/sh\ncase $1 in up) echo is up ;; *) echo 'makiba 1.2.3' ;; esac\n");
    for prefix in ["it's here", "relative"] {
        let out = install(r.path(), &["--prefix", prefix], None);
        let line = last_line(&out);
        let command = line
            .strip_prefix(&format!("install.sh: {NEXT} "))
            .unwrap_or_else(|| panic!("{line}"));
        let ran = Command::new("sh")
            .args(["-c", command])
            .current_dir("/")
            .output()
            .unwrap();
        assert_eq!(stdout(&ran), "is up\n", "{command}: {}", stderr(&ran));
    }
}

/// Another herdr-core or hc comes first: `up` would take it, so the installer does not send there.
#[test]
fn an_install_that_found_another_base_first_does_not_name_up() {
    let r = release(
        "#!/bin/sh\ncase $1 in base) printf '#!/usr/bin/env bash\\nexit 3\\n' ;; \
         *) echo 'makiba 1.2.3' ;; esac\n",
    );
    let out = install(r.path(), &["--with-base", "--prefix", "prefix"], None);
    assert_eq!(out.status.code(), Some(10), "{}", stderr(&out));
    assert!(!stdout(&out).contains(NEXT), "{}", stdout(&out));
    assert!(!stderr(&out).contains(NEXT), "{}", stderr(&out));
}

/// `makiba` with no argument on the state folder `state`.
fn bare(home: &Path, state: PathBuf) -> Output {
    Command::new(MAKIBA)
        .env("HOME", home)
        .env("MAKIBA_STATE_DIR", state)
        .env_remove("MAKIBA_ACTOR")
        .output()
        .expect("makiba runs")
}

#[test]
fn bare_makiba_names_up_first_until_there_is_a_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");

    let before = bare(dir.path(), state.clone());
    assert_eq!(before.status.code(), Some(2), "{}", stderr(&before));
    assert!(!state.exists(), "asking makes nothing");

    fs::create_dir(&state).unwrap();
    fs::write(state.join("state.db"), "").unwrap();
    let after = bare(dir.path(), state);
    assert_eq!(after.status.code(), Some(2), "{}", stderr(&after));
    let help = stderr(&after);
    assert!(help.contains("Usage: makiba <COMMAND>"), "{help}");
    assert!(!help.contains(NEXT), "{help}");

    assert_eq!(stderr(&before), format!("makiba: {NEXT} makiba up\n{help}"));
}

/// A ledger that cannot be looked for says nothing about the first `up`.
#[test]
fn bare_makiba_says_nothing_more_when_the_ledger_cannot_be_looked_for() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("a-file");
    fs::write(&state, "").unwrap();
    let out = bare(dir.path(), state);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(!stderr(&out).contains(NEXT), "{}", stderr(&out));
}
