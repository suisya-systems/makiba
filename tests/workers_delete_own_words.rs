//! Issue 1096 (L-K6, option D of #697): deny-workers-delete reads only a recursive rm's own
//! operand words. The workers folder named elsewhere in the call (a `cd`, a heredoc body, a quoted
//! string, another command's argument) no longer makes it refuse; an operand naming the folder,
//! resolved, with a tilde or with HOME, is still refused.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The exit code of `makiba hook deny-workers-delete` on a Bash call of `command`, with `home` as
/// HOME and the workers folder left at its default (`~/makiba-workers`).
fn hook(home: &Path, command: &str) -> i32 {
    let payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-workers-delete"])
        .env("HOME", home)
        .env_remove("MAKIBA_WORKERS_DIR")
        .env_remove("MAKIBA_DOCS_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    child.wait().expect("wait for makiba").code().unwrap_or(-1)
}

#[test]
fn only_a_recursive_rms_own_operand_naming_the_workers_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let workers = home.join("makiba-workers");
    std::fs::create_dir_all(workers.join("makiba/r1")).unwrap();
    let w = workers.display().to_string();
    let cases: Vec<(String, i32)> = vec![
        // The folder named elsewhere in the call: passes.
        (format!("cd {w}/makiba/r1 && rm -rf target"), 0),
        (format!("cd {w}/makiba/r1; rm -rf ./target build"), 0),
        (format!("cd {w}/makiba/r1 && rm -rf \"$TMPDIR/build\""), 0),
        (
            format!("cat <<'EOF' > notes.md\nsee {w}/x\nEOF\nrm -rf target"),
            0,
        ),
        (
            format!("git commit -m \"rm -rf {w}/x\" && rm -rf target"),
            0,
        ),
        (format!("echo '{w}' && rm -rf /tmp/a"), 0),
        (format!("echo rm -rf {w}"), 0),
        (format!("rm -f {w}/file; rm -rf /tmp/a"), 0),
        // After `--`, `-r` is an operand, not the recursive option.
        (format!("rm -f -- -r {w}/x"), 0),
        (format!("echo \"{w}"), 0),
        // A recursive rm whose own operand names the folder: refused.
        (format!("rm -rf {w}/makiba/r2"), 2),
        ("rm -rf ~/makiba-workers/x".to_string(), 2),
        ("rm -rf $HOME/makiba-workers/x".to_string(), 2),
        ("rm -rf \"${HOME}/makiba-workers\"".to_string(), 2),
        (format!("cd /tmp && rm -r -f {w}"), 2),
        (format!("rm {w}/x -rf"), 2),
        (format!("echo \"$(rm -rf {w}/x)\""), 2),
        // A command the reader cannot cut into words, holding a recursive rm: refused unread.
        ("rm -rf target; echo \"unclosed".to_string(), 2),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter(|(c, want)| hook(&home, c) != *want)
        .map(|(c, want)| format!("{c:?} (want {want})"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
