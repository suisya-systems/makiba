//! Issue 2316: the full-suite hook reads a tox config fail-closed. An indented `commands` key is a
//! command key; a TOML table header outside an allowlist of exact spellings makes the config
//! unread, and a pyproject.toml that may hold tox's table in another spelling is tox's config;
//! any `-x…` word, any prefix of `--override` from `--o` on, and any `TOX_*` variable in the
//! command line or in the hook's own environment make the run the full suite.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The narrowing command of a TOML config.
const NARROW: &str = "commands = [[\"pytest\", { replace = \"posargs\" }]]\n";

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

/// The hook's exit for `command` run in `dir`, with `env` set in the hook's environment and no
/// other `TOX_*` variable of this process.
fn code(dir: &Path, command: &str, env: &[(&str, &str)]) -> i32 {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": command},
        "cwd": dir,
    })
    .to_string();
    // No user config of tox from this machine (Issue 2336).
    let home = tempfile::tempdir().expect("home");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
    cmd.args(["hook", "full-suite"])
        .current_dir(dir)
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TOX_") {
            cmd.env_remove(name);
        }
    }
    cmd.envs(env.iter().copied());
    let mut child = cmd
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

/// Writes each config of `cases` alone as `file` in a fresh repository and checks the exit of
/// `command` against the wanted one.
fn configs(file: &str, command: &str, cases: &[(String, i32)]) {
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(text, want)| {
            let w = repo();
            std::fs::write(w.path().join(file), text).unwrap();
            let got = code(w.path(), command, &[]);
            (got != *want).then(|| format!("{file} {text:?}: exit {got}, wanted {want}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// One case of `commands`: the command line, the hook's environment, the wanted exit.
type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], i32);

/// Checks the exit of each command of `cases` with tox.ini forwarding `{posargs}` to pytest.
fn commands(cases: &[Case]) {
    let w = repo();
    std::fs::write(
        w.path().join("tox.ini"),
        "[testenv]\ncommands = pytest {posargs}\n",
    )
    .unwrap();
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(command, env, want)| {
            let got = code(w.path(), command, env);
            (got != *want).then(|| format!("{command:?} with {env:?}: exit {got}, wanted {want}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn an_indented_command_key_is_read() {
    configs(
        "tox.toml",
        "tox -- tests/test_a.py",
        &[(
            format!(
                "[env_run_base]\ndescription = \"x\"\n  commands_pre = [[\"pytest\"]]\n{NARROW}"
            ),
            2,
        )],
    );
    // An INI continuation that reads as a key is not stripped to a narrowing command.
    configs(
        "tox.ini",
        "tox -- tests/test_a.py",
        &[(
            "[testenv]\ncommands = pytest {posargs}\n    commands = pytest {posargs}\n".into(),
            2,
        )],
    );
    configs(
        "pyproject.toml",
        "tox -- tests/test_a.py",
        &[(
            "[tool.tox]\nlegacy_tox_ini = \"\"\"\n[testenv]\ncommands = pytest {posargs}\n    commands = pytest {posargs}\n\"\"\"\n".into(),
            2,
        )],
    );
}

#[test]
fn a_tox_table_other_than_the_base_one_is_not_read() {
    let full = "[env.full]\n\"commands\" = [[\"pytest\"]]\n";
    configs(
        "tox.toml",
        "tox -e full -- tests/test_a.py",
        &[
            (format!("[env_run_base]\n{NARROW}\n{full}"), 2),
            (
                format!("[env_run_base]\n{NARROW}\n[env.full]\n  commands = [[\"pytest\"]]\n"),
                2,
            ),
            // A mention cannot turn the check off.
            (
                format!(
                    "# legacy_tox_ini\ndescription = \"legacy_tox_ini\"\n[env_run_base]\n{NARROW}\n{full}"
                ),
                2,
            ),
            // A header after a string the lexer must close is still seen.
            (
                format!("[env_run_base]\n{NARROW}description = \"\"\"a \"b\" c\"\"\"\n{full}"),
                2,
            ),
        ],
    );
    let base = format!("[project]\nname = \"x\"\n\n[tool.tox.env_run_base]\n{NARROW}");
    configs(
        "pyproject.toml",
        "tox -- tests/test_a.py",
        &[
            (base.clone(), 0),
            (
                format!("{base}\n[tool.tox.env.full]\n\"commands\" = [[\"pytest\"]]\n"),
                2,
            ),
            (
                format!(
                    "[tool.tox]\n# legacy_tox_ini\n\n[tool.tox.env_run_base]\n{NARROW}\n[tool.tox.env.full]\n\"commands\" = [[\"pytest\"]]\n"
                ),
                2,
            ),
            // The legacy form stays narrowing as a multi-line string.
            (
                "[tool.tox]\nlegacy_tox_ini = \"\"\"\n[testenv]\ncommands = pytest {posargs}\n\"\"\"\n"
                    .into(),
                0,
            ),
        ],
    );
}

#[test]
fn a_tox_table_in_another_spelling_is_not_read() {
    let base = format!("[tool.tox.env_run_base]\n{NARROW}");
    configs(
        "pyproject.toml",
        "tox -- tests/test_a.py",
        &[
            (
                "[tool.\"tox\".env_run_base]\ncommands = [[\"pytest\"]]\n".into(),
                2,
            ),
            (
                "[ tool.tox ]\nlegacy_tox_ini = \"[testenv]\\ncommands = pytest\"\n".into(),
                2,
            ),
            (
                "[tool]\ntox = { env_run_base = { commands = [[\"pytest\"]] } }\n".into(),
                2,
            ),
            // An escape spells tox without the word in the text.
            (
                "[tool.\"\\u0074ox\".env_run_base]\ncommands = [[\"pytest\"]]\n".into(),
                2,
            ),
            (format!("{base}\n[tool]\nx = 1\n"), 2),
            // A table that is not tox's is allowed.
            (
                format!("{base}\n[[tool.mypy.overrides]]\nmodule = \"a\"\n"),
                0,
            ),
        ],
    );
}

#[test]
fn an_attached_or_abbreviated_override_is_the_full_suite() {
    commands(&[
        ("tox -xtestenv.commands=pytest -- tests/test_a.py", &[], 2),
        (
            "tox --overr=testenv.commands=pytest -- tests/test_a.py",
            &[],
            2,
        ),
        ("tox --o testenv.commands=pytest -- tests/test_a.py", &[], 2),
        ("tox -- tests/test_a.py", &[], 0),
    ]);
}

#[test]
fn a_tox_variable_in_the_line_or_the_environment_is_the_full_suite() {
    commands(&[
        (
            "TOX_OVERRIDE=testenv.commands=pytest tox -- tests/test_a.py",
            &[],
            2,
        ),
        (
            "export TOX_OVERRIDE=testenv.commands=pytest && tox -- tests/test_a.py",
            &[],
            2,
        ),
        (
            "tox -- tests/test_a.py",
            &[("TOX_OVERRIDE", "testenv.commands=pytest")],
            2,
        ),
    ]);
}
