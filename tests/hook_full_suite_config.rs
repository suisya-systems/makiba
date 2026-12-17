//! Issue 2306 (line S-1, follow-up of Issue 2276): the full-suite hook reads the project's config
//! to tell whether the words after `--` reach the test runner. A tox run is narrowed only where
//! the tox config forwards `{posargs}`; an npm, pnpm or yarn test script only where
//! `package.json`'s `scripts.test` is one Vitest or Jest command. Where the config does not, the
//! run is the full suite and is refused without the grant. Where no config is there, the run
//! passes as before.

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
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The commands of `cases` that the hook does not take as `refused` (exit 2 for the missing
/// grant) or passed (exit 0).
fn wrong(dir: &Path, cases: &[&str], refused: bool) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(dir, command);
        let ok = if refused {
            code == 2 && err.contains("does not hold makibad's full-suite grant")
        } else {
            code == 0
        };
        if !ok {
            out.push(format!(
                "{command:?} (refused: {refused}): exit {code}: {err}"
            ));
        }
    }
    out
}

fn put(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).expect("write config");
}

fn none(wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const TOX: &[&str] = &[
    "tox -- tests/test_a.py",
    "tox -e py311 -- tests/test_a.py",
    "python3 -m tox -- tests/test_a.py",
];

const SCRIPTS: &[&str] = &[
    "npm test -- src/a.test.ts",
    "npm run test -- src/a.test.ts",
    "pnpm test -- src/a.test.ts",
    "yarn test src/a.test.ts",
];

#[test]
fn tox_is_narrowed_only_where_the_config_forwards_posargs() {
    let w = repo();
    let d = w.path();
    // No config: tox runs nothing, as before.
    none(wrong(d, TOX, false));

    put(d, "tox.ini", "[testenv]\ncommands = pytest\n");
    none(wrong(d, TOX, true));
    // Words that name no test are the full suite either way.
    none(wrong(d, &["tox", "tox -e py311"], true));

    put(d, "tox.ini", "[testenv]\ncommands = pytest {posargs}\n");
    none(wrong(d, TOX, false));
    put(
        d,
        "tox.ini",
        "[testenv]\ncommands = pytest {posargs:tests}\n",
    );
    none(wrong(d, TOX, false));

    // The other homes of the config.
    std::fs::remove_file(d.join("tox.ini")).unwrap();
    put(d, "tox.toml", "[env_run_base]\ncommands = [[\"pytest\"]]\n");
    none(wrong(d, TOX, true));
    put(
        d,
        "tox.toml",
        "[env_run_base]\ncommands = [[\"pytest\", { replace = \"posargs\" }]]\n",
    );
    none(wrong(d, TOX, false));
    std::fs::remove_file(d.join("tox.toml")).unwrap();
    put(
        d,
        "setup.cfg",
        "[tox:tox]\n\n[testenv]\ncommands = pytest\n",
    );
    none(wrong(d, TOX, true));
    put(
        d,
        "setup.cfg",
        "[tox:tox]\n\n[testenv]\ncommands = pytest {posargs}\n",
    );
    none(wrong(d, TOX, false));
    std::fs::remove_file(d.join("setup.cfg")).unwrap();
    put(
        d,
        "pyproject.toml",
        "[tool.tox]\nlegacy_tox_ini = \"[testenv]\\ncommands = pytest\"\n",
    );
    none(wrong(d, TOX, true));
    put(
        d,
        "pyproject.toml",
        "[tool.tox]\nlegacy_tox_ini = \"[testenv]\\ncommands = pytest {posargs}\"\n",
    );
    none(wrong(d, TOX, false));
    // A setup.cfg or pyproject.toml with no tox section is not tox's config.
    put(d, "pyproject.toml", "[project]\nname = \"x\"\n");
    none(wrong(d, TOX, false));
}

#[test]
fn a_test_script_is_narrowed_only_where_it_is_one_vitest_or_jest_command() {
    let w = repo();
    let d = w.path();
    // No package.json: nothing runs, as before.
    none(wrong(d, SCRIPTS, false));

    for script in [
        "vitest run && eslint .",
        "eslint . ; vitest run",
        "vitest run | tee out",
        "mocha",
        "tsc && vitest run",
    ] {
        put(
            d,
            "package.json",
            &serde_json::json!({"scripts": {"test": script}}).to_string(),
        );
        none(wrong(d, SCRIPTS, true));
        // A run that names no test is the full suite either way.
        none(wrong(d, &["npm test"], true));
    }

    for script in [
        "vitest run",
        "vitest",
        "jest",
        "npx jest --ci",
        "FORCE_COLOR=1 vitest run",
    ] {
        put(
            d,
            "package.json",
            &serde_json::json!({"scripts": {"test": script}}).to_string(),
        );
        none(wrong(d, SCRIPTS, false));
        none(wrong(d, &["npm test"], true));
    }

    // A package.json with no test script runs nothing, so no word of it widens a run.
    put(d, "package.json", "{\"scripts\": {\"build\": \"tsc\"}}");
    none(wrong(d, SCRIPTS, false));
}
