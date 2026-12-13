//! Issue 2110: the plans read-back of the hook `worker-boundary` never passes a path with a
//! credential-named part (as spelled or resolved). A file under `~/.claude/plans` whose name, or
//! the name of a folder between, can hold a credential is refused (exit 2) like any other path the
//! read lists do not open, whether or not a tool entry links to it; a plain plan is still read
//! back.
//!
//! Each case builds a fixture home of its own, writes the read scope through the public entry
//! points makibad's curator and worker launches call (`read_scope::tool_reach`,
//! `read_scope::worker_reach`, then `read_scope::write`), and runs `makiba hook worker-boundary`
//! itself on a Read. No network and no socket.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Reach};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A link at `at` to `target` (as given: absolute, or relative to the link's folder).
fn link(target: &Path, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

/// A settings file holding the `denyRead` entries a launch's settings hold before its read scope
/// is set, with the read scope of `reach` written into it as makibad writes it.
fn scope_file(who: &str, home: &Path, reach: &Reach) -> PathBuf {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    let file = new_dir().join("settings.json");
    let settings = json!({"sandbox": {"filesystem": {"denyRead": deny}}});
    std::fs::write(&file, settings.to_string()).unwrap();
    read_scope::write(&file, home, Path::new(read_scope::MOUNT_ROOT), &[], reach)
        .unwrap_or_else(|e| panic!("{who}: the read scope was not written: {e}"));
    file
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `path`, with
/// the read scope file `file` and `HOME` set to `home`.
fn hook_read(home: &Path, file: &Path, path: &str) -> (i32, String) {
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

/// For the curator and a worker of the fixture home `home`: the hook refuses (exit 2) a Read of
/// each of `refused` and lets (exit 0) a Read of each of `read`, each a path under `home`.
fn assert_reads(case: &str, home: &Path, refused: &[&str], read: &[&str]) {
    for (who, reach) in [
        ("the curator", read_scope::tool_reach(home)),
        ("a worker", read_scope::worker_reach(home, &["rust"], &[])),
    ] {
        let file = scope_file(who, home, &reach);
        let shown = std::fs::read_to_string(&file).unwrap();
        for rel in refused {
            let path = home.join(rel).display().to_string();
            let (code, err) = hook_read(home, &file, &path);
            assert_eq!(
                code, 2,
                "{case}, {who}: the hook let {path} be read (stderr: {err}); scope: {shown}"
            );
        }
        for rel in read {
            let path = home.join(rel).display().to_string();
            let (code, err) = hook_read(home, &file, &path);
            assert_eq!(
                code, 0,
                "{case}, {who}: the hook refused {path}: {err}; scope: {shown}"
            );
        }
    }
}

/// Case A: a bin folder entry, not itself credential-named, links to a credential-named file
/// under the plans folder. Neither the plans file nor the link is read; the bin folder's tool and
/// a plain plan are.
#[test]
fn a_bin_entry_linked_to_a_credential_named_plan_is_refused() {
    let home = new_dir();
    touch(&home.join(".cargo/bin/cargo"));
    let target = home.join(".claude/plans/credentials.toml");
    touch(&target);
    link(&target, &home.join(".cargo/bin/helper"));
    touch(&home.join(".claude/plans/plan.md"));
    assert_reads(
        "case A",
        &home,
        &[".claude/plans/credentials.toml", ".cargo/bin/helper"],
        &[".cargo/bin/cargo", ".claude/plans/plan.md"],
    );
}

/// Case B: credential-named paths under the plans folder that no tool entry leads to, as spelled
/// or as resolved, are refused; plain plans, at the top or in a folder, are read back.
#[test]
fn a_credential_named_path_under_the_plans_folder_is_refused() {
    let home = new_dir();
    touch(&home.join(".cargo/bin/cargo"));
    let plans = home.join(".claude/plans");
    touch(&plans.join("credentials.toml"));
    touch(&plans.join("credentials/notes.md"));
    touch(&plans.join(".netrc"));
    touch(&plans.join("plan.md"));
    touch(&plans.join("sub/plan.md"));
    // Credential-named as resolved: a plain name that leads to a credential-named file.
    link(Path::new("credentials.toml"), &plans.join("link.md"));
    // Credential-named as spelled: a credential name that leads to a plain plan.
    link(Path::new("plan.md"), &plans.join("credentials.md"));
    assert_reads(
        "case B",
        &home,
        &[
            ".claude/plans/credentials.toml",
            ".claude/plans/credentials/notes.md",
            ".claude/plans/.netrc",
            ".claude/plans/link.md",
            ".claude/plans/credentials.md",
        ],
        &[".claude/plans/plan.md", ".claude/plans/sub/plan.md"],
    );
}
