//! Issue 1383: deny-rm-expansion reads a program word that the shell expands (`${E:-rm}`, `$CMD`,
//! `"${E}"`, a substitution, a glob or a brace expansion) as possibly rm or a wrapper of it,
//! wherever a command starts: also after a wrapper, after find's `-exec`, and in the wrapper
//! words the walk passes over (`$P/env`). Such a command is refused under S-21 when another of
//! its words is rm's recursive option written out and a third word expands, or when it carries
//! an env split-string option whose string names rm with its recursive option and a `${`. A
//! program word that env expands inside an `-S` string is refused too, at any wrapper depth.
//! Ordinary commands whose program word expands pass (the person's decision on #852).

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// The reason of Issue 1383's refusal.
const REASON: &str = "a program word the shell expands may be rm or a wrapper of it, and with rm's recursive option and a word that expands it can delete more than you made; write the program's name literally, or remove what you made by literal paths, or leave it and say so in your report";

/// A program word the shell expands, refused by Issue 1383's reading.
const REFUSED: &[&str] = &[
    "${E:-rm} -rf \"$X\"",
    "$CMD -rf \"$X\"",
    "\"${E}\" -r \"$X\"",
    "$(echo rm) -rf \"$X\"",
    "/bin/r? -rf \"$X\"",
    "{rm,true} -rf \"$X\"",
    "$CMD --recursive \"$X\"",
    "$CMD --rec \"$X\"",
    // After a wrapper or an assignment.
    "env $CMD -rf \"$X\"",
    "nice ${E:-rm} -rf \"$X\"",
    "command \"$E\" -rf \"$X\"",
    "sudo ${E:-rm} -rf \"$X\"",
    "eval $CMD -rf $X",
    "X=1 $CMD -rf \"$X\"",
    // A possible wrapper before rm, and an expanding word the walk passes over as a wrapper.
    "${E:-eval} rm -rf $X",
    "$P/env -rf \"$X\"",
    // After find's -exec.
    "find . -exec $CMD -rf {}/* \\;",
    "find . -exec \"${E}\" -rf \"$X\" \\;",
    // An env split-string behind a program word that may be env.
    "${E:-env} -S 'rm -rf ${X}'",
    "${E:-env} --split-string='rm -rf ${X}'",
    "${E:-env} --spl 'rm -rf ${X}'",
    "${E:-env} -S'rm -rf ${X}'",
    "${E:-env} -iS 'rm -rf ${X}'",
];

/// A program word that env expands inside an `-S` string, at any wrapper depth: refused under
/// S-21 (Issue 852's reading may refuse it first, with its own reason).
const REFUSED_IN_ENV: &[&str] = &[
    "env $E -S 'rm -rf ${X}'",
    "env -S '${CMD} -rf ${X}'",
    "env -S 'nice ${CMD} -rf ${X}'",
    "env -S 'sudo ${CMD} -rf ${X}'",
    "sudo env -S 'command ${CMD} -rf ${X}'",
];

/// Ordinary commands whose program word expands, and forms that name no recursive rm.
const PASSED: &[&str] = &[
    "${PAGER:-less} \"$f\"",
    "\"$TMPDIR/run.sh\" \"$ARG\"",
    "\"$TMPDIR/run.sh\" \"$A\" \"$B\"",
    "$CC -Werror -o out \"$SRC\"",
    "\"$VENV/bin/pytest\" -rA \"$T\"",
    "$CARGO build --release \"$X\"",
    "$CMD -f \"$X\"",
    "$EDITOR \"$F\"",
    "$CMD",
    "$CMD -rf /tmp/a",
    "\"${E}\" --version",
    "'$CMD' -rf \"$X\"",
    "\\$CMD -rf \"$X\"",
    "echo $CMD -rf \"$X\"",
    "~/bin/tool -rf \"$X\"",
    "find . -exec $CMD {} \\;",
    "${E:-env} -S 'echo hi'",
    "${E:-env} -S 'rm -rf /tmp/a'",
    "bash -c '$CMD -rf \"$X\"'",
    "eval '$CMD -rf \"$X\"'",
];

/// The exit code and standard error of `makiba hook deny-rm-expansion` on a Bash call of
/// `command`.
fn hook(command: &str) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    for d in ["home", "worktree", "workers", "docs"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-rm-expansion"])
        .env("HOME", base.join("home"))
        .env("MAKIBA_WORKERS_DIR", base.join("workers"))
        .env("MAKIBA_DOCS_DIR", base.join("docs"))
        .env("CLAUDE_PROJECT_DIR", base.join("worktree"))
        .current_dir(base.join("worktree"))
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

#[test]
fn a_program_word_the_shell_expands_is_read_as_a_possible_rm() {
    let mut wrong = Vec::new();
    for command in REFUSED {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(REASON) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 with Issue 1383's reason (exit {code}): {stderr}"
            ));
        }
    }
    for command in REFUSED_IN_ENV {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(INSTEAD) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 (exit {code}): {stderr}"
            ));
        }
    }
    for command in PASSED {
        let (code, stderr) = hook(command);
        if code != 0 {
            wrong.push(format!(
                "{command:?} was not passed (exit {code}): {stderr}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
