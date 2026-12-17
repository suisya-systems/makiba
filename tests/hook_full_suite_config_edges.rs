//! Issue 2306, edges the diff review found: a commented `{posargs}` does not forward anything; a
//! test script that itself selects every test is not narrowed by the words after `--`; a command
//! that changes folder, or names one, reads another project's config than the one looked at, so
//! it is the full suite.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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

fn code(dir: &Path, command: &str) -> i32 {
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
        .current_dir(dir)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    child
        .wait_with_output()
        .expect("wait for makiba")
        .status
        .code()
        .unwrap_or(-1)
}

fn check(dir: &Path, cases: &[&str], want: i32) {
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|c| {
            let got = code(dir, c);
            (got != want).then(|| format!("{c:?}: exit {got}, wanted {want}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn a_commented_posargs_forwards_nothing() {
    let w = repo();
    let d = w.path();
    std::fs::write(
        d.join("tox.ini"),
        "[testenv]\n# commands = pytest {posargs}\n; {posargs}\ncommands = pytest\n",
    )
    .unwrap();
    check(d, &["tox -- tests/test_a.py"], 2);
}

#[test]
fn a_command_that_runs_pytest_without_posargs_is_not_narrowed() {
    let w = repo();
    let d = w.path();
    for (ini, want) in [
        ("[testenv]\ncommands =\n    pytest\n    echo {posargs}\n", 2),
        (
            "[testenv]\ncommands = pytest {posargs}\ncommands_post = pytest\n",
            2,
        ),
        (
            "[testenv:a]\ncommands = pytest\n[testenv:b]\ncommands = pytest {posargs}\n",
            2,
        ),
        (
            "[testenv]\ndeps =\n    pytest\ncommands = pytest {posargs}\n",
            0,
        ),
        (
            "[testenv]\ncommands =\n    pip check\n    pytest {posargs}\n",
            2,
        ),
        (
            "[testenv]\ncommands = pytest {posargs}\ncommands_post = cargo test\n",
            2,
        ),
        (
            "[testenv]\ncommands =\n    pytest {posargs}\n    cargo test\n",
            2,
        ),
        ("[testenv]\ncommands = python -m pytest -q {posargs}\n", 0),
    ] {
        std::fs::write(d.join("tox.ini"), ini).unwrap();
        check(d, &["tox -- tests/test_a.py"], want);
    }
}

#[test]
fn several_commands_on_one_line_each_take_the_words() {
    let w = repo();
    let d = w.path();
    for (toml, want) in [
        (
            "[env_run_base]\ncommands = [[\"pytest\"], [\"pytest\", { replace = \"posargs\" }]]\n",
            2,
        ),
        (
            "[env_run_base]\ncommands = [[\"pytest\", { replace = \"posargs\" }]]\n",
            0,
        ),
    ] {
        std::fs::write(d.join("tox.toml"), toml).unwrap();
        check(d, &["tox -- tests/test_a.py"], want);
    }
}

#[test]
fn a_script_ending_in_a_value_option_takes_the_first_forwarded_word() {
    let w = repo();
    let d = w.path();
    std::fs::write(
        d.join("package.json"),
        serde_json::json!({"scripts": {"test": "jest --testNamePattern"}}).to_string(),
    )
    .unwrap();
    check(d, &["npm test -- a.test.ts"], 2);
}

#[test]
fn the_config_is_read_where_the_command_runs() {
    let w = repo();
    let root = w.path();
    let sub = root.join("pkg");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        root.join("package.json"),
        "{\"scripts\": {\"test\": \"vitest run\"}}",
    )
    .unwrap();
    std::fs::write(
        sub.join("package.json"),
        "{\"scripts\": {\"test\": \"vitest run && eslint .\"}}",
    )
    .unwrap();
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": "npm test -- src/a.test.ts"},
        "cwd": sub,
    })
    .to_string();
    // No user config of tox from this machine (Issue 2336).
    let home = tempfile::tempdir().expect("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "full-suite"])
        .current_dir(root)
        .env("CLAUDE_PROJECT_DIR", root)
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let got = child.wait_with_output().unwrap().status.code().unwrap();
    assert_eq!(got, 2, "the package's own script is the one read");
}

#[test]
fn a_fixed_selector_in_the_config_is_not_narrowed_by_the_forwarded_words() {
    let w = repo();
    let d = w.path();
    for (ini, want) in [
        ("[testenv]\ncommands = pytest tests {posargs}\n", 2),
        ("[testenv]\ncommands = pytest -q --cov=pkg {posargs}\n", 0),
        (
            "[testenv]\ncommands = pytest -q tests/test_b.py {posargs}\n",
            0,
        ),
    ] {
        std::fs::write(d.join("tox.ini"), ini).unwrap();
        check(d, &["tox -- tests/test_a.py"], want);
    }
    std::fs::remove_file(d.join("tox.ini")).unwrap();
    std::fs::write(
        d.join("tox.toml"),
        "[env_run_base]\ncommands = [[\"pytest\", \"tests\", { replace = \"posargs\" }]]\n",
    )
    .unwrap();
    check(d, &["tox -- tests/test_a.py"], 2);
}

#[test]
fn a_quote_or_an_option_that_takes_the_words_is_not_narrowing() {
    let w = repo();
    let d = w.path();
    for ini in [
        "[testenv]\ncommands = pytest \"tests\" {posargs}\n",
        "[testenv]\ncommands = pytest --ignore {posargs}\n",
        "[testenv]\ncommands = pytest -k {posargs}\n",
        "[testenv]\ncommands = pytest {posargs} && pytest\n",
    ] {
        std::fs::write(d.join("tox.ini"), ini).unwrap();
        check(d, &["tox -- tests/test_a.py"], 2);
    }
}

#[test]
fn quoted_words_and_comments_are_no_directory_change() {
    let w = repo();
    std::fs::write(
        w.path().join("package.json"),
        "{\"scripts\": {\"test\": \"vitest run\"}}",
    )
    .unwrap();
    check(
        w.path(),
        &[
            "echo \"cd\" && npm test -- src/a.test.ts",
            "npm test -- src/a.test.ts",
        ],
        0,
    );
}

#[test]
fn a_script_with_a_comment_or_a_redirection_is_not_read() {
    let w = repo();
    for script in ["jest # run tests", "jest > out.txt", "jest 2>&1", "jest;"] {
        std::fs::write(
            w.path().join("package.json"),
            serde_json::json!({"scripts": {"test": script}}).to_string(),
        )
        .unwrap();
        check(w.path(), &["npm test -- src/a.test.ts"], 2);
    }
}

#[test]
fn only_a_plainly_written_command_line_is_read_in_this_folder() {
    let w = repo();
    // The root has no config, so a line that stays here would pass.
    check(
        w.path(),
        &[
            "D=cd; $D sub && npm test -- src/a.test.ts",
            "c{d,} sub && npm test -- src/a.test.ts",
            "eval 'cd sub' && npm test -- src/a.test.ts",
            "cd sub && npm test -- src/a.test.ts",
            "cd sub || npm test -- src/a.test.ts",
            "cd sub\nnpm test -- src/a.test.ts",
            "$(echo cd) sub && npm test -- src/a.test.ts",
            "c* sub && npm test -- src/a.test.ts",
        ],
        2,
    );
}

#[test]
fn help_does_not_clear_a_script_that_is_not_read() {
    let w = repo();
    std::fs::write(
        w.path().join("package.json"),
        "{\"scripts\": {\"test\": \"vitest run && eslint .\"}}",
    )
    .unwrap();
    check(w.path(), &["npm test -- --help"], 2);
}

#[test]
fn a_lifecycle_script_of_another_suite_is_not_verified() {
    let w = repo();
    std::fs::write(
        w.path().join("package.json"),
        serde_json::json!({"scripts": {"test": "jest", "pretest": "cargo test"}}).to_string(),
    )
    .unwrap();
    check(w.path(), &["npm test -- src/a.test.ts"], 2);
}

#[test]
fn a_tox_override_may_replace_the_commands() {
    let w = repo();
    std::fs::write(
        w.path().join("tox.ini"),
        "[testenv]\ncommands = pytest {posargs}\n",
    )
    .unwrap();
    check(
        w.path(),
        &[
            "tox -x testenv.commands=pytest -- tests/test_a.py",
            "tox --override testenv.commands=pytest -- tests/test_a.py",
        ],
        2,
    );
}

#[test]
fn a_config_in_a_parent_folder_is_read() {
    let w = repo();
    let sub = w.path().join("pkg");
    std::fs::create_dir_all(&sub).unwrap();
    let run = |command: &str| {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "cwd": sub,
        })
        .to_string();
        // No user config of tox from this machine (Issue 2336).
        let home = tempfile::tempdir().expect("home");
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "full-suite"])
            .current_dir(&sub)
            .env_remove("CLAUDE_PROJECT_DIR")
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn makiba");
        let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
        child.wait_with_output().unwrap().status.code().unwrap()
    };
    std::fs::write(
        w.path().join("package.json"),
        "{\"scripts\": {\"test\": \"vitest run && eslint .\"}}",
    )
    .unwrap();
    std::fs::write(w.path().join("tox.ini"), "[testenv]\ncommands = pytest\n").unwrap();
    assert_eq!(run("npm test -- src/a.test.ts"), 2);
    assert_eq!(run("tox -- tests/test_a.py"), 2);
}

#[test]
fn repeated_tox_config_options_are_not_narrowing() {
    let w = repo();
    let d = w.path();
    std::fs::write(
        d.join("narrow.ini"),
        "[testenv]\ncommands = pytest {posargs}\n",
    )
    .unwrap();
    std::fs::write(d.join("full.ini"), "[testenv]\ncommands = pytest\n").unwrap();
    check(d, &["tox -c narrow.ini -- tests/test_a.py"], 0);
    check(
        d,
        &[
            "tox -c narrow.ini -c full.ini -- tests/test_a.py",
            "tox -c full.ini -c narrow.ini -- tests/test_a.py",
            "tox --conf=narrow.ini -- tests/test_a.py",
        ],
        2,
    );
}

#[test]
fn a_wrapper_that_changes_folder_is_seen() {
    let w = repo();
    check(
        w.path(),
        &[
            "command -- cd sub && npm test -- src/a.test.ts",
            "env -u X cd sub && npm test -- src/a.test.ts",
            "env --chdir sub npm test -- src/a.test.ts",
            "env --chdir=sub tox -- tests/test_a.py",
        ],
        2,
    );
}

#[test]
fn a_lifecycle_script_that_calls_another_script_is_not_verified() {
    let w = repo();
    let d = w.path();
    std::fs::write(
        d.join("package.json"),
        serde_json::json!({"scripts": {"test": "jest", "pretest": "npm run all", "all": "jest"}})
            .to_string(),
    )
    .unwrap();
    check(d, &["npm test -- src/a.test.ts"], 2);
}

#[test]
fn a_cd_joined_without_blanks_is_seen() {
    let w = repo();
    check(
        w.path(),
        &[
            "true;cd sub && npm test -- src/a.test.ts",
            "true&&cd sub;tox -- tests/test_a.py",
        ],
        2,
    );
}

#[test]
fn a_lifecycle_script_that_runs_a_suite_is_not_narrowed() {
    let w = repo();
    let d = w.path();
    for (scripts, want) in [
        (serde_json::json!({"test": "jest", "pretest": "jest"}), 2),
        (
            serde_json::json!({"test": "jest", "posttest": "vitest run"}),
            2,
        ),
        (serde_json::json!({"test": "jest", "pretest": "tsc"}), 2),
        (
            serde_json::json!({"test": "jest", "pretest": "cargo test"}),
            2,
        ),
    ] {
        std::fs::write(
            d.join("package.json"),
            serde_json::json!({ "scripts": scripts }).to_string(),
        )
        .unwrap();
        check(d, &["npm test -- src/a.test.ts"], want);
    }
}

#[test]
fn a_script_that_selects_every_test_is_not_narrowed_by_the_words_after_the_dashes() {
    let w = repo();
    let d = w.path();
    for (script, want) in [
        ("vitest run .", 2),
        ("jest src", 2),
        ("vitest run --unknown-flag", 2),
        ("vitest run --reporter=dot", 0),
        ("vitest run src/b.test.ts", 0),
    ] {
        std::fs::write(
            d.join("package.json"),
            serde_json::json!({"scripts": {"test": script}}).to_string(),
        )
        .unwrap();
        check(d, &["npm test -- src/a.test.ts"], want);
    }
}

#[test]
fn a_command_that_changes_or_names_a_folder_is_the_full_suite() {
    let w = repo();
    let d = w.path();
    // The root has no config, so the run would pass; the folder it moves to is not read.
    check(
        d,
        &[
            "cd sub && npm test -- src/a.test.ts",
            "(cd sub; yarn test src/a.test.ts)",
            "npm --prefix sub test -- src/a.test.ts",
            "pnpm --filter a test -- src/a.test.ts",
            "cd sub && tox -- tests/test_a.py",
            "tox --workdir sub -- tests/test_a.py",
        ],
        2,
    );
    check(
        d,
        &["npm test -- src/a.test.ts", "tox -- tests/test_a.py"],
        0,
    );
}
