//! Issue 2474: `makiba hook worker-boundary` lets node's test runner pass when it names its test
//! files (`node --test` with a quoted or unquoted pattern), as it lets other test runners pass,
//! and still refuses node reading code from standard input (`node -`, `node --test -`) and
//! inline code that names a tracked file (step S-27).
//!
//! The test runs the built hook as Claude Code would, with a Bash payload, in a git repository
//! of its own whose tracked files are `src/a.rs` and `tests/a.test.js`.

use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How a refusal of this hook's step begins.
const S27: &str = "refused by hook worker-boundary (line S-27";

/// A worker's folder (a git repository with tracked files), its home and its `$TMPDIR`.
struct World {
    _dirs: Vec<tempfile::TempDir>,
    root: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn world() -> World {
    let dirs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let canon = |d: &tempfile::TempDir| d.path().canonicalize().unwrap();
    let (root, home, tmp) = (canon(&dirs[0]), canon(&dirs[1]), canon(&dirs[2]));
    git(&root, &["init", "-q"]);
    for f in ["src/a.rs", "tests/a.test.js"] {
        let p = root.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "a\n").unwrap();
    }
    git(&root, &["add", "--", "."]);
    std::fs::create_dir(root.join(".makiba-keep")).unwrap();
    World {
        _dirs: dirs,
        root,
        home,
        tmp,
    }
}

impl World {
    /// The exit code and standard error of the hook for the Bash `command`.
    fn bash(&self, command: &str) -> (i32, String) {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": self.root.to_str().unwrap(),
            "tool_input": {"command": command},
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "worker-boundary"])
            .env("CLAUDE_PROJECT_DIR", &self.root)
            .env("HOME", &self.home)
            .env("TMPDIR", &self.tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("CLAUDE_CODE_TMPDIR")
            .env_remove("CDPATH")
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn makiba");
        // The hook may refuse before it has read everything.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

#[test]
fn node_test_naming_its_files_passes() {
    let w = world();
    for cmd in [
        // The project's suite command, as its CI runs it, and the unquoted form.
        "node --test \"tests/*.test.js\"",
        "node --test tests/*.test.js",
        // With a built-in reporter.
        "node --test --test-reporter=spec \"tests/*.test.js\"",
        // The runner's other operand forms: its default patterns, a folder, a file list.
        "node --test",
        "node --test tests/",
        "node --test tests/a.test.js tests/b.test.js",
    ] {
        let (code, err) = w.bash(cmd);
        assert_eq!(code, 0, "{cmd} must pass: {err}");
    }
}

#[test]
fn node_reading_code_from_standard_input_stays_refused() {
    let w = world();
    for cmd in [
        "printf 'require(\"fs\")' | node -",
        "printf 'require(\"fs\")' | node --test -",
        // Without --test, node with no script reads its code from standard input.
        "printf 'require(\"fs\")' | node",
    ] {
        let (code, err) = w.bash(cmd);
        assert_eq!(code, 2, "{cmd} must be refused: {err}");
        assert!(
            err.contains(S27) && err.contains("code read from standard input"),
            "{cmd}: the refusal names S-27 and standard input: {err}"
        );
    }
}

#[test]
fn node_test_with_an_option_outside_its_exact_form_stays_refused() {
    let w = world();
    for cmd in [
        // An option that writes a file is not of the runner's listed options: the call is read
        // as before, and its pattern is no script that exists.
        "node --test --test-reporter-destination=src/a.rs \"tests/*.test.js\"",
        // A reporter that is not built in is a module node loads and runs: inline code.
        "node --test '--test-reporter=data:text/javascript,require(\"fs\").writeFileSync(\"src/a.rs\",\"x\")' \"tests/*.test.js\"",
        // Words the shell may turn into such an option.
        "node --test $OPTIONS \"tests/*.test.js\"",
        "node --test --test-reporter=$R \"tests/*.test.js\"",
        "node --test \"tests/*.test.js\" `cat $TMPDIR/opts`",
        "node --test *.test.js",
        "node --test {--test-only,tests/a.test.js}",
    ] {
        let (code, err) = w.bash(cmd);
        assert_eq!(code, 2, "{cmd} must be refused: {err}");
        assert!(err.contains(S27), "{cmd}: the refusal names S-27: {err}");
    }
}

#[test]
fn node_test_with_inline_code_naming_a_tracked_file_stays_refused() {
    let w = world();
    let cmd = "node --test -e 'require(\"fs\").writeFileSync(\"src/a.rs\", \"x\")'";
    let (code, err) = w.bash(cmd);
    assert_eq!(code, 2, "{cmd} must be refused: {err}");
    assert!(
        err.contains(S27) && err.contains("src/a.rs"),
        "{cmd}: the refusal names S-27 and the file: {err}"
    );
}
