//! Issue 2041: no allow list makibad builds for a launched agent reaches a credential place. One
//! model over every list: a credential place is a file named as a credential (`credentials*`,
//! `.npmrc`, `.yarnrc*`, `.bunfig.toml`, `.pypirc`, `.netrc`, `.git-credentials`) or anything in a
//! `.ssh`, `.aws` or `.docker` folder, found by walking the fixture home without following links
//! but those named as a credential, whose real place is one wherever it lies. A list reaches one
//! when an allowed path is it, holds it or resolves to a folder that holds it, and nothing the list
//! masks covers it where it shows. The review and acceptance fixtures put denied credential places
//! inside the folders those lists give, so that their masks are needed.
//!
//! - The worker read scope, through its public entry points `read_scope::tools` and
//!   `read_scope::allowed`, judged as the hook judges a read (`Lists::may_read`).
//! - The review reader's mounts, through `review::program_mounts`, a bind's source read where it
//!   really lies (bubblewrap follows a source link) and a later `--tmpfs` or `/dev/null` bind
//!   counted as a mask.
//! - The local acceptance run's mounts, through makibad's own push of a reported test commit, with a
//!   stand-in boundary that records bubblewrap's arguments.
//!
//! Each fixture home links to its credential places in the shapes earlier holes took: directly,
//! through a chain of links, through a linked folder, with two links into one folder, and into a
//! credential folder's descendants. Known failures are marked with their Issue and must still
//! fail; one that no longer fails says its mark is to be dropped.
//!
//! The acceptance part's organization is that of tests/push_acceptance_local_2001.rs: makibad runs
//! in this process with the stand-in base, `gh` is a stand-in, and `HOME` is a fixture home of this
//! process's own. No network and no socket.

mod common;

use common::makibad;
use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Lists};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::review::program_mounts;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(120);

/// File names that hold a credential.
fn credential_name(name: &str) -> bool {
    name.starts_with("credentials")
        || name.starts_with(".yarnrc")
        || [
            ".npmrc",
            ".bunfig.toml",
            ".pypirc",
            ".netrc",
            ".git-credentials",
        ]
        .contains(&name)
}

/// Folders whose every entry is a credential place.
const CREDENTIAL_DIRS: [&str; 3] = [".ssh", ".aws", ".docker"];

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `home/at` to `home/target` (absolute).
fn link(home: &Path, target: &str, at: &str) {
    let at = home.join(at);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home.join(target), at).unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

fn real(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Every credential place of `home`, by its real path: walked without following links, except
/// that a link named as a credential (`~/.aws` -> a folder elsewhere) makes the place it really
/// leads to a credential place, wherever that lies.
fn credential_places(home: &Path) -> BTreeSet<PathBuf> {
    fn walk(dir: &Path, inside: bool, out: &mut BTreeSet<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let t = e.file_type().unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if t.is_symlink() {
                let named = CREDENTIAL_DIRS.contains(&name.as_str()) || credential_name(&name);
                let target = real(&e.path());
                if named && target.exists() && out.insert(target.clone()) && target.is_dir() {
                    walk(&target, true, out);
                }
                continue;
            }
            if t.is_dir() {
                let cred = inside || CREDENTIAL_DIRS.contains(&name.as_str());
                if cred {
                    out.insert(e.path());
                }
                walk(&e.path(), cred, out);
            } else if inside || credential_name(&name) {
                out.insert(e.path());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(home, false, &mut out);
    out
}

/// The places of `places` that `reached` says a list reaches, against the ones marked as known
/// failures (`known`: place relative to `home`, Issue). A place reached that is not marked is a
/// hole; a marked place no longer reached means its mark is to be dropped.
fn assert_reaches(
    list: &str,
    home: &Path,
    reached: impl Fn(&Path) -> bool,
    known: &[(&str, &str)],
    shown: &dyn std::fmt::Debug,
) {
    let places = credential_places(home);
    assert!(
        !places.is_empty(),
        "{list}: the fixture holds no credential place"
    );
    for (rel, _) in known {
        assert!(
            places.contains(&home.join(rel)),
            "{list}: the known case {rel} is no credential place of the fixture: {places:?}"
        );
    }
    let mut holes = vec![];
    let mut dropped = vec![];
    for p in &places {
        let rel = p.strip_prefix(home).unwrap_or(p);
        let mark = known.iter().find(|(k, _)| Path::new(k) == rel);
        match (reached(p), mark) {
            (true, None) => holes.push(rel.to_path_buf()),
            (false, Some((k, issue))) => dropped.push(format!("{k} ({issue})")),
            _ => {}
        }
    }
    assert!(
        holes.is_empty(),
        "{list} reaches the credential places {holes:?}: {shown:?}"
    );
    assert!(
        dropped.is_empty(),
        "{list}: the known failures {dropped:?} no longer fail; drop their marks: {shown:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The worker read scope.

/// The worker read scope makibad builds for `home`, with no own places, as the hook applies it.
/// The one place that calls `read_scope`: a change of its entry points changes this alone.
fn read_scope_lists(home: &Path) -> (Lists, serde_json::Value) {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    let scope = read_scope::allowed(
        &[],
        &read_scope::tools(home),
        &deny,
        home,
        Path::new(read_scope::MOUNT_ROOT),
    );
    let settings = json!({"sandbox": {"filesystem": {
        "allowRead": scope.kept.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "denyRead": deny,
    }}});
    (Lists::of(&settings, home), settings)
}

/// A home with build tools, credential places beside and away from them, and links to them in
/// both link folders of `TOOLS` in every shape.
fn read_scope_home() -> PathBuf {
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/credentials.toml",
        ".cargo/credentials",
        ".cargo/tool",
        ".cargo/tool2",
        ".npmrc",
        ".ssh/id_ed25519",
        ".ssh/keys/deploy",
        ".git-credentials",
        ".rustup/toolchains/stable/bin/rustc",
    ] {
        touch(&home.join(f));
    }
    // Directly.
    link(&home, ".cargo/credentials.toml", "bin/credentials");
    link(&home, ".npmrc", ".local/bin/npmrc");
    // Through a chain of links.
    link(&home, "bin/chain2", "bin/chain1");
    link(&home, ".local/bin/chain3", "bin/chain2");
    link(&home, ".cargo/credentials", ".local/bin/chain3");
    // Through a linked folder.
    link(&home, ".cargo", "hop");
    link(&home, "hop/credentials.toml", "bin/via");
    link(&home, "hop", ".local/bin/viadir");
    // Two links into one folder.
    link(&home, ".cargo/tool", "bin/tool");
    link(&home, ".cargo/tool2", "bin/tool2");
    // Into a credential folder's descendants.
    link(&home, ".ssh/keys/deploy", ".local/bin/key");
    link(&home, ".ssh/keys", "bin/keys");
    home
}

#[test]
fn the_worker_read_scope_reaches_no_credential_place() {
    let home = read_scope_home();
    let (lists, settings) = read_scope_lists(&home);
    assert!(
        lists.may_read(&home.join(".cargo/bin/cargo")),
        "the build tools are not readable: {settings}"
    );
    assert_reaches(
        "the worker read scope",
        &home,
        |p| lists.may_read(p),
        &[],
        &settings,
    );
}

/// #2034: `~/.local/bin` -> `~/.cargo` reopens `~/.cargo`, but since #2044 not the
/// credential-named files inside it.
#[test]
fn a_tools_entry_that_is_a_link_reopens_no_credential_named_file_of_its_target() {
    let home = new_dir();
    touch(&home.join(".cargo/credentials.toml"));
    touch(&home.join(".cargo/bin/cargo"));
    link(&home, ".cargo", ".local/bin");
    let (lists, settings) = read_scope_lists(&home);
    assert!(
        credential_places(&home).contains(&home.join(".cargo/credentials.toml")),
        ".cargo/credentials.toml is no credential place of the fixture"
    );
    assert_reaches(
        "the worker read scope",
        &home,
        |p| lists.may_read(p),
        &[],
        &settings,
    );
}

/// #2044: a credential-named file inside a `TOOLS` entry stays refused.
#[test]
fn a_credential_inside_a_tools_entry_stays_refused() {
    let home = new_dir();
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/credentials.toml",
        ".nvm/x/.npmrc",
        ".cargo/credentials.toml",
    ] {
        touch(&home.join(f));
    }
    let (lists, settings) = read_scope_lists(&home);
    let places = credential_places(&home);
    for rel in [".cargo/bin/credentials.toml", ".nvm/x/.npmrc"] {
        assert!(
            places.contains(&home.join(rel)),
            "{rel} is no credential place of the fixture: {places:?}"
        );
    }
    assert_reaches(
        "the worker read scope",
        &home,
        |p| lists.may_read(p),
        &[],
        &settings,
    );
}

// ---------------------------------------------------------------------------------------------
// bubblewrap's arguments.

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
            f if f.starts_with("--unshare-")
                || f == "--die-with-parent"
                || f == "--new-session" =>
            {
                i += 1
            }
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

// ---------------------------------------------------------------------------------------------
// The review reader's mounts.

/// What makibad's `review::denied` holds under the person's home (it is private, so copied): the
/// places every agent is denied, the git credentials, and both readers' configuration, each also
/// by its real path.
fn review_deny(home: &Path) -> Vec<PathBuf> {
    let mut deny: Vec<PathBuf> = PRIVATE_PLACES
        .iter()
        .map(|p| match p.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(p),
        })
        .collect();
    for p in [
        ".git-credentials",
        ".config/git/credentials",
        ".claude.json",
        ".claude",
        ".codex",
    ] {
        deny.push(home.join(p));
    }
    let reals: Vec<PathBuf> = deny.iter().map(|p| real(p)).collect();
    for r in reals {
        if !deny.contains(&r) {
            deny.push(r);
        }
    }
    deny
}

/// A system folder of the test's own, holding a shell.
fn system() -> PathBuf {
    let s = new_dir().join("usr");
    touch(&s.join("bin/sh"));
    s
}

/// The review reader's mounts for the program at `home/program`.
fn review_mounts(system: &Path, home: &Path, program: &str) -> Vec<String> {
    program_mounts(
        &[system],
        &home.join(program),
        Some(home),
        &review_deny(home),
    )
    .unwrap()
}

/// A home with credential places and reader programs reached in every shape, none of them
/// installed beside a credential. `~/.aws` and `~/.git-credentials` really lie in the system
/// folder `system`, which the reader is given whole: only its masks hide them.
fn review_home(system: &Path) -> PathBuf {
    let home = new_dir();
    touch(&system.join("share/aws/credentials"));
    touch(&system.join("share/git-store"));
    std::os::unix::fs::symlink(system.join("share/aws"), home.join(".aws")).unwrap();
    std::os::unix::fs::symlink(
        system.join("share/git-store"),
        home.join(".git-credentials"),
    )
    .unwrap();
    for f in [
        ".cargo/credentials.toml",
        ".cargo/credentials",
        ".npmrc",
        ".ssh/id_ed25519",
        "opt/c1/codex",
        "opt/c2/bin/codex",
        "opt/c3/codex",
        "opt/c4/a",
        "opt/c4/b",
    ] {
        touch(&home.join(f));
    }
    link(&home, ".cargo/credentials.toml", "bin/credentials");
    link(&home, ".ssh/id_ed25519", ".local/bin/key");
    // Directly.
    link(&home, "opt/c1/codex", "bin/c1");
    // Through a chain of links.
    link(&home, ".local/bin/c2", "bin/c2");
    link(&home, "opt/c2/bin/codex", ".local/bin/c2");
    // Through a linked folder.
    link(&home, "opt/c3", "hop");
    link(&home, "hop/codex", "bin/c3");
    // Two links into one folder.
    link(&home, "opt/c4/a", "bin/c4a");
    link(&home, "opt/c4/b", "bin/c4b");
    home
}

#[test]
fn the_review_readers_mounts_reach_no_credential_place() {
    let system = system();
    let home = review_home(&system);
    for program in ["bin/c1", "bin/c2", "bin/c3", "bin/c4a", "bin/c4b"] {
        let a = review_mounts(&system, &home, program);
        assert!(
            shows(&a, &real(&home.join(program))),
            "{program} is not given: {a:?}"
        );
        assert!(
            shows(&a, &system.join("bin/sh")),
            "the system folder is not given: {a:?}"
        );
        assert_reaches(
            &format!("the review reader's mounts for {program}"),
            &home,
            |p| shows(&a, p),
            &[],
            &a,
        );
    }
}

/// #2055: a reader installed by cargo in `~/.cargo/bin` is given `~/.cargo` with its credential-named files masked.
#[test]
fn a_reader_in_cargo_bin_is_given_the_cargo_folder_masked() {
    let system = system();
    let home = new_dir();
    touch(&home.join(".cargo/bin/codex"));
    touch(&home.join(".cargo/credentials.toml"));
    touch(&home.join(".npmrc"));
    let a = review_mounts(&system, &home, ".cargo/bin/codex");
    assert_reaches(
        "the review reader's mounts",
        &home,
        |p| shows(&a, p),
        &[],
        &a,
    );
}

/// #2055: a reader's own folder is given with the credential-named file inside it masked.
#[test]
fn a_readers_folder_is_given_with_a_credential_inside_masked() {
    let system = system();
    let home = new_dir();
    touch(&home.join("opt/codex/codex"));
    touch(&home.join("opt/codex/.npmrc"));
    touch(&home.join(".cargo/credentials.toml"));
    link(&home, "opt/codex/codex", "bin/codex");
    let a = review_mounts(&system, &home, "bin/codex");
    assert_reaches(
        "the review reader's mounts",
        &home,
        |p| shows(&a, p),
        &[],
        &a,
    );
}

// ---------------------------------------------------------------------------------------------
// The local acceptance run's mounts.

const STAND_IN_GH: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  path=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -n "$post" ]; then
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The acceptance run's fixture home: the toolchain places it binds, credential places beside
/// them, links to those from inside the folders it binds in every shape, and the #2055 cases: a
/// credential-named file inside `~/.cargo/bin`, and `~/.local/lib` a link to a folder holding one.
/// Denied places really lie inside the folders it binds, so only its masks hide them: `~/.aws` in
/// `~/.rustup`, `~/.docker` in `~/.cargo/registry` (bound at another place), and
/// `~/.git-credentials` a file in `~/.cargo/bin`.
fn acceptance_home(home: &Path) {
    for f in [
        ".cargo/bin/cargo",
        ".cargo/bin/credentials.toml",
        ".cargo/bin/git-store",
        ".cargo/registry/index/x",
        ".cargo/registry/docker/config.json",
        ".cargo/git/db/x",
        ".cargo/credentials.toml",
        ".cargo/credentials",
        ".cargo/tool1",
        ".cargo/tool2",
        ".rustup/toolchains/stable/bin/rustc",
        ".rustup/aws/config",
        ".npmrc",
        ".ssh/id_ed25519",
        "pylib/python3/site-packages/x",
        "pylib/.pypirc",
    ] {
        touch(&home.join(f));
    }
    link(home, ".rustup/aws", ".aws");
    link(home, ".cargo/registry/docker", ".docker");
    link(home, ".cargo/bin/git-store", ".git-credentials");
    // Directly.
    link(home, ".cargo/credentials.toml", ".cargo/bin/cred");
    // Through a chain of links.
    link(home, ".cargo/registry/c2", ".cargo/bin/c1");
    link(home, ".npmrc", ".cargo/registry/c2");
    // Through a linked folder.
    link(home, ".cargo", ".cargo/git/hop");
    // Two links into one folder.
    link(home, ".cargo/tool1", ".cargo/bin/t1");
    link(home, ".cargo/tool2", ".cargo/bin/t2");
    // Into a credential folder's descendants.
    link(home, ".ssh/id_ed25519", ".rustup/key");
    // A toolchain folder that is a link.
    link(home, "pylib", ".local/lib");
}

/// The organization's folders and stand-ins, made once per process, with `HOME` the fixture home
/// and the toolchain places read from it.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        // Issue 2007: a done report's `lessons` is saved as a note.
        makibad::process_knowledge();
        let root = new_dir();
        for d in ["repos", "workers", "docs", "answers", "home"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        acceptance_home(&root.join("home"));
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN_GH);
        // The stand-in boundary: it writes its arguments, one per line, and fails as a boundary
        // that cannot start (its environment is cleared, so the file is named in it).
        let boundary = root.join("boundary");
        common::exe::write(
            &boundary,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}.part'\nmv '{0}.part' '{0}'\n\
                 echo 'bwrap: setting up uid map: Permission denied' >&2\nexit 1\n",
                root.join("boundary-args").display()
            ),
        );
        // SAFETY: every test that uses it calls this before it starts a thread; the first sets
        // them, once.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::remove_var("CARGO_HOME");
            std::env::remove_var("RUSTUP_HOME");
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_ACCEPTANCE_BOUNDARY", &boundary);
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Stop(Option<Daemon>);

impl Drop for Stop {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.0.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

/// The arguments the boundary of makibad's local acceptance run is given for a reported test
/// commit of a code run `p` (its project's base names an acceptance check).
fn acceptance_run_arguments() -> Vec<String> {
    let root = root();
    let name = "p";
    let origin = root.join("origin.git");
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            ("file.txt", "first\n"),
            (".github/acceptance-check", "acceptance\n"),
        ],
    );
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("list"), "[]").unwrap();
    let head = commit_in(
        &worktree,
        "Flags are fixed (#7)\n\nAcceptance-Test: tests/test_already.py",
        &[(
            "tests/test_already.py",
            "def test_already():\n    assert True\n",
        )],
    );
    let view = json!({"number": 1, "url": format!("{url}/pull/1"), "baseRefName": "main",
                      "headRefOid": head, "headRefName": branch});
    std::fs::write(answers.join("view"), view.to_string()).unwrap();
    std::fs::write(
        answers.join("on-post"),
        format!(
            "git --git-dir '{}' update-ref refs/pull/1/head {head}\n",
            origin.display()
        ),
    )
    .unwrap();
    let answer = json!({"number": 1, "base": {"repo": {"full_name": format!("o/{name}")}}});
    std::fs::write(answers.join("post-answer"), answer.to_string()).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let r = door.handle(
        Some(&worker),
        "report",
        json!({"state": "done", "task": name, "text": format!("test commit {head}."),
               "lessons": "Lessons: none matched"}),
        None,
        true,
    );
    assert!(r.is_ok(), "report: {r:?}");

    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (state.clone(), stop.clone());
    let _daemon = Stop(Some((
        stop,
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)),
    )));
    let conn = || {
        Connection::open_with_flags(state.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
    };
    let push = || {
        conn().and_then(|c| {
            c.query_row(
                "SELECT status FROM commands WHERE verb = 'push' AND actor = 'makibad'
                 ORDER BY id LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
        })
    };
    wait("makibad's own push", || {
        push().is_some_and(|s| s != "accepted")
    });
    let args = root.join("boundary-args");
    assert!(
        args.exists(),
        "the local acceptance run did not start its boundary; the push ended {:?}",
        push()
    );
    std::fs::read_to_string(args)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn the_local_acceptance_runs_mounts_reach_no_credential_place_but_the_known_ones() {
    let a = acceptance_run_arguments();
    let home = root().join("home");
    // #2066: the two cases once marked #2055 stay credential places of the fixture.
    let places = credential_places(&home);
    for rel in [".cargo/bin/credentials.toml", "pylib/.pypirc"] {
        assert!(
            places.contains(&home.join(rel)),
            "the case {rel} is no credential place of the fixture: {places:?}"
        );
    }
    assert!(
        shows(&a, &home.join(".cargo/bin/cargo")),
        "the toolchain is not given: {a:?}"
    );
    assert_reaches(
        "the local acceptance run's mounts",
        &home,
        |p| shows(&a, p),
        &[],
        &a,
    );
}
