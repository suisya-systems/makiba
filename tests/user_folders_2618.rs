//! Issue 2618: on macOS no agent reads the account's temporary and cache folders. The settings of
//! each role deny both, as a whole, and reopen only the launch's own places inside one; the hook's
//! lists and the read lists' check know them too. On Linux nothing changes.
//!
//! The folders are stand-ins given to the `_with` forms, so that these cases run on every system;
//! the last case asks this system for its own. That the sandbox of macOS holds the deny is not
//! tested here.

use makiba::agents::read_scope::{self, Lists, MOUNT_ROOT, Reach};
use serde_json::Value;
use std::path::{Path, PathBuf};

struct Mac {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    /// The account's temporary and cache folders.
    users: Vec<PathBuf>,
}

fn mac() -> Mac {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("people/me");
    let users = vec![root.join("folders/ab/T"), root.join("folders/ab/C")];
    for d in users.iter().chain([&home]) {
        std::fs::create_dir_all(d).unwrap();
    }
    Mac {
        _tmp: tmp,
        root,
        home,
        users,
    }
}

fn dir(path: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// The settings template of `role`, in a file of its own under `root`.
fn role_file(root: &Path, role: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("roles/{role}/settings.json"));
    let file = root.join(format!("{role}.json"));
    std::fs::write(&file, std::fs::read(from).unwrap()).unwrap();
    file
}

fn settings(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

fn list(settings: &Value, key: &str) -> Vec<PathBuf> {
    settings["sandbox"]["filesystem"][key]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| PathBuf::from(v.as_str().unwrap()))
        .collect()
}

fn kept(places: &[&PathBuf]) -> Reach {
    Reach {
        kept: places.iter().map(|p| p.to_path_buf()).collect(),
        ..Reach::default()
    }
}

#[test]
fn every_role_is_denied_both_folders_but_for_its_own_places_inside() {
    let m = mac();
    let mount = Path::new(MOUNT_ROOT);
    let own = dir(m.users[0].join("state/tmp/1"));
    let tool_inside = dir(m.users[1].join("tool"));
    let tool = dir(m.home.join(".cargo/bin"));
    let above = m.root.join("folders");
    for role in ["worker", "secretary", "curator"] {
        let file = role_file(&m.root, role);
        let before = list(&settings(&file), "denyRead");
        let reach = kept(&[&tool, &tool_inside, &above, &m.users[1]]);
        let own = [own.clone(), above.clone()];
        let scope =
            read_scope::write_with(&file, &m.home, mount, &own, &reach, &m.users).expect(role);
        let written = settings(&file);
        let deny = list(&written, "denyRead");
        for d in before.iter().chain(&m.users).chain([&m.home]) {
            assert!(deny.contains(d), "{role}: {} not denied", d.display());
        }
        let open = vec![own[0].clone(), tool.clone()];
        assert_eq!(list(&written, "allowRead"), open, "{role}");
        assert_eq!(scope.kept, open, "{role}");
    }

    // A home inside one of them: both stay denied, and no tool of that home is opened.
    let home = dir(m.users[0].join("home"));
    let file = role_file(&m.root, "worker");
    let reach = kept(&[&dir(home.join(".cargo/bin"))]);
    let own = [own];
    read_scope::write_with(&file, &home, mount, &own, &reach, &m.users).unwrap();
    let written = settings(&file);
    let deny = list(&written, "denyRead");
    assert!(m.users.iter().chain([&home]).all(|d| deny.contains(d)));
    assert_eq!(list(&written, "allowRead"), own);
}

#[test]
fn a_closed_target_that_is_or_holds_a_folder_refuses_the_launch() {
    let m = mac();
    for closed in [&m.users[1], &m.root.join("folders")] {
        let file = role_file(&m.root, "worker");
        let before = std::fs::read(&file).unwrap();
        let reach = Reach {
            closed: vec![closed.clone()],
            ..Reach::default()
        };
        let mount = Path::new(MOUNT_ROOT);
        let answer = read_scope::write_with(&file, &m.home, mount, &[], &reach, &m.users);
        assert!(answer.is_err(), "{}", closed.display());
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
}

#[test]
fn the_file_tools_lists_close_both_folders_but_for_an_own_place() {
    let m = mac();
    let own = dir(m.users[0].join("state/tmp/1"));
    let file = role_file(&m.root, "worker");
    let mount = Path::new(MOUNT_ROOT);
    let places = [own.clone()];
    read_scope::write_with(&file, &m.home, mount, &places, &Reach::default(), &m.users).unwrap();
    let written = settings(&file);
    let lists = Lists::with_user(&written, &m.home, &[], &m.users);
    // A path as the hook expands it: a link leads to the folder itself.
    let through = m.root.join("link");
    std::os::unix::fs::symlink(&m.users[1], &through).unwrap();
    let through = read_scope::expand(through.to_str().unwrap(), &m.home, &m.root);
    for closed in m.users.iter().chain([&through]) {
        assert!(!lists.may_read(&closed.join("x")), "{}", closed.display());
        assert!(!lists.may_search(closed), "{}", closed.display());
    }
    assert!(!lists.may_search(&m.root.join("folders")));
    assert!(lists.may_read(&own.join("x")) && lists.may_search(&own));
    assert!(lists.may_read(&m.root.join("folders/beside")));

    // The folders not known to the hook: the deny counts as a specific one, which refuses more.
    let unknown = Lists::with_user(&written, &m.home, &[], &[]);
    assert!(!unknown.may_read(&own.join("x")));
    assert!(!unknown.may_read(&m.users[1].join("x")));
}

#[test]
fn no_read_list_reaches_a_folder() {
    let m = mac();
    let crosses = |p: &Path| read_scope::crossing_with(p.to_str().unwrap(), &m.home, &m.users);
    let link = m.root.join("link");
    std::os::unix::fs::symlink(m.users[1].join("inside"), &link).unwrap();
    for p in [
        m.users[0].clone(),
        m.users[1].join("inside"),
        m.root.join("folders"),
        link,
    ] {
        assert!(crosses(&p).is_some(), "{} let through", p.display());
    }
    for p in ["folders/ab/Tools", "elsewhere"] {
        assert_eq!(crosses(&m.root.join(p)), None, "{p}");
    }
}

#[test]
fn a_folder_no_list_can_hold_is_an_error() {
    for said in [&b""[..], b"T/", b"/folders/\xff/T/", b"/folders/a*b/T/"] {
        assert!(read_scope::user_folder(said).is_err(), "{said:?}");
    }
    let m = mac();
    let link = m.root.join("var");
    std::os::unix::fs::symlink(m.root.join("folders"), &link).unwrap();
    let said = format!("{}/ab/T/", link.display());
    assert_eq!(
        read_scope::user_folder(said.as_bytes()),
        Ok(m.users[0].clone())
    );
}

#[test]
fn this_system_names_its_own_folders_and_linux_none() {
    let users = read_scope::user_folders().expect("the system names them");
    if cfg!(target_os = "macos") {
        let asked: Vec<PathBuf> = ["DARWIN_USER_TEMP_DIR", "DARWIN_USER_CACHE_DIR"]
            .iter()
            .map(|name| {
                let out = std::process::Command::new("getconf").arg(name).output();
                let said = String::from_utf8(out.unwrap().stdout).unwrap();
                std::fs::canonicalize(said.trim()).unwrap()
            })
            .collect();
        assert_eq!(users, asked);
    } else {
        assert_eq!(users, Vec::<PathBuf>::new());
    }

    // `write` gives what `write_with` gives with them; where there are none, that is what it gave
    // before: the role's own denies, the home and the mount root.
    let m = mac();
    let mount = Path::new(MOUNT_ROOT);
    let own = [dir(m.root.join("work"))];
    let (a, b) = (
        role_file(&m.root, "worker"),
        role_file(&dir(m.root.join("b")), "worker"),
    );
    let mut deny = list(&settings(&a), "denyRead");
    read_scope::write(&a, &m.home, mount, &own, &Reach::default()).unwrap();
    read_scope::write_with(&b, &m.home, mount, &own, &Reach::default(), &users).unwrap();
    let text = |f: &Path| {
        std::fs::read_to_string(f)
            .unwrap()
            .replace(f.to_str().unwrap(), "<file>")
    };
    assert_eq!(text(&a), text(&b));
    deny.extend(users);
    deny.extend([m.home.clone(), mount.to_path_buf()]);
    assert_eq!(list(&settings(&a), "denyRead"), deny);
}
