//! Issue 1095 (line L-N2, #697 option D): `makiba hook deny-base` reads only the command's own
//! words (docs/design/text-hook-refusals.md, section 5.1). The base's command named in a grep
//! pattern, a heredoc body, a commit message or the quoted argument of `bash -c`, `sh -c` or
//! `eval` passes. The command bare, by path, behind `env`, `sudo` or `stdbuf`, as a word of an
//! unquoted `eval`, and in a substitution the shell runs is refused. A command that cannot be cut
//! into words is refused as such, not read as text.

use std::io::Write;
use std::process::{Command, Stdio};

/// The exit code and standard error of deny-base for a Bash call of `command`.
fn hook(command: &str) -> (i32, String) {
    let payload =
        serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-base"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The base's command names.
fn names() -> Vec<String> {
    let names = makiba::base::worker_denies().commands;
    assert!(!names.is_empty(), "the base names no command");
    names
}

#[test]
fn the_name_in_a_pattern_a_heredoc_a_message_or_a_quoted_shell_body_passes() {
    let mut wrong = Vec::new();
    for n in names() {
        for c in [
            format!("grep -n '{n}' file"),
            format!("grep -n 'a|{n} ls' file"),
            format!("grep -rn 'x; {n} ls' docs"),
            format!("sed -n '/{n}/p; s/x/{n} ls/' file"),
            format!("cat > notes.md <<'EOF'\nrun it:\n{n} ls\nEOF"),
            format!("cat > notes.md <<EOF\n{n} ls\necho a; {n} list\nEOF"),
            format!("git commit -m \"fix: the call\n\n{n} ls is refused\""),
            format!("git commit -m 'stop; {n} ls'"),
            format!("git commit -F - <<'EOF'\nfix: x\n\n{n} ls | {n} list\nEOF"),
            format!("bash -c '{n} ls'"),
            format!("sh -c \"{n} ls\""),
            format!("eval '{n} ls'"),
        ] {
            let (code, err) = hook(&c);
            if code != 0 {
                wrong.push(format!("{c:?}: exit {code}: {err}"));
            }
        }
    }
    assert!(wrong.is_empty(), "refused:\n{}", wrong.join("\n"));
}

#[test]
fn the_command_bare_by_path_behind_a_wrapper_and_in_a_substitution_is_refused() {
    let mut wrong = Vec::new();
    for n in names() {
        let matched = format!("the command word {n}");
        for c in [
            format!("{n} list"),
            format!("/usr/local/bin/{n} list"),
            format!("env FOO=1 {n} list"),
            format!("sudo -u me {n} list"),
            format!("stdbuf -o0 {n} list"),
            format!("echo $({n} list)"),
            format!("echo `{n} list`"),
            format!("echo \"$({n} list)\""),
            format!("eval {n} list"),
            format!("cat <<EOF\n$({n} list)\nEOF"),
            format!("cat <<'EOF'\nx\nEOF\n{n} list"),
            format!("true && {n} list"),
            format!("( {n} list )"),
        ] {
            let (code, err) = hook(&c);
            if code != 2 || !err.contains("L-N2") || !err.contains(&matched) {
                wrong.push(format!("{c:?}: exit {code}: {err}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "not refused as a call:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_command_that_cannot_be_cut_into_words_is_refused_without_reading_its_text() {
    let mut wrong = Vec::new();
    for n in names() {
        let c = format!("grep 'x; {n} list' file; echo \"");
        let (code, err) = hook(&c);
        if code != 2
            || !err.contains("L-N2")
            || !err.contains("cannot be cut into words")
            || err.contains(&format!("the command word {n}"))
        {
            wrong.push(format!("{c:?}: exit {code}: {err}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
