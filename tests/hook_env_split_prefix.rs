//! Issue 1355: GNU env reads its long options through getopt_long, which takes any unambiguous
//! prefix of a long option's name (`--s`, `--spl=STR`, `--un FOO`, `--ch DIR`). The shared word
//! reader of deny-push, deny-dangerous-git, deny-no-verify and deny-workers-delete reads them so:
//! a command these hooks refuse is refused also behind a prefix of `--split-string`, and behind
//! a prefix of `--unset` or `--chdir` before `-S`; a harmless string behind a prefix passes as it
//! passes behind the full spelling.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The exit code of `makiba hook <name>` on a Bash call of `command`, with `home` as HOME and the
/// workers folder left at its default (`~/makiba-workers`).
fn hook(home: &Path, name: &str, command: &str) -> i32 {
    let payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", name])
        .env("HOME", home)
        .env_remove("MAKIBA_WORKERS_DIR")
        .env_remove("MAKIBA_DOCS_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    child.wait().expect("wait for makiba").code().unwrap_or(-1)
}

/// A HOME holding a worker's folder under the default workers folder.
fn home() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(home.join("makiba-workers/makiba/r1")).unwrap();
    (dir, home)
}

/// Each hook with a command it must refuse.
fn refused(home: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("deny-push", "git push origin main".to_string()),
        ("deny-dangerous-git", "git reset --hard".to_string()),
        ("deny-no-verify", "git push --no-verify".to_string()),
        (
            "deny-workers-delete",
            format!("rm -rf {}/makiba-workers/makiba/r1", home.display()),
        ),
    ]
}

/// The cases of `forms` (each with `CMD` for the command) where a hook does not give `expect`.
fn wrong(home: &Path, cases: &[(&str, String)], forms: &[&str], expect: i32) -> Vec<String> {
    let mut out = Vec::new();
    for (name, cmd) in cases {
        for form in forms {
            let command = form.replace("CMD", cmd);
            let code = hook(home, name, &command);
            if code != expect {
                out.push(format!("{name}: {command:?}: exit {code}, want {expect}"));
            }
        }
    }
    out
}

#[test]
fn prefixes_of_split_string_are_read_by_all_four_hooks() {
    let (_dir, home) = home();
    let forms = [
        "env --s 'CMD'",
        "env --spl 'CMD'",
        "env --s='CMD'",
        "env --spl='CMD'",
        "env --split-strin='CMD'",
        "env -i --sp 'CMD'",
    ];
    let all = wrong(&home, &refused(&home), &forms, 2);
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn prefixes_of_unset_and_chdir_before_s_are_read() {
    let (_dir, home) = home();
    let forms = [
        "env --un FOO -S 'CMD'",
        "env --ch /tmp -S 'CMD'",
        "env --u FOO --c /tmp --s 'CMD'",
    ];
    let all = wrong(&home, &refused(&home), &forms, 2);
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn a_harmless_string_behind_a_prefix_passes() {
    let (_dir, home) = home();
    let cases = [
        ("deny-push", "env --spl 'git status'".to_string()),
        ("deny-dangerous-git", "env --spl 'git status'".to_string()),
        ("deny-no-verify", "env --s 'git commit -m x'".to_string()),
        (
            "deny-workers-delete",
            "env --spl 'rm -rf /tmp/a'".to_string(),
        ),
    ];
    let all = wrong(&home, &cases, &["CMD"], 0);
    assert!(all.is_empty(), "{}", all.join("\n"));
}
