//! Issue 1098 (lines S-1 and S-2, #697 option D): the full-suite hook reads only the command's
//! own words (docs/design/text-hook-refusals.md, section 5.1). A heredoc body, a quoted message or
//! pattern and the argument of `bash -c` that hold `cargo test` or `cargo nextest run` pass
//! without the grant. `cargo test` and `cargo nextest run` as words are still refused without it,
//! also behind a wrapper, in a substitution the shell runs, and where only a guessed expansion of
//! a variable would narrow the run.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// A git repository with a hooks folder and no full-suite grant in it.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let hooks = dir.path().join("hooks");
    std::fs::create_dir_all(&hooks).expect("hooks folder");
    for args in [
        vec!["init", "-q"],
        vec!["config", "core.hooksPath", hooks.to_str().unwrap()],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(&args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    dir
}

/// The exit code and standard error of `makiba hook full-suite` for a Bash call of `command`
/// made in `dir`.
fn hook(dir: &Path, command: &str) -> (i32, String) {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": command},
        "cwd": dir,
    })
    .to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "full-suite"])
        .current_dir(dir)
        .env_remove("CLAUDE_PROJECT_DIR")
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

/// The cases of `cases` where the hook does not give `expect` (a refusal must name line S-1 and
/// the missing grant).
fn wrong(dir: &Path, cases: &[&str], expect: i32) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(dir, command);
        let named = err.contains("line S-1") && err.contains("does not hold");
        if code != expect || (expect == 2 && !named) {
            out.push(format!("{command:?}: exit {code}: {err}"));
        }
    }
    out
}

fn assert_none(wrong: Vec<String>, of: usize, what: &str) {
    assert!(
        wrong.is_empty(),
        "{} of {of} {what}:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn text_that_holds_the_full_suite_passes_without_the_grant() {
    let dir = repo();
    let cases = [
        // A heredoc fed to cat, written to a file.
        "cat > notes.md <<'EOF'\ncargo test\ncargo nextest run --locked\nEOF",
        // The same heredoc unquoted, with nothing the shell would run in it.
        "cat > notes.md <<EOF\ncargo test\nEOF",
        // A heredoc fed to python.
        "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['cargo', 'test'])\nEOF",
        // A heredoc fed to git commit.
        "git commit -F - <<'EOF'\nfix: x\n\ncargo nextest run --no-fail-fast\nEOF",
        // A commit message in a substitution of cat with a heredoc.
        "git commit -m \"$(cat <<'EOF'\nfix: x\n\ncargo test\nEOF\n)\"",
        // A quoted message, pattern or text.
        "git commit -m \"run cargo test before the push\"",
        "grep -rn 'cargo nextest run' docs/",
        "echo \"cargo test\"",
        // The argument of bash -c, sh -c and a quoted eval (section 5.3 names this one).
        "bash -c 'cargo test'",
        "sh -c \"cargo nextest run\"",
        "eval 'cargo test'",
    ];
    assert_none(wrong(dir.path(), &cases, 0), cases.len(), "refused");
}

#[test]
fn the_full_suite_as_words_is_still_refused_without_the_grant() {
    let dir = repo();
    let cases = [
        "cargo test",
        "cargo nextest run --locked --no-fail-fast",
        "RUST_LOG=1 timeout 600 cargo nextest run",
        "env -u X cargo test",
        "cd . && cargo nextest run",
        "\"cargo\" 'test'",
        // A substitution the shell runs, also in the body of an unquoted heredoc.
        "echo $(cargo test)",
        "cat <<EOF\n$(cargo nextest run)\nEOF",
        // After a heredoc, on the command's own line.
        "cat > notes.md <<'EOF'\nx\nEOF\ncargo test",
        // A guessed expansion does not narrow the run: of two values the reader takes the first,
        // and it expands inside single quotes too.
        "X=--lib; X=; cargo test $X",
        "X=--lib; cargo test '$X'",
        "C=test; X=--lib; X=; cargo $C $X",
        "W=echo; W=cargo; $W test",
        "C=ls; C='cargo test'; $C",
        // An expanded subcommand may be test.
        "C=test; cargo $C",
    ];
    assert_none(
        wrong(dir.path(), &cases, 2),
        cases.len(),
        "went without the grant",
    );
}

#[test]
fn a_narrowed_run_and_other_commands_pass() {
    let dir = repo();
    let cases = [
        "cargo nextest run --locked --test door",
        "cargo nextest run --lib",
        "cargo test --locked --doc",
        "cargo build",
        "echo cargo test",
        "$PY script.py",
    ];
    assert_none(wrong(dir.path(), &cases, 0), cases.len(), "refused");
}

/// Two suites in one command are two, whichever reading finds each (S-2), with the grant held.
#[test]
fn two_suites_in_one_command_are_refused_with_the_grant() {
    let dir = repo();
    let common = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .expect("run git");
    let common = String::from_utf8_lossy(&common.stdout).trim().to_string();
    let task = Path::new(&common)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let grants = dir.path().join("hooks").join("suite-grant");
    std::fs::create_dir_all(&grants).expect("grant folder");
    std::fs::write(grants.join(task), "").expect("grant marker");
    let (code, err) = hook(dir.path(), "cargo test --lib");
    assert_eq!(code, 0, "a narrowed run was refused: {err}");
    let (code, err) = hook(dir.path(), "cargo nextest run");
    assert_eq!(code, 0, "the full suite was refused with the grant: {err}");
    for two in [
        "cargo test & cargo nextest run",
        "C=test; X=--lib; X=; cargo $C & cargo test $X",
    ] {
        let (code, err) = hook(dir.path(), two);
        assert!(
            code == 2 && err.contains("line S-2") && err.contains("2 times"),
            "{two:?}: exit {code}: {err}"
        );
    }
}
