//! Issue 2066, diff review round 1: a mount whose source lies inside a place the plan covers (the
//! folder a credential-named link in another mount leads to, or an extra mount left out) is not
//! given, whether it is an extra mount or a program's own folder: a mask only covers places inside
//! a bind's source, so a bind made inside a covered place would show what the cover hides. Judged
//! through `review::plan_mounts` as tests/push_local_mounts_2066.rs judges it.

use makiba::daemon::review::{MountPlan, plan_mounts};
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

#[test]
fn an_extra_inside_the_target_of_a_credential_link_is_not_given() {
    let system = system();
    let home = new_dir();
    touch(&home.join("vault/subdir/token"));
    touch(&home.join("a/plain"));
    link(&home.join("vault"), &home.join("a/credentials"));
    let extra = [
        (home.join("a"), home.join("a")),
        (home.join("vault/subdir"), home.join("vault/subdir")),
    ];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    assert!(
        !shows(&a, &home.join("vault/subdir/token")),
        "a file inside the credential link's target shows through another extra: {a:?}"
    );
    assert!(
        shows(&a, &home.join("a/plain")),
        "the extra is not given: {a:?}"
    );
}

#[test]
fn a_program_folder_inside_the_target_of_a_credential_link_is_not_given() {
    let system = system();
    let home = new_dir();
    touch(&home.join("vault/tool/prog"));
    touch(&home.join("vault/tool/token"));
    touch(&home.join("a/plain"));
    link(&home.join("vault"), &home.join("a/credentials"));
    let extra = [(home.join("a"), home.join("a"))];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[home.join("vault/tool/prog")],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    for p in ["vault/tool/token", "vault/tool/prog"] {
        assert!(
            !shows(&a, &home.join(p)),
            "{p} inside the credential link's target shows through the program's folder: {a:?}"
        );
    }
}

#[test]
fn an_extra_inside_an_extra_left_out_is_not_given() {
    let system = system();
    let home = new_dir();
    touch(&home.join("pylib/.pypirc"));
    touch(&home.join("pylib/site/x"));
    link(&home.join("pylib"), &home.join(".local/lib"));
    let extra = [
        (home.join(".local/lib"), home.join(".local/lib")),
        (home.join("pylib/site"), home.join("pylib/site")),
    ];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    assert!(
        !shows(&a, &home.join("pylib/site/x")),
        "a file of a left-out extra shows through an extra inside it: {a:?}"
    );
}
