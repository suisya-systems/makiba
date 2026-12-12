//! Issue 2066 (slice B of Issue 2055): the local acceptance run's mounts are one plan,
//! `review::plan_mounts`. The system folders are bound once; every program and extra mount is
//! bound; the scratch folder's writable bind comes after the masks of the state folder and before
//! the cache binds inside it; every credential-named entry is masked where any bind shows it; an
//! extra mount that cannot be read, or that is a link to a folder holding a credential-named entry,
//! is left out and hidden where another bind shows it; a file bound alone that such a place covers
//! is not bound; an extras-only plan binds no `/etc/resolv.conf`. Judged with a system folder, a
//! home and a scratch folder of the test's own: a bind's source is read where it really lies
//! (bubblewrap follows a source link), and a later `--tmpfs` or `/dev/null` bind over the place
//! counts as a mask (the reading of tests/credential_masks_2055.rs). The end-to-end case through
//! makibad's own push is tests/allow_lists_credentials_2041.rs.

use makiba::daemon::review::{MountPlan, plan_mounts};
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

/// The index of the first argument triple or pair `words` in `a`.
fn at(a: &[String], words: &[&str]) -> usize {
    a.windows(words.len())
        .position(|w| w.iter().zip(words).all(|(x, y)| x == y))
        .unwrap_or_else(|| panic!("{words:?} is not among the arguments: {a:?}"))
}

fn st(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Whether `dir` can still be listed after its mode was taken away (as when run as root).
fn listable(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok()
}

/// A folder's mode set, so that it can be listed and removed again; nothing runs it.
fn folder_mode(dir: &Path, mode: u32) {
    // not an executable: a folder's mode, nothing runs it
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn the_system_folders_are_bound_once_and_their_masks_stay() {
    let system = system();
    let home = system.join("home/u");
    touch(&home.join("opt/a/prog"));
    touch(&home.join("opt/b/prog"));
    touch(&home.join(".ssh/id_ed25519"));
    touch(&home.join(".npmrc"));
    touch(&home.join(".cargo/bin/cargo"));
    let extra = [(home.join(".cargo/bin"), home.join(".cargo/bin"))];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[home.join("opt/a/prog"), home.join("opt/b/prog")],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    let (binds, _) = mounts(&a);
    assert_eq!(
        binds.iter().filter(|(src, _, _)| *src == system).count(),
        1,
        "the system folder is not bound exactly once: {a:?}"
    );
    assert!(
        at(&a, &["--ro-bind", &st(&system), &st(&system)]) < at(&a, &["--tmpfs", &st(&home)]),
        "the home's tmpfs does not come after the system bind: {a:?}"
    );
    for p in [".ssh/id_ed25519", ".npmrc"] {
        assert!(!shows(&a, &home.join(p)), "{p} of the home shows: {a:?}");
    }
    for p in ["opt/a/prog", "opt/b/prog", ".cargo/bin/cargo"] {
        assert!(shows(&a, &home.join(p)), "{p} is not given: {a:?}");
    }
}

#[test]
fn a_credential_link_in_one_mount_is_masked_where_another_shows_its_target() {
    let system = system();
    let home = new_dir();
    let scratch = new_dir().join("scratch");
    let to = scratch.join("cargo/registry");
    std::fs::create_dir_all(&to).unwrap();
    touch(&home.join("opt/a/prog"));
    touch(&home.join("opt/a/plain2"));
    touch(&home.join("b/plain1"));
    touch(&home.join("b/other"));
    touch(&home.join("reg/index/x"));
    touch(&system.join("share/tok"));
    touch(&system.join("share/other"));
    // A link in program A's folder to a file of extra B, one in extra B to a file of program A's
    // folder, and one in the registry (bound into the scratch folder) to a file of the system's.
    link(&home.join("b/plain1"), &home.join("opt/a/credentials"));
    link(&home.join("opt/a/plain2"), &home.join("b/.npmrc"));
    link(
        &system.join("share/tok"),
        &home.join("reg/credentials.json"),
    );
    let extra = [
        (home.join("b"), home.join("b")),
        (home.join("reg"), to.clone()),
    ];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[home.join("opt/a/prog")],
        home: Some(&home),
        deny: &[],
        writable: Some(&scratch),
        extra: &extra,
    })
    .unwrap();
    for p in [
        home.join("b/plain1"),
        home.join("opt/a/plain2"),
        system.join("share/tok"),
    ] {
        assert!(
            !shows(&a, &p),
            "the link's target {} shows: {a:?}",
            p.display()
        );
    }
    for p in [
        home.join("b/other"),
        home.join("opt/a/prog"),
        home.join("reg/index/x"),
        system.join("share/other"),
    ] {
        assert!(shows(&a, &p), "{} is not given: {a:?}", p.display());
    }
}

#[test]
fn credential_named_files_in_the_extras_are_masked_where_they_are_bound() {
    let system = system();
    let home = new_dir();
    let scratch = new_dir().join("scratch");
    let to = scratch.join("cargo/registry");
    std::fs::create_dir_all(&to).unwrap();
    touch(&home.join(".cargo/bin/cargo"));
    touch(&home.join(".cargo/bin/credentials.toml"));
    touch(&home.join("reg/index/x"));
    touch(&home.join("reg/.npmrc"));
    let extra = [
        (home.join(".cargo/bin"), home.join(".cargo/bin")),
        (home.join("reg"), to.clone()),
    ];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[],
        home: Some(&home),
        deny: &[],
        writable: Some(&scratch),
        extra: &extra,
    })
    .unwrap();
    for p in [".cargo/bin/credentials.toml", "reg/.npmrc"] {
        assert!(!shows(&a, &home.join(p)), "{p} shows: {a:?}");
    }
    for p in [".cargo/bin/cargo", "reg/index/x"] {
        assert!(shows(&a, &home.join(p)), "{p} is not given: {a:?}");
    }
}

#[test]
fn the_scratch_bind_comes_after_the_state_masks_and_before_the_caches() {
    let system = system();
    let home = new_dir();
    let state = system.join("state");
    let scratch = state.join("tmp/acceptance-1");
    let to = scratch.join("cargo/registry");
    std::fs::create_dir_all(&to).unwrap();
    touch(&scratch.join("repo/f"));
    touch(&state.join("other"));
    touch(&home.join("reg/index/x"));
    touch(&home.join("reg/.npmrc"));
    let extra = [(home.join("reg"), to.clone())];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[],
        home: Some(&home),
        deny: std::slice::from_ref(&state),
        writable: Some(&scratch),
        extra: &extra,
    })
    .unwrap();
    let state_mask = at(&a, &["--tmpfs", &st(&state)]);
    let writable = at(&a, &["--bind", &st(&scratch), &st(&scratch)]);
    let cache = at(&a, &["--ro-bind", &st(&home.join("reg")), &st(&to)]);
    let cache_mask = at(&a, &["--ro-bind", "/dev/null", &st(&to.join(".npmrc"))]);
    assert!(
        state_mask < writable && writable < cache && cache < cache_mask,
        "the order is not state mask, scratch, cache, cache mask: {a:?}"
    );
    assert!(
        shows(&a, &scratch.join("repo/f")),
        "the scratch folder does not show: {a:?}"
    );
    assert!(
        shows(&a, &home.join("reg/index/x")),
        "the cache does not show: {a:?}"
    );
    assert!(
        !shows(&a, &home.join("reg/.npmrc")),
        "the cache's .npmrc shows: {a:?}"
    );
    assert!(
        !shows(&a, &state.join("other")),
        "the state folder shows beside the scratch folder: {a:?}"
    );
}

#[test]
fn an_extra_that_cannot_be_read_is_not_given() {
    let system = system();
    let home = new_dir();
    let tc = home.join("tc");
    touch(&tc.join("ok/plain"));
    touch(&system.join("share/tok"));
    link(&system.join("share/tok"), &tc.join("ok/credentials"));
    let locked = tc.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    folder_mode(&locked, 0o000);
    if listable(&locked) {
        folder_mode(&locked, 0o755);
        eprintln!(
            "skipped: {} can be listed at mode 000 (run as root?)",
            locked.display()
        );
        return;
    }
    let extra = [(tc.clone(), tc.clone())];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    folder_mode(&locked, 0o755);
    let (binds, _) = mounts(&a);
    assert!(
        !binds.iter().any(|(src, _, _)| *src == tc),
        "the unreadable extra is given: {a:?}"
    );
    assert!(
        !shows(&a, &tc.join("ok/plain")),
        "the unreadable extra's content shows: {a:?}"
    );
    assert!(
        !shows(&a, &system.join("share/tok")),
        "the target of a link found in it shows: {a:?}"
    );
    assert!(
        shows(&a, &system.join("bin/sh")),
        "the system folder is not given: {a:?}"
    );
}

#[test]
fn a_linked_toolchain_folder_holding_a_credential_is_not_given() {
    let system = system();
    let home = new_dir();
    touch(&home.join("pylib/.pypirc"));
    touch(&home.join("pylib/site/x"));
    touch(&home.join("plainlib/y"));
    link(&home.join("pylib"), &home.join(".local/lib"));
    link(&home.join("plainlib"), &home.join(".local/lib2"));
    let extra = [
        (home.join(".local/lib"), home.join(".local/lib")),
        (home.join(".local/lib2"), home.join(".local/lib2")),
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
    let (binds, _) = mounts(&a);
    assert!(
        !binds
            .iter()
            .any(|(src, dst, _)| *src == home.join(".local/lib")
                || *dst == home.join(".local/lib")
                || real(src) == home.join("pylib")),
        "the linked folder holding a credential is given: {a:?}"
    );
    for p in ["pylib/.pypirc", "pylib/site/x"] {
        assert!(!shows(&a, &home.join(p)), "{p} shows: {a:?}");
    }
    assert!(
        shows(&a, &home.join("plainlib/y")),
        "a linked folder holding no credential is not given: {a:?}"
    );
}

#[test]
fn an_extras_only_plan_binds_no_resolv_conf() {
    let home = new_dir();
    touch(&home.join("e/x"));
    let extra = [(home.join("e"), home.join("e"))];
    let a = plan_mounts(&MountPlan {
        system: &[],
        programs: &[],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    assert!(
        !a.iter().any(|w| w.contains("resolv.conf")),
        "an extras-only plan names resolv.conf: {a:?}"
    );
    assert!(
        shows(&a, &home.join("e/x")),
        "the extra is not given: {a:?}"
    );
}

#[test]
fn an_extra_left_out_is_hidden_where_another_bind_shows_it() {
    let system = system();
    let home = new_dir();
    // A linked extra into the system folder, holding a credential.
    touch(&system.join("pylib/.pypirc"));
    touch(&system.join("pylib/x"));
    link(&system.join("pylib"), &home.join(".local/lib"));
    // A toolchain in the system folder with a folder that can be searched but not listed.
    let tc = system.join("local/toolchain");
    touch(&tc.join("bin/rustc"));
    let sealed = tc.join("sealed");
    touch(&sealed.join("credentials"));
    folder_mode(&sealed, 0o111);
    let sealed_listable = listable(&sealed);
    let extra = [
        (home.join(".local/lib"), home.join(".local/lib")),
        (tc.clone(), tc.clone()),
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
    folder_mode(&sealed, 0o755);
    assert!(
        shows(&a, &system.join("bin/sh")),
        "the system folder is not given: {a:?}"
    );
    for p in ["pylib/.pypirc", "pylib/x"] {
        assert!(
            !shows(&a, &system.join(p)),
            "{p} of the left-out linked extra shows through the system bind: {a:?}"
        );
    }
    if sealed_listable {
        eprintln!(
            "skipped the toolchain half: {} can be listed at mode 111 (run as root?)",
            sealed.display()
        );
        return;
    }
    let (binds, _) = mounts(&a);
    assert!(
        !binds.iter().any(|(src, _, _)| *src == tc),
        "the toolchain read in part is given: {a:?}"
    );
    for p in ["sealed/credentials", "bin/rustc"] {
        assert!(
            !shows(&a, &tc.join(p)),
            "{p} of the left-out toolchain shows through the system bind: {a:?}"
        );
    }
}

#[test]
fn a_file_bound_alone_is_not_given_when_it_is_covered() {
    let system = system();
    // A program in the home itself is given as its own file (its folder is too wide); a
    // credential-named link in an extra leads to it.
    let home = new_dir();
    touch(&home.join("prog"));
    touch(&home.join("e/plain"));
    link(&home.join("prog"), &home.join("e/credentials"));
    let extra = [(home.join("e"), home.join("e"))];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[home.join("prog")],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    assert!(
        !shows(&a, &home.join("prog")),
        "a file bound alone that a credential-named link leads to shows: {a:?}"
    );
    assert!(
        shows(&a, &home.join("e/plain")),
        "the extra is not given: {a:?}"
    );

    // A program inside a denied place is still given as its own file.
    let home = new_dir();
    let private = home.join("private");
    touch(&private.join("bin/tool"));
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[private.join("bin/tool")],
        home: Some(&home),
        deny: std::slice::from_ref(&private),
        writable: None,
        extra: &[],
    })
    .unwrap();
    assert!(
        shows(&a, &private.join("bin/tool")),
        "a program inside a denied place is not given as its own file: {a:?}"
    );

    // A program inside an extra left out (read in part) is not bound alone.
    let home = new_dir();
    let tc = home.join("tc");
    touch(&tc.join("bin/tool"));
    let locked = tc.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    folder_mode(&locked, 0o000);
    if listable(&locked) {
        folder_mode(&locked, 0o755);
        eprintln!(
            "skipped the left-out extra half: {} can be listed at mode 000 (run as root?)",
            locked.display()
        );
        return;
    }
    let extra = [(tc.clone(), tc.clone())];
    let a = plan_mounts(&MountPlan {
        system: &[system.as_path()],
        programs: &[tc.join("bin/tool")],
        home: Some(&home),
        deny: &[],
        writable: None,
        extra: &extra,
    })
    .unwrap();
    folder_mode(&locked, 0o755);
    assert!(
        !shows(&a, &tc.join("bin/tool")),
        "a program file inside a left-out extra is bound alone: {a:?}"
    );
}
