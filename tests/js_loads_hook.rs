//! Issue 1264: the load hook `scripts/js-loads.mjs` records which files under `tests/` a run of
//! JavaScript declared tests loads, and prints the one line the merge gate reads.
//!
//! Each case writes a small repository of JavaScript tests in a temporary folder, runs
//! `node --import <hook> --test --test-isolation=none <files>` there with `MAKIBA_JS_LOADS` naming
//! the record, then `node <hook> --print <record> <head> <test commit>`, and compares the line.
//!
//! - A declared test that loads nothing else under `tests/`: `measured`, naming only itself, with
//!   the sha256 of the hook file.
//! - A helper loaded only through a string-built `import()`, through `require`, or in the test's
//!   own `exit` listener: named.
//! - A worker thread, a child process, `node:test`'s `run()`, or a second loader hook that
//!   short-circuits a helper's load (and one in an `exit` listener): `not measured`.
//! - No record: `not measured`.
//!
//! Needs Node 24 or later on `PATH`.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

const HEAD: &str = "1111111111111111111111111111111111111111";
const MSHA: &str = "2222222222222222222222222222222222222222";

fn hook() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/js-loads.mjs")
}

fn digest() -> String {
    let bytes = std::fs::read(hook()).expect("scripts/js-loads.mjs is there");
    Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn node() -> Command {
    let mut c = Command::new("node");
    c.env_remove("NODE_OPTIONS");
    c
}

#[test]
fn node_is_24_or_later() {
    let out = node().arg("--version").output().expect("node on PATH");
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let major: u32 = v
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    assert!(
        major >= 24,
        "the hook needs Node 24 or later; PATH has {v:?}"
    );
}

/// Write `files` under a fresh folder, run `declared` there under the hook, and print its line.
fn run(files: &[(&str, &str)], declared: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    for (p, text) in files {
        let dest = tmp.path().join(p);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(dest, text).unwrap();
    }
    let rec = tmp.path().join("record");
    let out = node()
        .arg("--import")
        .arg(hook())
        .args(["--test", "--test-isolation=none"])
        .args(declared)
        .env("MAKIBA_JS_LOADS", &rec)
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the run failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    print(tmp.path(), &rec)
}

fn print(dir: &Path, rec: &Path) -> String {
    let out = node()
        .arg(hook())
        .arg("--print")
        .arg(rec)
        .args([HEAD, MSHA])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "--print failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn measured(paths: &[&str]) -> String {
    format!(
        "acceptance-check: js loads measured {HEAD} {MSHA} {} {}\n",
        digest(),
        paths.join(" ")
    )
}

fn not_measured(why: &str) -> String {
    format!("acceptance-check: js loads not measured {HEAD} {why}\n")
}

const HELPERS: &str = "module.exports = { ok: true };\n";
const OTHER: &str = "require('node:test')('other', () => {});\n";

#[test]
fn a_test_that_loads_nothing_else_names_only_itself() {
    let line = run(
        &[
            (
                "tests/a.test.js",
                "const test = require('node:test');\ntest('a', () => {});\n",
            ),
            ("tests/helpers.js", HELPERS),
            ("tests/other.test.js", OTHER),
        ],
        &["tests/a.test.js"],
    );
    assert_eq!(line, measured(&["tests/a.test.js"]));
}

#[test]
fn a_helper_loaded_through_a_string_built_import_is_named() {
    let line = run(
        &[
            (
                "tests/a.test.js",
                "const test = require('node:test');\ntest('a', async () => {\n  const n = ['help', 'ers.js'].join('');\n  await import('./' + n);\n});\n",
            ),
            ("tests/helpers.js", HELPERS),
            ("tests/other.test.js", OTHER),
        ],
        &["tests/a.test.js"],
    );
    assert_eq!(line, measured(&["tests/a.test.js", "tests/helpers.js"]));
}

#[test]
fn a_helper_loaded_through_require_from_an_esm_test_is_named() {
    let line = run(
        &[
            (
                "tests/a.test.mjs",
                "import test from 'node:test';\nimport { createRequire } from 'node:module';\nconst require = createRequire(import.meta.url);\ntest('a', () => { require('./helpers.js'); });\n",
            ),
            ("tests/helpers.js", HELPERS),
        ],
        &["tests/a.test.mjs"],
    );
    assert_eq!(line, measured(&["tests/a.test.mjs", "tests/helpers.js"]));
}

#[test]
fn a_helper_loaded_in_the_tests_own_exit_listener_is_named() {
    let line = run(
        &[
            (
                "tests/a.test.js",
                "const test = require('node:test');\ntest('a', () => {});\nprocess.on('exit', () => { require('./helpers.js'); });\n",
            ),
            ("tests/helpers.js", HELPERS),
        ],
        &["tests/a.test.js"],
    );
    assert_eq!(line, measured(&["tests/a.test.js", "tests/helpers.js"]));
}

#[test]
fn a_worker_thread_is_not_measured() {
    let line = run(
        &[(
            "tests/a.test.mjs",
            "import test from 'node:test';\nimport { Worker } from 'node:worker_threads';\ntest('a', async () => {\n  await new Promise((r) => new Worker('1', { eval: true }).on('exit', r));\n});\n",
        )],
        &["tests/a.test.mjs"],
    );
    assert_eq!(line, not_measured("worker"));
}

#[test]
fn a_child_process_is_not_measured() {
    let line = run(
        &[(
            "tests/a.test.mjs",
            "import test from 'node:test';\nimport { spawnSync } from 'node:child_process';\ntest('a', () => { spawnSync(process.execPath, ['-e', '0']); });\n",
        )],
        &["tests/a.test.mjs"],
    );
    assert_eq!(line, not_measured("child-process"));
}

#[test]
fn a_child_process_in_the_tests_own_exit_listener_is_not_measured() {
    let line = run(
        &[(
            "tests/a.test.js",
            "const test = require('node:test');\nconst cp = require('node:child_process');\ntest('a', () => {});\nprocess.on('exit', () => { cp.spawnSync(process.execPath, ['-e', '0']); });\n",
        )],
        &["tests/a.test.js"],
    );
    assert_eq!(line, not_measured("child-process"));
}

#[test]
fn the_test_runners_run_is_not_measured() {
    let line = run(
        &[(
            "tests/a.test.mjs",
            "import test, { run } from 'node:test';\ntest('a', () => { run({ files: [] }); });\n",
        )],
        &["tests/a.test.mjs"],
    );
    assert_eq!(line, not_measured("test-runner"));
}

#[test]
fn a_second_loader_hook_that_short_circuits_a_helper_is_not_measured() {
    let line = run(
        &[
            (
                "tests/a.test.mjs",
                "import test from 'node:test';\nimport { registerHooks } from 'node:module';\ntest('a', async () => {\n  registerHooks({ load(url, c, next) {\n    if (url.endsWith('helpers.js')) return { format: 'commonjs', source: 'module.exports = 1', shortCircuit: true };\n    return next(url, c);\n  } });\n  await import('./helpers.js');\n});\n",
            ),
            ("tests/helpers.js", HELPERS),
        ],
        &["tests/a.test.mjs"],
    );
    assert_eq!(line, not_measured("loader-hook"));
}

#[test]
fn no_record_is_not_measured() {
    let tmp = tempfile::tempdir().unwrap();
    let line = print(tmp.path(), &tmp.path().join("record"));
    assert_eq!(line, not_measured("no-record"));
}
