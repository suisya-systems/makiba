//! Issue 2651: on macOS cargo runs through rustup's shim in a launch whose sandbox does not let
//! `~/.rustup/toolchains` be listed. makibad makes a rustup home of links to the parts the launch
//! may read, in the launch's own temporary folder, and names it as `RUSTUP_HOME`.
//!
//! The links are made and judged on fixture homes on every system, with no rustup and no network.
//! Nothing here is a measurement of macOS: that `RUSTUP_HOME` is set there, and only there, is
//! asked of the settings makibad writes, so its macOS half runs on the CI job `macos` only.

mod common;

use common::makibad;
use makiba::agents::read_scope::{self, Lists};
use makiba::base::BaseDenies;
use makiba::daemon::launch::add_launch;
use makiba::daemon::prepare::{Places, Prepare, tmp_dir};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "x").unwrap();
}

/// Whether anything, a link that leads nowhere included, is at `path`.
fn there(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A home with two toolchains, `one` in its place and `two` a link to a folder elsewhere under it,
/// and a launch's temporary folder.
struct Fixture {
    home: PathBuf,
    tmp: PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (home, tmp) = (root.join("home"), root.join("tmp"));
    fs::create_dir_all(&tmp).unwrap();
    toolchains(&home);
    Fixture {
        home,
        tmp,
        _dir: dir,
    }
}

fn toolchains(home: &Path) {
    touch(&home.join(".rustup/settings.toml"));
    for t in [".rustup/toolchains/one", "built/two"] {
        touch(&home.join(t).join("bin/cargo"));
        touch(&home.join(t).join("lib/std"));
    }
    touch(&home.join(".rustup/toolchains/one/share/doc"));
    symlink(home.join("built/two"), home.join(".rustup/toolchains/two")).unwrap();
}

impl Fixture {
    /// What a launch of a Rust project opens: its `allowRead` as makibad keeps it.
    fn kept(&self) -> Vec<PathBuf> {
        let (tools, _) = read_scope::reads(&self.home, &["rust"], &[]);
        let mount = Path::new(read_scope::MOUNT_ROOT);
        read_scope::allowed(&[], &tools, &["~".into()], &self.home, mount).kept
    }

    fn links(&self, kept: &[PathBuf], named: Option<&str>) -> Option<PathBuf> {
        read_scope::rustup_links(&self.home, &self.tmp, kept, named.map(OsStr::new)).unwrap()
    }

    /// Whether a launch that opens `kept` may read what `path` leads to.
    fn may_read(&self, kept: &[PathBuf], path: &Path) -> bool {
        let settings = json!({"sandbox": {"filesystem": {
            "denyRead": [&self.home],
            "allowRead": kept,
        }}});
        Lists::of(&settings, &self.home).may_read(&fs::canonicalize(path).unwrap())
    }
}

#[test]
fn each_opened_part_of_each_toolchain_is_linked_where_a_rustup_home_has_it() {
    let f = fixture();
    let kept = f.kept();
    let dir = f.links(&kept, None).expect("a home with toolchains");
    assert_eq!(dir, f.tmp.join("rustup"));
    let real = f.home.join(".rustup");
    for (at, leads) in [
        ("settings.toml", real.join("settings.toml")),
        ("toolchains/one/bin", real.join("toolchains/one/bin")),
        ("toolchains/one/lib", real.join("toolchains/one/lib")),
        ("toolchains/one/share", real.join("toolchains/one/share")),
        ("toolchains/two/bin", f.home.join("built/two/bin")),
        ("toolchains/two/lib", f.home.join("built/two/lib")),
    ] {
        assert_eq!(fs::read_link(dir.join(at)).unwrap(), leads, "{at}");
        assert!(f.may_read(&kept, &dir.join(at)), "{at} is closed: {kept:?}");
    }
    assert!(!there(&dir.join("toolchains/two/share")), "no such part");
    assert!(!f.may_read(&kept, &real.join("toolchains")));
}

#[test]
fn what_the_launch_does_not_open_gets_no_link() {
    let f = fixture();
    let toolchains = f.home.join(".rustup/toolchains");
    touch(&toolchains.join("credentials-x/bin/cargo"));
    touch(&toolchains.join("one/bin/credentials.toml"));
    let lib = toolchains.join("one/lib");
    let kept: Vec<PathBuf> = f.kept().into_iter().filter(|k| *k != lib).collect();
    let dir = f.links(&kept, None).expect("a home with toolchains");

    assert!(!there(&dir.join("toolchains/credentials-x")));
    assert!(!there(&dir.join("toolchains/one/lib")), "not in {kept:?}");

    // A bin folder that holds a credential-named file is opened as its other files.
    let bin = dir.join("toolchains/one/bin");
    assert!(f.may_read(&kept, &bin.join("cargo")));
    assert!(!f.may_read(&kept, &bin.join("credentials.toml")));
    assert!(!f.may_read(&kept, &bin));
}

#[test]
fn no_folder_is_made_where_none_is_needed() {
    let f = fixture();
    let kept = f.kept();
    let settings_alone = [f.home.join(".rustup/settings.toml")];
    assert_eq!(f.links(&[], None), None);
    assert_eq!(f.links(&settings_alone, None), None);
    // The person's own choice of another rustup home stays.
    let other = f.home.join("other");
    assert_eq!(f.links(&kept, other.to_str()), None);
    assert!(!there(&f.tmp.join("rustup")));

    let same = f.home.join(".rustup");
    assert!(f.links(&kept, same.to_str()).is_some());
    assert!(f.links(&kept, Some("")).is_some());
}

#[test]
fn a_folder_left_by_an_earlier_try_is_replaced_and_what_it_links_stays() {
    let f = fixture();
    let kept = f.kept();
    let dir = f.links(&kept, None).unwrap();
    symlink(f.home.join("built"), dir.join("toolchains/old")).unwrap();
    assert_eq!(f.links(&kept, None), Some(dir.clone()));
    assert!(!there(&dir.join("toolchains/old")));
    assert!(dir.join("toolchains/one/bin/cargo").is_file());
    assert!(f.home.join("built/two/bin/cargo").is_file());
}

#[test]
fn a_program_that_lists_the_toolchains_as_the_shim_does_runs_through_the_links() {
    let f = fixture();
    let real = f.home.join(".rustup");
    let kept = f.kept();
    let dir = f.links(&kept, None).unwrap();
    // As rustup's shim: list the toolchains, then use the parts of the one chosen.
    let shim = |rustup_home: &Path| {
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                "ls \"$1/toolchains\" && cat \"$1/toolchains/one/bin/cargo\"",
                "shim",
            ])
            .arg(rustup_home)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.success(), said)
    };
    // SAFETY: it only asks for this process's user id.
    let root = unsafe { libc::geteuid() } == 0;
    let toolchains = real.join("toolchains");
    let enter_only = fs::Permissions::from_mode(0o311); // not an executable: a folder's mode
    let open = fs::Permissions::from_mode(0o755); // not an executable: a folder's mode
    fs::set_permissions(&toolchains, enter_only).unwrap();
    let (plain, linked) = (shim(&real), shim(&dir));
    fs::set_permissions(&toolchains, open).unwrap();
    // No mode closes a folder to root.
    assert!(root || !plain.0, "the closed folder was listed: {plain:?}");
    assert_eq!(linked, (true, "one\ntwo\nx".to_string()));
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
}

/// A clone of project `name`, whose one commit holds `file`, with its origin.
fn clone(root: &Path, name: &str, file: &str) {
    let repo = root.join("repos").join(name);
    let origin = root.join(format!("{name}.git"));
    let origin = origin.to_str().unwrap();
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    touch(&repo.join(file));
    git(&repo, &["add", file]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(root, &["init", "-q", "--bare", origin]);
    git(&repo, &["remote", "add", "origin", origin]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
}

#[test]
fn on_macos_a_rust_worker_and_the_curator_are_given_the_folder_and_on_linux_nobody_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let state = root.join("state");
    for d in ["state", "share", "curator", "home/.cargo/bin"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    toolchains(&root.join("home"));
    clone(&root, "rusty", "Cargo.toml");
    clone(&root, "plain", "README.md");
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: only this test of the process sets or needs the environment (the others give the
    // home, and what `RUSTUP_HOME` says, as arguments).
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::remove_var("RUSTUP_HOME");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
    }

    let w = StateWriter::open(&state.join("state.db")).unwrap();
    for (task, project) in [("t1", "rusty"), ("t2", "plain")] {
        w.ensure_project(project, None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: project,
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let worktree = root.join("workers").join(project).join(task);
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?1, 'code', 'fake', 'b', ?2)",
                [task, worktree.to_str().unwrap()],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "run_taken",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task, "spawn_id": task})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }
    let curator = add_launch(&w, Role::Curator, &root.join("curator"), "b", None, "fake").unwrap();

    let settings = state.join("settings");
    let places = Places {
        workers: root.join("workers"),
        docs: root.join("docs"),
        repos: root.join("repos"),
        settings: settings.clone(),
        state_db: state.join("state.db"),
    };
    Prepare::new(places, BaseDenies::default())
        .pass(&w)
        .unwrap();

    for (spawn, file, needs) in [
        ("t1", "t1.json".to_string(), true),
        ("t2", "t2.json".to_string(), false),
        (&*curator, format!("curator-{curator}.json"), true),
    ] {
        let (id, stage): (i64, String) = w
            .conn()
            .query_row(
                "SELECT id, stage || ' ' || COALESCE(failed_reason, '') FROM run_launch
                 WHERE spawn_id = ?1",
                [spawn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(stage, "settings_ready ", "{file}");
        let text = fs::read_to_string(settings.join(&file)).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        let made = tmp_dir(&settings, id).join("rustup");
        if needs && cfg!(target_os = "macos") {
            assert_eq!(v["env"]["RUSTUP_HOME"], json!(made), "{file}");
            assert!(made.join("toolchains/one/bin/cargo").is_file(), "{file}");
        } else {
            assert_eq!(v["env"]["RUSTUP_HOME"], Value::Null, "{file}");
            assert!(!there(&made), "{file}");
        }
    }
}
