//! Issue 1895: the command the installer ends with reaches the file it has just placed, also when
//! another `makiba` comes first on PATH, or the folder's name holds a backslash.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

const NEXT: &str = "install.sh: next, in your own login shell, run: ";

/// A release of 1.2.3 whose `makiba` says `new up` to `up`.
fn release() -> tempfile::TempDir {
    let dir = common::exe::private_folder("makiba-1895-runs-");
    let at = |rel: &str| dir.path().join(rel);
    let folder = at("rel/latest/download");
    for d in [&folder, &at("stage"), &at("scratch"), &at("old")] {
        fs::create_dir_all(d).unwrap();
    }
    common::exe::write(
        &at("stage/makiba"),
        "#!/bin/sh\ncase $1 in up) echo new up ;; *) echo 'makiba 1.2.3' ;; esac\n",
    );
    common::exe::write(&at("old/makiba"), "#!/bin/sh\necho old\n");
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
    let sum = Command::new("sha256sum")
        .arg(&archive)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(&archive)
                .output()
        })
        .expect("sha256sum or shasum");
    let sha = String::from_utf8_lossy(&sum.stdout)[..64].to_string();
    let entries = [
        "linux-x86_64",
        "linux-aarch64",
        "macos-aarch64",
        "macos-x86_64",
    ]
    .map(|t| {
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

/// Installs under `prefix` with PATH `path`, then types the printed command with the same PATH.
fn typed(dir: &Path, prefix: &str, path: &str) -> String {
    let out = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh"))
        .args(["--prefix", prefix])
        .current_dir(dir)
        .env("PATH", path)
        .env("TMPDIR", dir.join("scratch"))
        .env(
            "MAKIBA_RELEASES_URL",
            format!("file://{}", dir.join("rel").display()),
        )
        .output()
        .expect("sh runs");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{said}");
    let command = said
        .lines()
        .last()
        .and_then(|l| l.strip_prefix(NEXT))
        .unwrap_or_else(|| panic!("{said}"));
    let ran = Command::new("sh")
        .args(["-c", command])
        .current_dir("/")
        .env("PATH", path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&ran.stdout).into_owned()
}

#[test]
fn another_makiba_earlier_in_path_is_not_the_one_named() {
    let r = release();
    let path = format!(
        "{}:{}:{}",
        r.path().join("old").display(),
        r.path().join("prefix/bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let prefix = r.path().join("prefix");
    assert_eq!(typed(r.path(), prefix.to_str().unwrap(), &path), "new up\n");
}

#[test]
fn a_folder_with_a_backslash_is_named_as_it_is() {
    let r = release();
    let path = std::env::var("PATH").unwrap_or_default();
    assert_eq!(typed(r.path(), r"a\nb", &path), "new up\n");
}
