//! `makiba hook full-suite` (Issue 667, lines S-1 and S-2 of docs/design/lines.md): a worker's
//! `PreToolUse` hook on Bash that refuses the project's full suite, a `cargo test` or
//! `cargo nextest run` not narrowed to a target, unless makibad granted the run the full suite,
//! and while a suite already runs in the run's worktree.
//!
//! The grant is makibad's marker `<hooks path>/suite-grant/<task>` (`prepare::suite_markers`),
//! the task being the name of the run's git folder, as the test-commit hook reads its design
//! marker. A suite that runs is a `cargo` or `cargo-nextest` process whose working folder is in the
//! worktree (`daemon::suite::running`). Like the other Bash hooks it reads the command as text: a
//! spelling it does not read passes.

use super::Refusal;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The line held by asking first.
const ASK: crate::lines::Id = crate::lines::S_1;
/// The line held by one suite at a time.
const ONE: crate::lines::Id = crate::lines::S_2;

/// The options of `cargo test` and `cargo nextest run` that narrow a run to some targets.
const NARROW: &[&str] = &[
    "--lib",
    "--bin",
    "--bins",
    "--test",
    "--example",
    "--examples",
    "--bench",
    "--benches",
    "--doc",
];

/// The programs that run the command after them, each with its options that take a value.
const WRAPPERS: &[(&str, &[&str])] = &[
    (
        "env",
        &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
    ),
    ("exec", &["-a"]),
    ("command", &[]),
    ("builtin", &[]),
    ("nohup", &[]),
    ("nice", &["-n", "--adjustment"]),
    (
        "ionice",
        &["-c", "--class", "-n", "--classdata", "-p", "--pid"],
    ),
    ("time", &["-f", "--format", "-o", "--output"]),
    ("timeout", &["-s", "--signal", "-k", "--kill-after"]),
    (
        "stdbuf",
        &["-i", "-o", "-e", "--input", "--output", "--error"],
    ),
    ("setsid", &[]),
    (
        "sudo",
        &[
            "-u", "--user", "-g", "--group", "-h", "--host", "-C", "-D", "-p", "-r", "-t",
        ],
    ),
    ("doas", &["-u", "-C"]),
];

/// The options of `cargo` before its subcommand that take a value.
const CARGO_VALUE: &[&str] = &["-C", "--config", "--color", "-Z", "--explain"];

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            let mut c = name.chars();
            c.next()
                .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
                && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
        }
        None => false,
    }
}

/// Whether the words of one simple command run the full suite.
pub fn full_suite(words: &str) -> bool {
    // A word that starts with `#` starts a comment: the shell runs nothing of it.
    let mut w: Vec<&str> = words
        .split_whitespace()
        .take_while(|x| !x.starts_with('#'))
        .collect();
    if let Some(first) = w.first_mut() {
        *first = first.trim_start_matches(['(', '{']);
        if first.is_empty() {
            w.remove(0);
        }
    }
    let mut i = 0;
    // Leading assignments and wrappers, with their options.
    loop {
        while w.get(i).is_some_and(|x| assignment(x)) {
            i += 1;
        }
        let Some(word) = w.get(i) else {
            return false;
        };
        let Some((name, takes)) = WRAPPERS.iter().find(|(n, _)| *n == base(word)) else {
            break;
        };
        i += 1;
        while let Some(o) = w.get(i).filter(|o| o.starts_with('-')) {
            i += 1;
            if *o == "--" {
                break;
            }
            if takes.contains(o) {
                i += 1;
            }
        }
        if *name == "timeout" && w.get(i).is_some() {
            // The duration.
            i += 1;
        }
    }
    let program = base(w[i]);
    i += 1;
    let skip_options = |i: &mut usize, takes: &[&str]| {
        while let Some(o) = w
            .get(*i)
            .filter(|o| o.starts_with('-') || o.starts_with('+'))
        {
            *i += 1;
            if takes.contains(o) {
                *i += 1;
            }
        }
    };
    match program {
        "cargo" => {
            skip_options(&mut i, CARGO_VALUE);
            match w.get(i).copied() {
                Some("test" | "t") => i += 1,
                Some("nextest") => {
                    i += 1;
                    skip_options(&mut i, &[]);
                    if w.get(i).copied() != Some("run") {
                        return false;
                    }
                    i += 1;
                }
                _ => return false,
            }
        }
        "cargo-nextest" => {
            if w.get(i).copied() == Some("nextest") {
                i += 1;
            }
            skip_options(&mut i, &[]);
            if w.get(i).copied() != Some("run") {
                return false;
            }
            i += 1;
        }
        _ => return false,
    }
    // Cargo selects the union of the targets named: `--all-targets` or `--tests` beside a narrowing
    // option still runs every test target.
    let options: Vec<&str> = w[i..].iter().copied().take_while(|x| *x != "--").collect();
    let wide = options
        .iter()
        .any(|x| matches!(*x, "--all-targets" | "--tests"));
    let narrowed = options.iter().any(|x| {
        NARROW
            .iter()
            .any(|n| *x == *n || x.starts_with(&format!("{n}=")))
    });
    wide || !narrowed
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

/// The agent's folder: `CLAUDE_PROJECT_DIR`, else the payload's `cwd`, else the current folder.
fn folder(payload: &Value) -> PathBuf {
    if let Some(d) = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let cwd = super::field(payload, "/cwd");
    if !cwd.is_empty() {
        return PathBuf::from(cwd);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    let (segments, assigns) = super::shell::segments_and_assignments(&command);
    let suites: Vec<String> = segments
        .iter()
        .filter(|s| {
            let words = super::shell::expand(s, &assigns).replace(['"', '\'', '\\'], "");
            full_suite(&words)
        })
        .map(|s| s.trim().to_string())
        .collect();
    let Some(matched) = suites.first().cloned() else {
        return Ok(());
    };
    let dir = folder(payload);
    let cannot = |why: String| {
        Refusal::new(
            ASK,
            matched.clone(),
            format!(
                "this runs the full suite, and whether this run holds makibad's full-suite grant cannot be read ({why}); run it in your worktree, or narrow it to a target"
            ),
        )
    };
    let hooks = git(&dir, &["config", "--get", "core.hooksPath"]).map_err(&cannot)?;
    let common = git(
        &dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(&cannot)?;
    let top = git(&dir, &["rev-parse", "--show-toplevel"]).map_err(&cannot)?;
    let task = Path::new(&common)
        .file_name()
        .ok_or_else(|| cannot(format!("the git folder {common:?} has no name")))?
        .to_string_lossy()
        .into_owned();
    let marker = Path::new(&hooks)
        .join(crate::daemon::suite::SUITE_GRANT)
        .join(&task);
    let present = marker
        .try_exists()
        .map_err(|e| cannot(format!("the marker {}: {e}", marker.display())))?;
    if !present {
        return Err(Refusal::new(
            ASK,
            matched,
            format!(
                "task {task} does not hold makibad's full-suite grant; before the full suite call the tool suite with state ask and your task, and run it only on granted true (one run at a time), or narrow it to a target"
            ),
        ));
    }
    if suites.len() > 1 {
        return Err(Refusal::new(
            ONE,
            command.trim(),
            format!(
                "this command runs the full suite {} times; one full suite at a time: run it once",
                suites.len()
            ),
        )
        .at(matched));
    }
    if crate::daemon::suite::running(Path::new(&top)) {
        return Err(Refusal::new(
            ONE,
            matched,
            format!(
                "a cargo process already runs in {top}; one full suite at a time: wait until it has ended"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::full_suite;

    #[test]
    fn the_full_suite_is_read_through_wrappers_and_a_narrowed_run_is_not() {
        for full in [
            "cargo test",
            "cargo t",
            "/usr/bin/cargo +stable --locked test",
            "cargo -C . nextest run",
            "cargo nextest run --tests",
            "cargo test -- --test x",
            "RUST_LOG=1 timeout 600 cargo nextest run --locked",
            "env -u X cargo test",
            "cargo-nextest nextest run",
            "(cargo test",
            "nice -n 5 cargo test",
            "cargo nextest run -E test(x)",
            "cargo test --all-targets --lib",
            "cargo nextest run --lib --tests",
            "cargo test # --lib",
        ] {
            assert!(full_suite(full), "{full} is the full suite");
        }
        for not in [
            "cargo test --test=x",
            "cargo test --test x",
            "cargo nextest run --lib",
            "cargo test --doc",
            "cargo nextest list",
            "cargo build",
            "git commit -m cargo-test",
            "echo cargo test",
            "",
            "timeout",
        ] {
            assert!(!full_suite(not), "{not} is not the full suite");
        }
    }
}
