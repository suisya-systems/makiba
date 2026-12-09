//! Issue 1746 (goal G10, "It installs as one binary"): `sh install.sh --with-base` installs makiba
//! and the herdr-core release this makiba pins, and no version is given.
//!
//! The releases of both are folders read through `file://`. makiba's archive holds the built
//! makiba, so the pin and the base's installer are the ones it really carries.

mod common;

use makiba::base::version::PINNED;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGETS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];
const CORE: &str = "#!/bin/sh\necho the new core\n";

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh")
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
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
    String::from_utf8_lossy(&out.stdout)[..64].to_string()
}

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    /// Releases of both; `makiba` puts the executable in makiba's archive.
    fn new(makiba: impl Fn(&Path)) -> Env {
        let e = Env {
            dir: common::exe::private_folder("makiba-1746-"),
        };
        for d in ["stage", "prefix", "scratch"] {
            fs::create_dir(e.p(d)).unwrap();
        }
        makiba(&e.p("stage/makiba"));
        fs::write(e.p("stage/herdr-core"), CORE).unwrap();
        e.release(
            &e.p("rel/latest/download"),
            "makiba",
            |t| format!("makiba-{VERSION}-{t}.tar.gz"),
            VERSION,
        );
        e.release(
            &e.p("base").join("core").join(PINNED),
            "herdr-core",
            |_| "herdr-core.tar.gz".to_string(),
            PINNED,
        );
        e
    }

    /// The real makiba in the release.
    fn real() -> Env {
        Env::new(|p| common::exe::copy(Path::new(MAKIBA), p))
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// In `folder`, one archive of `member`, linked under each target's name, and the manifest.
    fn release(&self, folder: &Path, member: &str, name: impl Fn(&str) -> String, version: &str) {
        fs::create_dir_all(folder).unwrap();
        let archive = folder.join("archive");
        let tar = Command::new("tar")
            .arg("czf")
            .arg(&archive)
            .arg("-C")
            .arg(self.p("stage"))
            .arg(member)
            .status()
            .expect("tar runs");
        assert!(tar.success());
        let sha = sha256(&archive);
        let entries = TARGETS.map(|t| {
            let file = folder.join(name(t));
            if !file.exists() {
                fs::hard_link(&archive, &file).unwrap();
            }
            format!(
                r#""{t}": {{"url": "file://{}", "sha256": "{sha}"}}"#,
                file.display()
            )
        });
        fs::write(
            folder.join("manifest.json"),
            format!(
                r#"{{"version": "{version}", "targets": {{{}}}}}"#,
                entries.join(",")
            ),
        )
        .unwrap();
    }

    /// Changes the archive of the release in `folder` after its manifest was made.
    fn alter(&self, folder: &str) {
        let a = self.p(folder).join("archive");
        let mut bytes = fs::read(&a).unwrap();
        bytes.push(0);
        // The other names are links to the same file.
        fs::write(&a, bytes).unwrap();
    }

    /// The one command, with `first` ahead on PATH.
    fn install(&self, first: &Path) -> Output {
        let path = format!(
            "{}:{}",
            first.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("sh")
            .arg(script())
            .args(["--with-base", "--prefix"])
            .arg(self.p("prefix"))
            .env("PATH", path)
            .env("TMPDIR", self.p("scratch"))
            .env(
                "MAKIBA_RELEASES_URL",
                format!("file://{}", self.p("rel").display()),
            )
            .env(
                "HERDR_RELEASES_URL",
                format!("file://{}", self.p("base").display()),
            )
            .env("MAKIBA_BASE_PINNED", "9.9.9")
            .env_remove("MAKIBA_ACTOR")
            .env_remove("HC_BIN")
            .output()
            .expect("sh runs")
    }

    fn bin(&self) -> PathBuf {
        self.p("prefix/bin")
    }

    fn left(&self, rel: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.p(rel))
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn assert_refused(&self, out: &Output, code: i32) {
        assert_eq!(out.status.code(), Some(code), "{}", text(out));
        assert!(
            self.left("prefix/bin").is_empty(),
            "{:?}",
            self.left("prefix/bin")
        );
        assert!(
            self.left("scratch").is_empty(),
            "{:?}",
            self.left("scratch")
        );
    }

    fn assert_both_placed(&self, out: &Output) {
        assert_eq!(
            self.left("prefix/bin"),
            ["hc", "herdr-core", "makiba"],
            "{}",
            text(out)
        );
        assert!(self.left("scratch").is_empty());
        let run = Command::new(self.bin().join("makiba"))
            .arg("--version")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            format!("makiba {VERSION}\n")
        );
        assert_eq!(fs::read_to_string(self.bin().join("hc")).unwrap(), CORE);
    }
}

#[test]
fn one_command_installs_makiba_and_the_base_it_pins() {
    let e = Env::real();
    let out = e.install(&e.bin());
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    e.assert_both_placed(&out);
    assert!(
        text(&out).contains(&format!("herdr-core {PINNED}")),
        "{}",
        text(&out)
    );
}

#[test]
fn a_changed_archive_of_makiba_places_neither() {
    let e = Env::real();
    e.alter("rel/latest/download");
    let out = e.install(&e.bin());
    e.assert_refused(&out, 6);
}

#[test]
fn a_changed_archive_of_the_base_places_neither() {
    let e = Env::real();
    e.alter(&format!("base/core/{PINNED}"));
    let out = e.install(&e.bin());
    e.assert_refused(&out, 9);
    let said = text(&out);
    assert!(said.contains("SHA-256"), "{said}");
    assert!(said.contains("makiba was not installed"), "{said}");
}

#[test]
fn another_hc_first_in_path_is_named() {
    let e = Env::real();
    let other = e.p("other");
    fs::create_dir(&other).unwrap();
    common::exe::write(&other.join("hc"), "#!/bin/sh\necho old\n");
    let out = e.install(&other);
    assert_eq!(out.status.code(), Some(10), "{}", text(&out));
    e.assert_both_placed(&out);
    let named = other.join("hc").display().to_string();
    assert!(text(&out).contains(&named), "{}", text(&out));
}

#[test]
fn a_makiba_without_the_bases_installer_places_neither() {
    for other in ["exit 2", "echo something else"] {
        let body = format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'makiba {VERSION}' ;; *) {other} ;; esac\n"
        );
        let e = Env::new(|p| common::exe::write(p, &body));
        let out = e.install(&e.bin());
        e.assert_refused(&out, 9);
        assert!(
            text(&out).contains("does not carry the base's installer"),
            "{}",
            text(&out)
        );
    }
}
