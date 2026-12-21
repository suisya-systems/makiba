//! Issue 2556: what a worker's file tools may search above its home folder is the same on macOS as on
//! Linux. A search of the folder that holds the account's home (`/home`, `/Users`) is refused by the
//! hook `worker-boundary`, and so is the second path macOS gives to the same folders.
//!
//! That macOS shows the data volume again at `/System/Volumes/Data`, and that its usual file system
//! ignores case, is said from documentation; the cases for macOS run on the CI job `macos` only.

use makiba::agents::read_scope::{self, Lists};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The exit code and standard error of `makiba hook worker-boundary` on a `tool` call with `input`,
/// in the worktree `project`, with the lists of the settings file `scope` and the home `home`.
fn hook(project: &Path, scope: &Path, home: &Path, tool: &str, input: &Value) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", project)
        .env(read_scope::VAR, scope)
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    let payload = json!({"tool_name": tool, "tool_input": input});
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

#[test]
fn a_search_of_the_folder_that_holds_the_accounts_home_is_refused() {
    // The account's real home: only named, nothing is read or written in it.
    let home = std::env::home_dir().expect("the account has a home");
    let home = std::fs::canonicalize(home).unwrap();
    let above = home.parent().expect("the home is not /").to_path_buf();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let worktree = root.join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    let scope = root.join("settings.json");
    let lists = json!({"sandbox": {"filesystem": {
        "denyRead": [&home, read_scope::MOUNT_ROOT],
        "allowRead": [&worktree],
    }}});
    std::fs::write(&scope, lists.to_string()).unwrap();

    let grep = |p: &Path| ("Grep", json!({"pattern": "x", "path": p}));
    let mut refused = vec![
        grep(&above),
        grep(&home),
        ("Glob", json!({"pattern": "**/*", "path": &above})),
        ("Glob", json!({"pattern": above.join("**")})),
    ];
    if cfg!(target_os = "macos") {
        let again = Path::new("/System/Volumes/Data");
        let seen = |p: &Path| again.join(p.strip_prefix("/").unwrap());
        let lower = PathBuf::from(above.to_str().unwrap().to_lowercase());
        refused.extend([
            grep(&lower),
            grep(Path::new("/System")),
            grep(Path::new("/System/Volumes")),
            grep(again),
            grep(&seen(&above)),
            grep(&seen(&home)),
            (
                "Read",
                json!({"file_path": seen(&home).join("no-such-file-2556")}),
            ),
        ]);
    }
    // Every case is asked before any is judged, so that one run on a Mac shows them all.
    let let_through: Vec<String> = refused
        .iter()
        .map(|(tool, input)| (tool, input, hook(&worktree, &scope, &home, tool, input)))
        .filter(|(_, _, (code, _))| *code != 2)
        .map(|(tool, input, (code, err))| format!("{tool} {input}: exit {code} {err}"))
        .collect();
    assert!(let_through.is_empty(), "not refused: {let_through:#?}");

    let (tool, input) = grep(&worktree);
    let (code, err) = hook(&worktree, &scope, &home, tool, &input);
    assert_eq!(code, 0, "a search of the worktree was refused: {err}");
}

#[test]
fn a_folder_that_shows_the_disk_again_is_closed_but_for_the_allowed_places() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("people/me");
    let again = root.join("system/volumes/data");
    let worktree = again.join("work/t1");
    for d in [&home, &worktree, &root.join("other")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let settings = |deny: &[&Path]| {
        let lists = json!({"denyRead": deny, "allowRead": [&worktree]});
        json!({"sandbox": {"filesystem": lists}})
    };
    // As the settings are written now, and were they to name the folder themselves.
    for deny in [&[home.as_path()][..], &[home.as_path(), again.as_path()]] {
        let lists = Lists::with(&settings(deny), &home, &[&again]);
        for p in [&again, &again.join("people/me"), &again.join("people")] {
            assert!(!lists.may_search(p), "{} is searched", p.display());
            assert!(!lists.may_read(&p.join("x")), "{}/x is read", p.display());
        }
        for p in [root.join("system"), root.join("system/volumes")] {
            assert!(!lists.may_search(&p), "{} is searched", p.display());
        }
        assert!(lists.may_search(&worktree) && lists.may_read(&worktree.join("x")));
        assert!(lists.may_search(&root.join("other")));
    }
    // With no such folder, as on Linux, only the home is closed.
    let lists = Lists::with(&settings(&[&home]), &home, &[]);
    assert!(lists.may_search(&again) && !lists.may_search(&root.join("people")));
}
