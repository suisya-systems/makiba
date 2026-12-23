//! Issue 2744: on macOS a worker of a Python project reads what `pip install --user` installed with
//! a framework build of Python (Apple's `python3`), which lies in `~/Library/Python/<version>` and
//! not in `~/.local/lib`: each version's `bin` and `lib`, and nothing else under `~/Library`.
//!
//! The lists are made and judged on fixture homes on every system, for macOS and for another one.
//! Nothing here is a measurement of macOS: that `python3` finds its packages with these lists is
//! asked by a host script.

use makiba::agents::read_scope::{self, Lists, Reach};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const PYTEST: &str = "Library/Python/3.9/lib/python/site-packages/pytest/__init__.py";

/// What lies beside it and stays closed.
const CLOSED: &[&str] = &[
    "Library/Python/3.9/share/doc/x",
    "Library/Python/3.9/include/python3.9/x.h",
    "Library/Python/3.9/x",
    "Library/Python/x",
    "Library/PythonT/3.13/lib/python/site-packages/x.py",
    "Library/Caches/pip/x",
    "Library/Application Support/pip/pip.conf",
    "Library/Keychains/x",
    "Library/x",
];

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "x").unwrap();
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    for f in [
        PYTEST,
        "Library/Python/3.9/bin/pytest",
        "Library/Python/3.12/lib/python/site-packages/pytest/__init__.py",
        ".local/lib/python3.12/site-packages/pytest/__init__.py",
    ]
    .iter()
    .chain(CLOSED)
    {
        touch(&home.join(f));
    }
    Fixture {
        root,
        home,
        _dir: dir,
    }
}

impl Fixture {
    /// The settings a launch with this reach gets, as the hook and the sandbox read them.
    fn settings(&self, reach: &Reach) -> Value {
        let file = self.root.join("settings.json");
        let before = json!({"sandbox": {"filesystem": {"denyRead": [], "allowRead": []}}});
        fs::write(&file, before.to_string()).unwrap();
        let mount = Path::new(read_scope::MOUNT_ROOT);
        read_scope::write_with(&file, &self.home, mount, &[], reach, &[]).unwrap();
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap()
    }

    fn may_read(&self, reach: &Reach, path: &str) -> bool {
        let real = fs::canonicalize(self.home.join(path)).unwrap();
        Lists::of(&self.settings(reach), &self.home).may_read(&real)
    }
}

#[test]
fn on_macos_a_python_run_reads_each_versions_packages_and_programs_and_nothing_beside() {
    let f = fixture();
    let reach = read_scope::worker_reach_on(&f.home, &["python"], &[], true);
    for open in [
        PYTEST,
        "Library/Python/3.9/bin/pytest",
        "Library/Python/3.12/lib/python/site-packages/pytest/__init__.py",
        ".local/lib/python3.12/site-packages/pytest/__init__.py",
    ] {
        assert!(f.may_read(&reach, open), "{open} is closed: {reach:?}");
    }
    for closed in CLOSED {
        assert!(!f.may_read(&reach, closed), "{closed} is open: {reach:?}");
    }
    // The sandbox's own list names the narrow places, never a folder above them.
    let python = f.home.join("Library/Python");
    let mut named = reach.kept.clone();
    named.retain(|k| k.starts_with(f.home.join("Library")));
    named.sort();
    assert_eq!(
        named,
        ["3.12/lib", "3.9/bin", "3.9/lib"].map(|p| python.join(p))
    );
}

#[test]
fn a_run_that_shows_no_python_reads_nothing_of_it() {
    let f = fixture();
    for groups in [&[][..], &["rust", "node", "go"][..]] {
        let reach = read_scope::worker_reach_on(&f.home, groups, &[], true);
        assert!(!f.may_read(&reach, PYTEST), "{groups:?}: {reach:?}");
    }
}

#[test]
fn a_credential_named_entry_and_what_it_leads_to_stay_closed() {
    let f = fixture();
    let python = f.home.join("Library/Python");
    touch(&python.join("3.9/bin/credentials.toml"));
    touch(&f.home.join("elsewhere/token"));
    symlink(
        f.home.join("elsewhere/token"),
        python.join("3.9/bin/.netrc"),
    )
    .unwrap();
    touch(&python.join("credentials-old/lib/x"));
    let reach = read_scope::worker_reach_on(&f.home, &["python"], &[], true);
    for closed in [
        "Library/Python/3.9/bin/credentials.toml",
        "Library/Python/3.9/bin/.netrc",
        "Library/Python/credentials-old/lib/x",
        "elsewhere/token",
    ] {
        assert!(!f.may_read(&reach, closed), "{closed} is open: {reach:?}");
    }
    let denied = f.settings(&reach)["sandbox"]["filesystem"]["denyRead"].to_string();
    assert!(denied.contains("elsewhere/token"), "{denied}");
    assert!(f.may_read(&reach, "Library/Python/3.9/bin/pytest"));
    assert!(f.may_read(&reach, PYTEST));
}

#[test]
fn a_link_out_of_the_place_opens_nothing() {
    // (where the link is, where it leads, what must stay closed there)
    for (at, to, closed) in [
        ("Python/3.8/lib", ".ssh", ".ssh/id"),
        ("Python/3.8/lib", "Library/Keychains", "Library/Keychains/x"),
        ("Python/3.8/bin", "Library/Keychains", "Library/Keychains/x"),
        ("Python/3.8/lib", "Documents", "Documents/x"),
        (
            "Python/3.8/lib",
            "Library/Application Support",
            "Library/Application Support/pip/pip.conf",
        ),
        // Through a version folder.
        ("Python/3.8", "Library/Mail", "Library/Mail/lib/x"),
        ("Python/3.8", "Library/Mail", "Library/Mail/bin/x"),
    ] {
        let f = fixture();
        for file in [".ssh/id", "Documents/x"] {
            touch(&f.home.join(file));
        }
        for file in ["lib/x", "bin/x"] {
            touch(&f.home.join("Library/Mail").join(file));
        }
        let link = f.home.join("Library").join(at);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(f.home.join(to), &link).unwrap();
        let reach = read_scope::worker_reach_on(&f.home, &["python"], &[], true);
        assert!(!f.may_read(&reach, closed), "{at} -> {to}: {reach:?}");
        assert!(f.may_read(&reach, PYTEST), "{at} -> {to}: {reach:?}");
    }
}

#[test]
fn the_whole_folder_as_a_link_opens_nothing() {
    let f = fixture();
    let python = f.home.join("Library/Python");
    fs::rename(&python, f.home.join("Library/Other")).unwrap();
    symlink(f.home.join("Library/Other"), &python).unwrap();
    let reach = read_scope::worker_reach_on(&f.home, &["python"], &[], true);
    assert!(!f.may_read(&reach, PYTEST), "{reach:?}");
}

#[test]
fn elsewhere_the_group_and_what_it_opens_are_as_before() {
    let before = [
        ".pyenv",
        ".cache/pip",
        ".cache/uv",
        ".local/share/uv",
        ".local/lib",
    ];
    assert_eq!(read_scope::paths_on("python", false).unwrap(), before);
    let on_mac = read_scope::paths_on("python", true).unwrap();
    assert_eq!(on_mac[..5], before);
    assert_eq!(on_mac[5..], ["Library/Python"]);
    let here = cfg!(target_os = "macos");
    assert_eq!(
        read_scope::paths_of("python"),
        read_scope::paths_on("python", here)
    );
    assert_eq!(read_scope::TOOLS.contains(&"Library/Python"), here);

    let f = fixture();
    let reach = read_scope::worker_reach_on(&f.home, &["python"], &[], false);
    assert!(!f.may_read(&reach, PYTEST), "{reach:?}");
    // A folder of that name the person listed there is one tree, as any other.
    let listed = ["~/Library/Python".to_string()];
    let reach = read_scope::worker_reach_on(&f.home, &[], &listed, false);
    assert!(f.may_read(&reach, "Library/Python/3.9/share/doc/x"));
}
