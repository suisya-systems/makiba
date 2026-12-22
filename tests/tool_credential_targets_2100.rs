//! Issue 2100: a tool entry refused by a credential name also closes its link target. A tool
//! entry, a manager's `*` child or a bin folder's entry that a launch leaves out because a part of
//! its name (as spelled or resolved) can hold a credential has its resolved target written as a
//! `denyRead` entry, given to `allowed` before `allowRead` is decided (a tool entry that holds it
//! is left out too), so the hook `worker-boundary` refuses it, under `~/.claude/plans` (whose
//! read-back a specific deny closes) as well as outside home. A target that no literal specific
//! deny can close refuses the launch and leaves the settings file as it was.
//!
//! Each case builds a fixture home of its own and writes the read scope through the public entry
//! points makibad's worker and curator launches call (`read_scope::tool_reach` for the curator,
//! `read_scope::worker_reach` for a worker, then `read_scope::write`), and runs the hook
//! `makiba hook worker-boundary` itself on the written file. No network and no socket.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Reach};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `home/at` to the absolute path `target`.
fn link(home: &Path, target: &Path, at: &str) {
    let at = home.join(at);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

/// The `denyRead` entries a launch's settings hold before its read scope is set.
fn deny() -> Vec<String> {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    deny
}

/// A settings file holding only `deny()`, in a folder of its own.
fn settings_file() -> PathBuf {
    let file = new_dir().join("settings.json");
    let settings = json!({"sandbox": {"filesystem": {"denyRead": deny()}}});
    std::fs::write(&file, settings.to_string()).unwrap();
    file
}

/// The entries of the list `key` of the settings file `file`, expanded in `home`.
fn list(file: &Path, home: &Path, key: &str) -> Vec<PathBuf> {
    let v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    v.pointer(&format!("/sandbox/filesystem/{key}"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| read_scope::expand(s, home, Path::new("/")))
        .collect()
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `path`, with
/// the read scope file `file` and `HOME` set to `home`.
fn hook_read(home: &Path, file: &Path, path: &Path) -> (i32, String) {
    let dir = new_dir();
    let project = dir.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let payload = json!({"tool_name": "Read", "tool_input": {"file_path": path}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", &project)
        .env("MAKIBA_WORKERS_DIR", dir.join("workers"))
        .env("MAKIBA_DOCS_DIR", dir.join("docs"))
        .env(read_scope::VAR, file)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A fixture home whose tool entries lead to credential-named places, the targets that must be
/// closed, and the paths that must stay readable.
struct Fixture {
    home: PathBuf,
    closed: Vec<PathBuf>,
    readable: Vec<PathBuf>,
}

/// The `.cache` spellings of the fixture, as a worker's kept list names them.
const LISTED: [&str; 4] = [
    "~/.cache/node",
    "~/.cache/pnpm",
    "~/.cache/deno",
    "~/.cache/yarn",
];

fn fixture() -> Fixture {
    let home = new_dir();
    // A tool entry linked to a credential file under the plans folder.
    let plans = home.join(".claude/plans/credentials.toml");
    touch(&plans);
    link(&home, &plans, ".cache/node");
    // A tool entry linked to a credential file outside home.
    let outside = new_dir().join("credentials.toml");
    touch(&outside);
    link(&home, &outside, ".cache/pnpm");
    // A kept tree that holds a closed target.
    let data = home.join("data");
    touch(&data.join("ok"));
    let inside = data.join("credentials.json");
    touch(&inside);
    link(&home, &data, ".cache/deno");
    link(&home, &inside, ".cache/yarn");
    // A bin folder's credential-named entry, linked outside home.
    touch(&home.join(".cargo/bin/cargo"));
    let token = new_dir().join("token");
    touch(&token);
    link(&home, &token, ".cargo/bin/credentials");
    // A manager's credential-named `*` child, linked to a folder outside home.
    touch(&home.join(".rustup/settings.toml"));
    let toolchain = new_dir();
    touch(&toolchain.join("bin/x"));
    link(&home, &toolchain, ".rustup/toolchains/credentials");
    Fixture {
        closed: vec![plans, outside, inside, token, toolchain.join("bin/x")],
        readable: vec![
            home.join(".cargo/bin/cargo"),
            home.join(".rustup/settings.toml"),
        ],
        home,
    }
}

/// Write the read scope of `reach` for the fixture `f` and assert that every closed target is in
/// `denyRead`, under no `allowRead` entry and refused by the hook, and that the readable paths are
/// still read.
fn assert_closed(who: &str, f: &Fixture, reach: &Reach) {
    let file = settings_file();
    let mount = Path::new(read_scope::MOUNT_ROOT);
    read_scope::write(&file, &f.home, mount, &[], reach)
        .unwrap_or_else(|e| panic!("{who}: the read scope was not written: {e}"));
    let allow = list(&file, &f.home, "allowRead");
    let denies = list(&file, &f.home, "denyRead");
    let shown = std::fs::read_to_string(&file).unwrap();
    for target in &f.closed {
        assert!(
            !allow.iter().any(|a| target.starts_with(a)),
            "{who}: {} is under an allowRead entry: {shown}",
            target.display()
        );
        assert!(
            denies
                .iter()
                .any(|d| target.starts_with(d) && *d != f.home && d != mount),
            "{who}: no specific denyRead entry holds {}: {shown}",
            target.display()
        );
        let (code, err) = hook_read(&f.home, &file, target);
        assert_eq!(
            code,
            2,
            "{who}: the hook let {} be read: {err} {shown}",
            target.display()
        );
    }
    for path in &f.readable {
        let (code, err) = hook_read(&f.home, &file, path);
        assert_eq!(
            code,
            0,
            "{who}: the hook refused {}: {err} {shown}",
            path.display()
        );
    }
}

#[test]
fn the_curators_tool_entries_close_their_targets() {
    let f = fixture();
    assert_closed("the curator", &f, &read_scope::tool_reach(&f.home));
}

#[test]
fn a_workers_tool_entries_close_their_targets() {
    let f = fixture();
    let listed: Vec<String> = LISTED.iter().map(|s| s.to_string()).collect();
    assert_closed(
        "a worker",
        &f,
        &read_scope::worker_reach(&f.home, &["rust"], &listed),
    );
}

#[test]
fn a_target_no_deny_can_close_refuses_the_launch() {
    let work = new_dir();
    let own = vec![work.join("w")];
    std::fs::create_dir_all(&own[0]).unwrap();
    let odd = new_dir();
    let pattern = odd.join("[abc]/credentials.toml");
    touch(&pattern);
    let bytes = odd.join(OsStr::from_bytes(b"\xff")).join("credentials");
    touch(&bytes);
    // Each case: what the fixture home is made with, and the target `write` must name.
    type Make = Box<dyn Fn(&Path) -> PathBuf>;
    let cases: Vec<(&str, Make)> = vec![
        (
            "a bin entry linked to home",
            Box::new(|h: &Path| {
                link(h, h, ".cargo/bin/credentials");
                h.to_path_buf()
            }),
        ),
        (
            "a bin entry linked to the mount root",
            Box::new(|h: &Path| {
                link(
                    h,
                    Path::new(read_scope::MOUNT_ROOT),
                    ".cargo/bin/credentials",
                );
                PathBuf::from(read_scope::MOUNT_ROOT)
            }),
        ),
        (
            "a bin entry linked to a folder that holds an own place",
            Box::new({
                let work = work.clone();
                move |h: &Path| {
                    link(h, &work, ".cargo/bin/credentials");
                    work.clone()
                }
            }),
        ),
        (
            "a tool entry linked to a path the sandbox reads as a pattern",
            Box::new({
                let pattern = pattern.clone();
                move |h: &Path| {
                    link(h, &pattern, ".cache/node");
                    pattern.clone()
                }
            }),
        ),
        (
            "a tool entry linked to a path that is not UTF-8",
            Box::new({
                let bytes = bytes.clone();
                move |h: &Path| {
                    link(h, &bytes, ".cache/pnpm");
                    bytes.clone()
                }
            }),
        ),
    ];
    let mount = Path::new(read_scope::MOUNT_ROOT);
    for (what, make) in &cases {
        let home = new_dir();
        touch(&home.join(".cargo/bin/cargo"));
        let target = make(&home);
        let listed: Vec<String> = LISTED.iter().map(|s| s.to_string()).collect();
        for (who, reach) in [
            ("the curator", read_scope::tool_reach(&home)),
            (
                "a worker",
                read_scope::worker_reach(&home, &["rust"], &listed),
            ),
        ] {
            let file = settings_file();
            let before = std::fs::read(&file).unwrap();
            let answer = read_scope::write(&file, &home, mount, &own, &reach);
            let after = std::fs::read(&file).unwrap();
            let shown = target.display().to_string();
            match answer {
                Ok(_) => panic!(
                    "{who}, {what}: the launch was not refused: {}",
                    String::from_utf8_lossy(&after)
                ),
                Err(why) => assert!(
                    why.contains(&shown),
                    "{who}, {what}: the refusal does not name {shown}: {why}"
                ),
            }
            assert_eq!(
                before,
                after,
                "{who}, {what}: the settings file was changed: {}",
                String::from_utf8_lossy(&after)
            );
        }
    }
}
