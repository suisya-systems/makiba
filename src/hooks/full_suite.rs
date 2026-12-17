//! `makiba hook full-suite` (Issue 667, lines S-1 and S-2 of docs/design/lines.md): a worker's
//! `PreToolUse` hook on Bash that refuses the project's full suite, a `cargo test` or
//! `cargo nextest run` not narrowed to a target, unless makibad granted the run the full suite,
//! and while a suite already runs in the run's worktree. Other languages' full suites are read too
//! (Issue 2276, `languages`): `go test ./...`, an npm, pnpm or yarn test script, Vitest, Jest,
//! pytest and tox, each passing when narrowed to some targets.
//!
//! The grant is makibad's marker `<hooks path>/suite-grant/<task>` (`prepare::suite_markers`),
//! the task being the name of the run's git folder, as the test-commit hook reads its design
//! marker. A suite that runs is a process of one of those suites whose working folder is in the
//! worktree (`daemon::suite::running`).
//!
//! It reads only the command's own words (Issue 1098, docs/design/text-hook-refusals.md section
//! 5.1): the simple commands as `hooks::words` cuts them, so the body of a heredoc, a quoted
//! message or pattern and the argument of `bash -c` are not read. A word the shell expands (a
//! `$NAME`, a substitution) may be any word but a narrowing option: the reader's expansion is a
//! guess, and a guess must not clear a command. A command the reader cannot cut is read as text,
//! as before. A spelling it does not read passes.

mod languages;

use super::Refusal;
use super::words::{self, Word};
use serde_json::Value;
use std::collections::HashMap;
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

/// How a word of a command is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Written out: the shell expands nothing in it.
    Lit,
    /// One word the shell expands (a `$NAME`, a substitution): it may be any word, but it never
    /// narrows the run.
    Exp,
    /// A quoted expansion of a name the command assigns more than once: one word whose value is
    /// a guess, so it may be any word, a widening option too, but it never narrows the run.
    Guess,
    /// An unquoted expansion of a name the command assigns more than once: which value it has is
    /// a guess, so it may be any run of words, but it never narrows the run.
    Any,
}

#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    v: &'a str,
    k: Kind,
}

impl Tok<'_> {
    fn lit(&self) -> Option<&str> {
        (self.k == Kind::Lit).then_some(self.v)
    }

    /// True when the word is `want`, or may be it.
    fn may_be(&self, want: &[&str]) -> bool {
        self.k != Kind::Lit || want.contains(&self.v)
    }
}

/// Whether the words of one simple command, given as text, run the full suite (the reading for
/// a command the word reader cannot cut).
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
    let toks: Vec<Tok> = w.iter().map(|v| Tok { v, k: Kind::Lit }).collect();
    suite(&toks)
}

/// Whether the words `w` of one simple command run the full suite.
fn suite(w: &[Tok]) -> bool {
    let mut i = 0;
    // Leading assignments and wrappers, with their options.
    loop {
        while w.get(i).and_then(Tok::lit).is_some_and(assignment) {
            i += 1;
        }
        let Some(word) = w.get(i) else {
            return false;
        };
        let Some(lit) = word.lit() else {
            // An expanded program word may also be a wrapper of the words after it.
            if suite(&w[i + 1..]) {
                return true;
            }
            break;
        };
        let Some((name, takes)) = WRAPPERS.iter().find(|(n, _)| *n == base(lit)) else {
            break;
        };
        i += 1;
        while let Some(o) = w.get(i).and_then(Tok::lit).filter(|o| o.starts_with('-')) {
            i += 1;
            if o == "--" {
                break;
            }
            if takes.contains(&o) {
                i += 1;
            }
        }
        if *name == "timeout" && w.get(i).is_some() {
            // The duration.
            i += 1;
        }
    }
    let program = w[i];
    i += 1;
    match program.k {
        Kind::Any => targets(&w[i..]),
        // Cargo's readers take an expanded program word as any word; another language's reader
        // only one whose value names its program, so that `$C"" --lib` with `C='cargo test'` is
        // read by cargo's alone.
        Kind::Exp | Kind::Guess => {
            cargo(w, i) || nextest(w, i) || languages::named(program.v, w, i)
        }
        Kind::Lit => match base(program.v) {
            "cargo" => cargo(w, i),
            "cargo-nextest" => nextest(w, i),
            _ => languages::named(program.v, w, i),
        },
    }
}

/// `i` past the options at `w[i..]` that are written out, and the values of those in `takes`.
fn skip_options(w: &[Tok], mut i: usize, takes: &[&str]) -> usize {
    while let Some(o) = w
        .get(i)
        .and_then(Tok::lit)
        .filter(|o| o.starts_with('-') || o.starts_with('+'))
    {
        i += 1;
        if takes.contains(&o) {
            i += 1;
        }
    }
    i
}

/// After the program word `cargo`, at `w[i..]`: whether it runs the full suite.
fn cargo(w: &[Tok], i: usize) -> bool {
    let i = skip_options(w, i, CARGO_VALUE);
    let Some(sub) = w.get(i) else {
        return false;
    };
    match sub.k {
        Kind::Any => targets(&w[i + 1..]),
        // `cargo $X` may be `cargo test`; the words after it are then its arguments.
        Kind::Exp | Kind::Guess => targets(&w[i + 1..]),
        Kind::Lit => match sub.v {
            "test" | "t" => targets(&w[i + 1..]),
            "nextest" => run(w, i + 1),
            _ => false,
        },
    }
}

/// After the program word `cargo-nextest`, at `w[i..]`: whether it runs the full suite.
fn nextest(w: &[Tok], i: usize) -> bool {
    let i = if w.get(i).is_some_and(|t| t.lit() == Some("nextest")) {
        i + 1
    } else {
        i
    };
    run(w, i)
}

/// After `nextest`, at `w[i..]`: whether `run` and its arguments run the full suite.
fn run(w: &[Tok], i: usize) -> bool {
    let i = skip_options(w, i, &[]);
    match w.get(i) {
        Some(t) if t.k == Kind::Any => targets(&w[i + 1..]),
        Some(t) if t.may_be(&["run"]) => targets(&w[i + 1..]),
        _ => false,
    }
}

/// Whether the arguments `w` of a test run leave it the full suite: no narrowing option written
/// out before the end of the options (`--`, or an expanded word, which may be `--`), or a
/// widening one.
fn targets(w: &[Tok]) -> bool {
    let end = w
        .iter()
        .position(|x| x.lit() == Some("--"))
        .unwrap_or(w.len());
    let written = w[..end].iter().take_while(|x| x.k == Kind::Lit).count();
    // Cargo selects the union of the targets named: `--all-targets` or `--tests` beside a narrowing
    // option still runs every test target. An expanded word widens by its value, a guessed one
    // may be either.
    let wide = w[..end].iter().any(|x| {
        matches!(x.k, Kind::Any | Kind::Guess) || matches!(x.v, "--all-targets" | "--tests")
    });
    let narrowed = w[..written].iter().any(|x| {
        NARROW
            .iter()
            .any(|n| x.v == *n || x.v.starts_with(&format!("{n}=")))
    });
    wide || !narrowed
}

pub(super) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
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
pub(super) fn folder(payload: &Value) -> PathBuf {
    if let Some(d) = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let cwd = super::field(payload, "/cwd");
    if !cwd.is_empty() {
        return PathBuf::from(cwd);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// The simple commands of `simple` (the command's own words) that run the full suite, each as
/// written. A command is read twice, with a word holding a quote taken as one word (Issue 1098)
/// and split at each expansion's own place (Issue 1144); it runs the full suite when either
/// reading finds it, so a guess in one reading does not clear what the other finds.
fn own_words(simple: &[Vec<Word>]) -> Vec<String> {
    let assigns = words::assignment_words(simple);
    let mut count: HashMap<String, usize> = HashMap::new();
    for name in words::assigned_names(&assigns) {
        *count.entry(name).or_default() += 1;
    }
    let pairs: Vec<String> = assigns
        .iter()
        .map(|w| w.value.clone())
        .filter(|v| !v.is_empty())
        .collect();
    let mut out = Vec::new();
    type Reading = fn(&Word, &[String], &HashMap<String, usize>) -> Vec<(Kind, String)>;
    let readings: [Reading; 2] = [word_tokens, tokens_at_place];
    for command in simple {
        let runs = readings.iter().any(|read| {
            let expanded: Vec<(Kind, String)> = command
                .iter()
                .flat_map(|w| read(w, &pairs, &count))
                .collect();
            let toks: Vec<Tok> = expanded.iter().map(|(k, v)| Tok { v, k: *k }).collect();
            suite(&toks)
        });
        if runs {
            out.push(
                command
                    .iter()
                    .map(|w| w.raw.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    out
}

/// The names a word's value expands (`$NAME`, `${NAME...}`).
fn expanded_names(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(at) = rest.find('$') {
        let after = rest[at + 1..].strip_prefix('{').unwrap_or(&rest[at + 1..]);
        let len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if len > 0 {
            out.push(&after[..len]);
        }
        rest = &after[len..];
    }
    out
}

/// The words of one written word `w` as this hook reads them, a word with a quote anywhere
/// taken as one word (the first reading, Issue 1098).
fn word_tokens(w: &Word, pairs: &[String], count: &HashMap<String, usize>) -> Vec<(Kind, String)> {
    // An assignment stays one: whatever its value, the shell does not split it, and it is not
    // the program.
    if !w.value.contains(['$', '`']) || words::is_assignment(w) {
        return vec![(Kind::Lit, w.value.clone())];
    }
    let unquoted = !w.raw.contains(['"', '\'']);
    let guessed = expanded_names(&w.value)
        .iter()
        .any(|n| count.get(*n).is_some_and(|c| *c > 1));
    if guessed && unquoted {
        return vec![(Kind::Any, w.value.clone())];
    }
    if w.raw.contains('\'') || guessed {
        // What a single quote keeps, or which value a name has, is not known: one word, which
        // may be a widening option.
        return vec![(Kind::Guess, w.value.clone())];
    }
    let value = super::shell::expand(&w.value, pairs);
    if unquoted && value != w.value {
        // The shell splits an unquoted expansion into words at blanks.
        return value
            .split_whitespace()
            .map(|v| (Kind::Exp, v.to_string()))
            .collect();
    }
    vec![(Kind::Exp, value)]
}

/// The words of one written word `w` split at each expansion's own place (the second reading,
/// Issue 1144): `$C""` splits though another part of the word is quoted, as the shell splits it.
fn tokens_at_place(
    w: &Word,
    pairs: &[String],
    count: &HashMap<String, usize>,
) -> Vec<(Kind, String)> {
    if !w.value.contains(['$', '`']) || words::is_assignment(w) {
        return vec![(Kind::Lit, w.value.clone())];
    }
    let split = words::unquoted_param(&w.raw);
    let guessed = expanded_names(&w.value)
        .iter()
        .any(|n| count.get(*n).is_some_and(|c| *c > 1));
    if guessed && split {
        return vec![(Kind::Any, w.value.clone())];
    }
    // What a single quote keeps, or which value a name has, is not known: the word, or each of
    // its fields, may be a widening option.
    let kind = if w.raw.contains('\'') || guessed {
        Kind::Guess
    } else {
        Kind::Exp
    };
    let value = super::shell::expand(&w.value, pairs);
    if split && value != w.value {
        // The whole value is split at blanks, also its quoted parts; each field keeps the word's
        // kind, which never narrows the run.
        return value
            .split_whitespace()
            .map(|v| (kind, v.to_string()))
            .collect();
    }
    if kind == Kind::Guess {
        return vec![(Kind::Guess, w.value.clone())];
    }
    vec![(Kind::Exp, value)]
}

/// The segments of `command` that run the full suite, read as text (heredoc bodies and quoted
/// text included), for a command the word reader cannot cut.
fn as_text(command: &str) -> Vec<String> {
    let (segments, assigns) = super::shell::segments_and_assignments(command);
    segments
        .iter()
        .filter(|s| {
            let words = super::shell::expand(s, &assigns).replace(['"', '\'', '\\'], "");
            full_suite(&words)
        })
        .map(|s| s.trim().to_string())
        .collect()
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    let dir = folder(payload);
    // The config a run reads is the one of the folder the command runs in: the payload's `cwd`,
    // which may be a package inside the project folder the grant is read from.
    let cwd = super::field(payload, "/cwd");
    let config = if cwd.is_empty() {
        dir.clone()
    } else {
        PathBuf::from(cwd)
    };
    languages::set_folder(&config, &command);
    let suites = match words::simple_commands(&command) {
        Ok(simple) => own_words(&simple),
        Err(words::Lost) => as_text(&command),
    };
    let Some(matched) = suites.first().cloned() else {
        return Ok(());
    };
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
                "a full suite already runs in {top}; one full suite at a time: wait until it has ended"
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

    #[test]
    fn a_split_word_with_a_single_quote_may_still_widen_the_run() {
        // The fields of a word that holds a single quote may be a widening option, split or not
        // (Issue 1144): bash runs `cargo test --lib --all-targets` here.
        for full in [
            "X=; cargo test --lib $X''$(printf %s --all-targets)",
            "D=x; cargo test --lib $D''$(printf %s --all-targets)",
            // A reading that leaves no field: `read` sets the name where this reader does not look.
            "X=; read -r X <<< --all-targets; cargo test --lib $X''",
            "X=' '; read -r X <<< --all-targets; cargo test --lib $X''",
            // The same with an expanded word as the program or the subcommand.
            "X=; read -r X <<< cargo; $X\"\" test",
            "X=' '; read -r X <<< cargo; $X\"\" test",
            "X=; read -r X <<< test; cargo $X\"\"",
            "X=' '; read -r X <<< test; cargo $X\"\"",
            // A substitution beside an escaped `$C` of a name assigned twice.
            "C=x; C=y; $(printf cargo\\ test\\ --target-dir=target/)\\$C",
            // An empty expansion before a wrapper's option.
            "X=; env $X -u MAKIBA_UNUSED cargo test",
        ] {
            let simple = super::words::simple_commands(full).expect("cut");
            assert!(!super::own_words(&simple).is_empty(), "{full} runs it");
        }
    }
}
