//! Issue 2485: `makiba hook worker-boundary` reads every node call with its environment (step
//! S-27). A `NODE_` variable outside the harmless list (`NODE_DISABLE_COMPILE_CACHE`,
//! `NODE_NO_WARNINGS`, `NODE_ENV`), inherited by the hook's process or spelled anywhere in the
//! command, refuses the node call: through `NODE_OPTIONS`, `NODE_V8_COVERAGE` and the like node
//! loads code or writes files the hook does not read. The node calls that pass today still pass
//! with no such variable.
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
    /// The exit code and standard error of the hook for the Bash `command`, the hook's process
    /// holding no `NODE_` variable but those of `inherited`.
    fn bash(&self, command: &str, inherited: &[(&str, &str)]) -> (i32, String) {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": self.root.to_str().unwrap(),
            "tool_input": {"command": command},
        });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
        cmd.args(["hook", "worker-boundary"]);
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("NODE_") {
                cmd.env_remove(&k);
            }
        }
        for (k, v) in inherited {
            cmd.env(k, v);
        }
        let mut child = cmd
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

    fn refused(&self, command: &str, inherited: &[(&str, &str)]) {
        let (code, err) = self.bash(command, inherited);
        assert_eq!(
            code, 2,
            "{command} with {inherited:?} inherited must be refused; stderr: {err}"
        );
        assert!(
            err.contains(S27),
            "{command} is refused by step S-27: {err}"
        );
        assert!(
            err.contains("node's environment sets a NODE_ variable"),
            "{command}'s refusal names node's environment: {err}"
        );
    }

    fn passes(&self, command: &str, inherited: &[(&str, &str)]) {
        let (code, err) = self.bash(command, inherited);
        assert_eq!(
            code, 0,
            "{command} with {inherited:?} inherited must pass; stderr: {err}"
        );
    }
}

#[test]
fn node_with_an_unlisted_node_variable_on_the_line_is_refused() {
    let w = world();
    for cmd in [
        // The Issue's two forms.
        "NODE_OPTIONS=--require=./x.js node tests/a.test.js",
        "NODE_V8_COVERAGE=src node tests/a.test.js",
        // Other variables through which node writes files of its own.
        "NODE_COMPILE_CACHE=src node tests/a.test.js",
        "NODE_REDIRECT_WARNINGS=src/w node tests/a.test.js",
        // Bound through env, export, a quote-split name, or a name the shell completes.
        "env NODE_OPTIONS=--require=./x.js node tests/a.test.js",
        "export NODE_V8_COVERAGE=src; node tests/a.test.js",
        "export NO\"\"DE_OPTIONS=--require=./x.js; node tests/a.test.js",
        "export NODE_$X=src; node tests/a.test.js",
        "suffix=_NEW; export NODE_ENV${suffix}=1; node tests/a.test.js",
        "export NODE_ENV{_NEW,}=1; node tests/a.test.js",
        // Bound on an outer line of a shell body.
        "NODE_V8_COVERAGE=src bash -c 'node tests/a.test.js'",
        // Every form of node call the hook reads.
        "NODE_OPTIONS=--require=./x.js node -e 'console.log(1)'",
        "NODE_OPTIONS=--require=./x.js node -v",
    ] {
        w.refused(cmd, &[]);
    }
}

#[test]
fn node_with_an_unlisted_node_variable_inherited_is_refused() {
    let w = world();
    for var in [
        ("NODE_V8_COVERAGE", "src"),
        ("NODE_OPTIONS", "--require=./x.js"),
        ("NODE_COMPILE_CACHE", "src"),
    ] {
        w.refused("node tests/a.test.js", &[var]);
    }
}

#[test]
fn node_calls_that_pass_today_still_pass_without_such_a_variable() {
    let w = world();
    for cmd in [
        "node tests/a.test.js",
        "node -e 'console.log(1)'",
        "printf x | node -v",
        "node --test tests/a.test.js",
        // The harmless variables.
        "NODE_ENV=test node tests/a.test.js",
        "NODE_NO_WARNINGS=1 node tests/a.test.js",
        // A line that names a variable but runs no node.
        "grep -n NODE_OPTIONS src/a.rs",
    ] {
        w.passes(cmd, &[]);
    }
    w.passes(
        "node tests/a.test.js",
        &[("NODE_DISABLE_COMPILE_CACHE", "1")],
    );
}
