//! Issue 2276 (lines S-1 and S-2): the full-suite grant knows more than cargo. In a worktree of
//! another language, the hook `full-suite` refuses that language's full suite without the grant
//! (`go test ./...`, an npm, pnpm or yarn test script, Vitest or Jest, pytest, tox) and lets a run
//! narrowed to some targets through, as it does a narrowed cargo run; and a suite of that language
//! running with its working folder in the worktree is seen by `daemon::suite::running`, so that a
//! second suite is refused while it runs.
//!
//! The worktree is a stand-in Go repository: a git repository with a `go.mod` and a hooks folder,
//! with no makibad. A running suite is a stand-in script named as the program, which the kernel
//! names after the script and `/proc/<pid>/cmdline` shows as `/bin/sh <script> <args>`.

mod common;

use common::exe;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// A stand-in Go worktree: a git repository with `go.mod` and its hooks folder, which holds no
/// full-suite grant.
struct Worktree {
    dir: tempfile::TempDir,
    hooks: PathBuf,
}

impl Worktree {
    fn new() -> Worktree {
        let dir = tempfile::tempdir().expect("tempdir");
        let hooks = tempfile::tempdir().expect("hooks").keep();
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
        std::fs::write(
            dir.path().join("go.mod"),
            "module example.com/m\n\ngo 1.22\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("pkg/a")).unwrap();
        Worktree { dir, hooks }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Writes makibad's marker of this worktree's grant, the task being the name of the git
    /// common folder, as the hook reads it.
    fn grant(&self) {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()
            .expect("run git");
        assert!(out.status.success(), "git rev-parse: {out:?}");
        let common = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let task = Path::new(&common).file_name().unwrap().to_owned();
        let dir = self.hooks.join(makiba::daemon::suite::SUITE_GRANT);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(task), "1\n").unwrap();
    }
}

/// The exit code and standard error of `makiba hook full-suite` on a Bash call of `command` made
/// in `dir`.
fn hook(dir: &Path, command: &str) -> (i32, String) {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": command},
        "cwd": dir,
    })
    .to_string();
    // No user config of tox from this machine (Issue 2336).
    let home = tempfile::tempdir().expect("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "full-suite"])
        .env("CLAUDE_PROJECT_DIR", dir)
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .current_dir(dir)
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

/// A stand-in for a running program: an executable script named `name` in a folder of its own
/// (named `folder`), run with `args` and its working folder `dir`. The script forks a sleep that
/// keeps its name and writes a mark once it has; it is killed and reaped with its whole process
/// group when dropped.
struct Running(Child, PathBuf);

impl Running {
    fn start(folder: &str, name: &str, args: &[&str], dir: &Path) -> Running {
        let bin = tempfile::tempdir().unwrap().keep().join(folder);
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join(name);
        // Neither `sleep` is the last command, so that no shell execs it and loses its name.
        exe::write(
            &program,
            "#!/bin/sh\n( sleep 120; true ) &\n: > \"$0.forked\"\nsleep 120\ntrue\n",
        );
        let child = Command::new(&program)
            .args(args)
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let forked = bin.join(format!("{name}.forked"));
        let until = Instant::now() + WAIT;
        while !forked.exists() {
            assert!(Instant::now() < until, "the stand-in {name} did not fork");
            std::thread::sleep(Duration::from_millis(10));
        }
        Running(child, dir.to_path_buf())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: kill has no preconditions; the group is the child's own (`process_group(0)`).
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
        // A killed process is gone from /proc only once it has exited.
        let until = Instant::now() + WAIT;
        while makiba::daemon::suite::running(&self.1) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// 1. Without the grant, the full suite of another language is refused for the missing grant;
///    a run narrowed to some targets, and a command that runs no tests, go.
#[test]
fn the_hook_refuses_a_full_suite_of_another_language_without_the_grant() {
    let w = Worktree::new();
    let full = [
        "go test ./...",
        "go test -run TestA ./...",
        "go -C . test ./...",
        "npm test",
        "pnpm test",
        "yarn test",
        "npm run test",
        "npx vitest run",
        "npx jest",
        "node node_modules/vitest/vitest.mjs run",
        "npx jest --selectProjects a",
        "npx jest --cacheDirectory /tmp/jest-cache",
        "npx jest --testPathPatterns='.*'",
        "npx jest .",
        "npx jest /",
        "npx vitest run src",
        "pytest",
        "pytest tests",
        "pytest --unknown-opt tests/test_a.py",
        "python3 -m pytest -q",
        "tox",
        "tox -e py311",
        "tox -- -k name",
    ];
    let mut wrong = Vec::new();
    for command in full {
        let (code, err) = hook(w.path(), command);
        if code != 2 || !err.contains("does not hold makibad's full-suite grant") {
            wrong.push(format!("{command:?} exits {code}: {err}"));
        }
    }
    let narrowed = [
        "go test ./pkg/a -run TestA",
        "go -C . test ./pkg/a",
        "go build ./...",
        "go vet ./...",
        "npm test -- src/a.test.ts",
        "npx vitest run src/a.test.ts",
        "pytest tests/test_a.py -k x",
        "tox -e py311 -- tests/test_a.py",
        "npm install",
    ];
    for command in narrowed {
        let (code, err) = hook(w.path(), command);
        if code != 0 {
            wrong.push(format!("{command:?} was refused ({code}): {err}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 2. A suite of another language whose working folder is in the worktree is seen; a program of
///    that language that runs no tests is not.
#[test]
fn a_suite_of_another_language_running_in_the_worktree_is_seen() {
    let w = Worktree::new();
    assert!(!makiba::daemon::suite::running(w.path()));
    for (folder, name, args) in [
        ("bin", "go", &["test", "./..."][..]),
        ("my project", "go", &["test", "./..."][..]),
        ("bin", "vitest", &["run"][..]),
        ("bin", "vitest.mjs", &["run"][..]),
        ("bin", "pytest", &["-q"][..]),
        ("bin", "npm", &["test"][..]),
    ] {
        {
            let _running = Running::start(folder, name, args, w.path());
            assert!(
                makiba::daemon::suite::running(w.path()),
                "{folder}/{name} {args:?} runs and is not seen"
            );
        }
        assert!(
            !makiba::daemon::suite::running(w.path()),
            "{folder}/{name} {args:?} ended and is still seen"
        );
    }
    for (name, args) in [
        ("go", &["build", "./..."][..]),
        ("npm", &["install", "test"][..]),
    ] {
        let _running = Running::start("bin", name, args, w.path());
        assert!(
            !makiba::daemon::suite::running(w.path()),
            "{name} {args:?} runs no tests and is seen as a suite"
        );
    }
}

/// 3. Which command line, as `/proc/<pid>/cmdline` holds it, is a running suite.
#[test]
fn which_command_line_is_a_running_suite() {
    use makiba::daemon::suite::cmdline_is_suite;
    let suites: &[&[u8]] = &[
        b"go\0test\0./...\0",
        b"/bin/sh\0/tmp/my project/go\0test\0",
        b"node\0/x/node_modules/.bin/vitest\0run\0",
        b"node (vitest 1)\0\0\0",
        b"npm test\0",
        b"python3\0-m\0pytest\0",
        b"npm\0run\0test\0",
        b"pnpm\0--filter\0a\0test\0",
        b"tox\0",
        b"node\0/x/node_modules/vitest/vitest.mjs\0run\0",
        b"node\0/x/node_modules/jest/bin/jest.js\0",
        b"node\0/x/npm/bin/npm-cli.js\0test\0",
        b"go\0-C\0/w\0test\0./...\0",
    ];
    let others: &[&[u8]] = &[
        b"go\0build\0",
        b"go\0run\0./cmd/test\0",
        b"npm\0install\0test\0",
        b"npm\0--prefix\0test\0install\0",
        b"pnpm\0add\0test\0",
        b"node\0server.js\0",
        b"rg\0pytest\0",
        b"/tmp/my project/go\0",
        b"",
    ];
    let mut wrong = Vec::new();
    for c in suites {
        if !cmdline_is_suite(c) {
            wrong.push(format!("{:?} is a suite", String::from_utf8_lossy(c)));
        }
    }
    for c in others {
        if cmdline_is_suite(c) {
            wrong.push(format!("{:?} is no suite", String::from_utf8_lossy(c)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 4. With the grant, the full suite goes; while a suite of another language runs in the
///    worktree, a second is refused.
#[test]
fn the_hook_refuses_a_second_suite_while_one_of_another_language_runs() {
    let w = Worktree::new();
    w.grant();
    let (code, err) = hook(w.path(), "go test ./...");
    assert_eq!(code, 0, "the full suite with the grant was refused: {err}");
    {
        let _running = Running::start("bin", "go", &["test", "./..."], w.path());
        let (code, err) = hook(w.path(), "go test ./...");
        assert_eq!(code, 2, "a second suite went while one runs: {err}");
        assert!(
            err.contains("a full suite already runs"),
            "the refusal does not say a suite runs: {err}"
        );
    }
    let (code, err) = hook(w.path(), "go test ./...");
    assert_eq!(
        code, 0,
        "the full suite after the first ended was refused: {err}"
    );
}
