//! Issue 2055 (slice A): a folder the review reader is given has each credential-named entry inside
//! it masked where it shows, and a folder that cannot be read is not given. Judged through
//! `review::program_mounts` with a system folder of the test's own: a bind's source is read where
//! it really lies (bubblewrap follows a source link), and a later `--tmpfs` or `/dev/null` bind
//! over the place counts as a mask. The cases beside #2041's (tests/allow_lists_credentials_2041.rs):
//! entries at any depth, a credential-named folder, the `node_modules` root (the second folder
//! `program_mounts` gives), a credential-named link into a system folder, source files named
//! `credentials.*` that stay shown, and an unreadable folder.

use makiba::daemon::review::program_mounts;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `at` to `target` (absolute).
fn link(target: &Path, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

fn real(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// A system folder of the test's own, holding a shell.
fn system() -> PathBuf {
    let s = new_dir().join("usr");
    touch(&s.join("bin/sh"));
    s
}

/// A bind's source, its destination and its index among the arguments.
type Bind = (PathBuf, PathBuf, usize);

/// The binds and masks (path, index) of bubblewrap's arguments `a`.
fn mounts(a: &[String]) -> (Vec<Bind>, Vec<(PathBuf, usize)>) {
    let mut binds = vec![];
    let mut masks = vec![];
    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "--ro-bind" | "--bind" | "--ro-bind-try" | "--bind-try" => {
                if a[i + 1] == "/dev/null" {
                    masks.push((PathBuf::from(&a[i + 2]), i));
                } else {
                    binds.push((PathBuf::from(&a[i + 1]), PathBuf::from(&a[i + 2]), i));
                }
                i += 3;
            }
            "--symlink" | "--setenv" => i += 3,
            "--tmpfs" => {
                masks.push((PathBuf::from(&a[i + 1]), i));
                i += 2;
            }
            "--proc" | "--dev" | "--chdir" | "--dir" | "--remount-ro" => i += 2,
            "--" => break,
            f => panic!("an argument this test cannot read: {f} in {a:?}"),
        }
    }
    (binds, masks)
}

/// Whether the place `p` (a real path) shows inside the boundary that `a` builds: a bind whose
/// source really lies at or above it shows it at the destination, unless a later mask covers it.
fn shows(a: &[String], p: &Path) -> bool {
    let (binds, masks) = mounts(a);
    binds.iter().any(|(src, dst, i)| {
        let Ok(rel) = p.strip_prefix(real(src)) else {
            return false;
        };
        let at = dst.join(rel);
        !masks.iter().any(|(m, j)| j > i && at.starts_with(m))
    })
}

fn mounts_for(system: &Path, home: &Path, program: &Path) -> Vec<String> {
    program_mounts(&[system], program, Some(home), &[]).unwrap()
}

/// A program folder `home/opt/codex`, reached through `home/bin/codex`.
fn codex_home() -> PathBuf {
    let home = new_dir();
    touch(&home.join("opt/codex/codex"));
    link(&home.join("opt/codex/codex"), &home.join("bin/codex"));
    home
}

#[test]
fn credential_named_entries_at_any_depth_of_a_program_folder_are_masked() {
    let system = system();
    let home = codex_home();
    let dir = home.join("opt/codex");
    let hidden = [
        ".netrc",
        ".yarnrc.yml",
        "lib/a/b/credentials.json",
        "credentials/token",
        "lib/.bunfig.toml",
    ];
    let kept = ["lib/src/credentials.rs", "lib/credentials.py"];
    for f in hidden.iter().chain(kept.iter()) {
        touch(&dir.join(f));
    }
    let a = mounts_for(&system, &home, &home.join("bin/codex"));
    assert!(
        shows(&a, &dir.join("codex")),
        "the program is not given: {a:?}"
    );
    for f in hidden {
        assert!(!shows(&a, &dir.join(f)), "{f} shows: {a:?}");
    }
    assert!(
        !shows(&a, &dir.join("credentials")),
        "the credential-named folder shows: {a:?}"
    );
    for f in kept {
        assert!(
            shows(&a, &dir.join(f)),
            "the source file {f} is masked: {a:?}"
        );
    }
}

#[test]
fn a_credential_named_entry_in_the_node_modules_root_is_masked() {
    let system = system();
    let home = new_dir();
    let modules = home.join("n/lib/node_modules");
    touch(&modules.join("pkg/bin/run"));
    touch(&modules.join("other/.npmrc"));
    touch(&modules.join("other/index.js"));
    let a = mounts_for(&system, &home, &modules.join("pkg/bin/run"));
    assert!(
        shows(&a, &modules.join("pkg/bin/run")),
        "the program is not given: {a:?}"
    );
    assert!(
        shows(&a, &modules.join("other/index.js")),
        "the node_modules root is not given: {a:?}"
    );
    assert!(
        !shows(&a, &modules.join("other/.npmrc")),
        "the .npmrc shows: {a:?}"
    );
}

#[test]
fn a_credential_named_link_into_a_system_folder_is_masked_at_its_target() {
    let system = system();
    let home = codex_home();
    let token = system.join("share/tok");
    touch(&token);
    link(&token, &home.join("opt/codex/credentials.toml"));
    let a = mounts_for(&system, &home, &home.join("bin/codex"));
    assert!(
        shows(&a, &system.join("bin/sh")),
        "the system folder is not given: {a:?}"
    );
    assert!(
        shows(&a, &home.join("opt/codex/codex")),
        "the program is not given: {a:?}"
    );
    assert!(!shows(&a, &token), "the link's target shows: {a:?}");
}

#[test]
fn a_program_folder_that_cannot_be_read_is_not_given() {
    let system = system();
    let home = codex_home();
    let dir = home.join("opt/codex");
    touch(&dir.join("lib/x"));
    let locked = dir.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let a = if readable {
        vec![]
    } else {
        mounts_for(&system, &home, &home.join("bin/codex"))
    };
    // not an executable: a folder's mode given back so the folder can be removed, nothing runs it
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !readable,
        "{} can be read at mode 000 (run as root?): the case cannot be judged",
        locked.display()
    );
    let (binds, _) = mounts(&a);
    assert!(
        !binds.iter().any(|(src, _, _)| dir.starts_with(real(src))),
        "the unreadable program folder is given: {a:?}"
    );
    assert!(
        !shows(&a, &dir.join("lib/x")),
        "the folder's content shows: {a:?}"
    );
    assert!(
        shows(&a, &dir.join("codex")),
        "the program file is not given alone: {a:?}"
    );
}
