//! The full suite of languages other than Rust (Issue 2276): `go test`, npm, pnpm and yarn test
//! scripts, Vitest and Jest (also through `npx`, `exec`, `dlx` and `node <entry point>`), pytest
//! and tox. Each reader takes the words after the program word and says whether they run the full
//! suite; a run narrowed to some targets is not.
//!
//! A word that is not written out may widen a run by its value, so a run with one among its
//! arguments is full. `--help`, `-h` and `--version` run nothing. Vitest, Jest, pytest and the test
//! scripts are narrowed only when every word that selects tests names a test file or test id with
//! no wildcard, and every option is one this reader lists: an option it does not know may take the
//! next word as its value or widen the run itself, so it costs an ask, never a pass.

use super::words;
use super::{Kind, Tok};
use crate::daemon::suite::{PACKAGE_MANAGER_VALUE, program_name};
use std::path::{Path, PathBuf};

/// The options of Vitest and Jest that take no value, so the word after them may narrow the run.
const NODE_FLAGS: &[&str] = &[
    "--run",
    "--watch",
    "--no-watch",
    "--silent",
    "--verbose",
    "--passWithNoTests",
    "--ci",
    "--ui",
];

/// The options of pytest that take no value.
const PY_FLAGS: &[&str] = &[
    "-q",
    "-qq",
    "-v",
    "-vv",
    "-x",
    "-s",
    "-l",
    "--lf",
    "--ff",
    "--nf",
    "--sw",
    "--last-failed",
    "--failed-first",
    "--new-first",
    "--stepwise",
    "--exitfirst",
    "--verbose",
    "--quiet",
    "--strict-markers",
    "--no-header",
    "--disable-warnings",
    "--showlocals",
    "--pdb",
    "--co",
    "--collect-only",
];

/// The options of Vitest and Jest that take a value and do not widen the run.
const NODE_VALUES: &[&str] = &[
    "-t",
    "--testNamePattern",
    "-c",
    "--config",
    "--project",
    "--reporter",
    "--shard",
    "-w",
    "--maxWorkers",
    "--outputFile",
    "--environment",
    "--pool",
    "--root",
    "--dir",
    "--testTimeout",
];

/// The options of pytest that take a value and do not widen the run. `-c`, `-o` and `-p` are left
/// out: a config file, an ini override or a plugin may add test paths.
const PY_VALUES: &[&str] = &[
    "-k",
    "-m",
    "-n",
    "-r",
    "-W",
    "--rootdir",
    "--maxfail",
    "--tb",
    "--junitxml",
    "--junit-xml",
    "--basetemp",
    "--deselect",
    "--ignore",
    "--ignore-glob",
    "--confcutdir",
    "--durations",
    "--log-level",
    "--import-mode",
    "--cov",
    "--cov-report",
    "--cov-config",
    "--dist",
    "--numprocesses",
    "--timeout",
];

/// The options of Jest whose value narrows the run when it names a test file.
const JEST_NARROW: &[&str] = &[
    "--testPathPattern",
    "--testPathPatterns",
    "--findRelatedTests",
];

/// The options of tox before its command or `--` that take a value.
const TOX_VALUE: &[&str] = &[
    "-e",
    "-c",
    "-m",
    "-f",
    "-x",
    "--override",
    "--root",
    "--workdir",
    "--installpkg",
    "--hashseed",
    "--result-json",
    "--discover",
];

/// The options of Node that take a value.
const NODE_VALUE: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
];

/// The source endings of a test file of Vitest or Jest.
const NODE_ENDINGS: &[&str] = &[".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts"];

/// How a test file or test id of a runner is written.
#[derive(Debug, Clone, Copy)]
enum Shape {
    /// Vitest, Jest and the scripts that run them: a source file.
    Node,
    /// pytest and tox's arguments to it: a `.py` file or a node id with `::`.
    Python,
}

impl Shape {
    fn flags(self) -> &'static [&'static str] {
        match self {
            Shape::Node => NODE_FLAGS,
            Shape::Python => PY_FLAGS,
        }
    }

    fn values(self) -> &'static [&'static str] {
        match self {
            Shape::Node => NODE_VALUES,
            Shape::Python => PY_VALUES,
        }
    }
}

/// The words of `w` from `i` on, none when `i` is past the end.
fn rest<'t, 'a>(w: &'t [Tok<'a>], i: usize) -> &'t [Tok<'a>] {
    w.get(i..).unwrap_or(&[])
}

/// `i` past the options written out at `w[i..]`, and the values of those in `takes`.
fn skip_options(w: &[Tok], mut i: usize, takes: &[&str]) -> usize {
    while let Some(o) = w.get(i).and_then(Tok::lit).filter(|o| o.starts_with('-')) {
        i += if takes.contains(&o) { 2 } else { 1 };
    }
    i
}

/// Whether the words ask for help or the version, so that nothing runs.
fn help(args: &[Tok]) -> bool {
    args.iter()
        .any(|t| matches!(t.lit(), Some("--help" | "-h" | "--version")))
}

/// Whether `v` names a test file or test id written as `shape` writes it, with no wildcard: a
/// pattern such as `.*`, `.` or a folder may match every test.
fn names_test(v: &str, shape: Shape) -> bool {
    if v.is_empty()
        || v.contains([
            '*', '?', '[', ']', '|', '^', '$', '+', '(', ')', '{', '}', '\\',
        ])
    {
        return false;
    }
    match shape {
        Shape::Node => {
            let base = v.rsplit('/').next().unwrap_or(v);
            NODE_ENDINGS
                .iter()
                .any(|e| base.len() > e.len() && base.ends_with(e))
        }
        Shape::Python => v.ends_with(".py") || v.contains("::"),
    }
}

/// Whether the written-out arguments `args` narrow the run: they select some tests (a word that
/// is not an option's value, or the value of an option of `narrowing`), and every one of those
/// selectors names a test. A selector that does not (`.`, a folder, a pattern) may widen the run
/// to every test, whatever the others name; so may an option this reader does not list, which
/// may also take the next word, a selector, as its value.
fn narrowed(args: &[Tok], shape: Shape, narrowing: &[&str]) -> bool {
    selects(args, shape, narrowing) == Some(true)
}

/// What the written-out arguments `args` select: none when a selector or an option may widen the
/// run, else whether they select some tests (each of them named).
fn selects(args: &[Tok], shape: Shape, narrowing: &[&str]) -> Option<bool> {
    let mut selected = false;
    let mut select = |value: &str| {
        selected = true;
        names_test(value, shape)
    };
    let mut i = 0;
    while let Some(t) = args.get(i) {
        let v = t.v;
        i += 1;
        if v == "--" {
            continue;
        }
        if v.starts_with('-') && v.len() > 1 {
            if let Some((name, value)) = v.split_once('=') {
                if narrowing.contains(&name) {
                    if !select(value) {
                        return None;
                    }
                } else if !shape.values().contains(&name) {
                    return None;
                }
                continue;
            }
            if narrowing.contains(&v) {
                if !select(args.get(i).map_or("", |x| x.v)) {
                    return None;
                }
                i += 1;
            } else if shape.values().contains(&v) {
                i += 1;
            } else if !shape.flags().contains(&v) {
                return None;
            }
            continue;
        }
        if !select(v) {
            return None;
        }
    }
    Some(selected)
}

/// Whether the arguments `args` of a runner leave it the full suite.
fn full_unless_narrowed(args: &[Tok], shape: Shape, narrowing: &[&str]) -> bool {
    if help(args) {
        return false;
    }
    if args.iter().any(|t| t.k != Kind::Lit) {
        return true;
    }
    !narrowed(args, shape, narrowing)
}

fn python_name(name: &str) -> bool {
    matches!(name, "python" | "python3" | "pypy3")
        || name
            .strip_prefix("python")
            .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// After the program word `name`, at `w[i..]`: whether a program of another language runs its
/// full suite. A program it does not know runs none.
pub(super) fn named(name: &str, w: &[Tok], i: usize) -> bool {
    match program_name(name) {
        "go" => go(w, i),
        "npm" => npm(w, i),
        "pnpm" => pnpm(w, i),
        "yarn" => yarn(w, i),
        "npx" => exec(w, i),
        "node" | "nodejs" => node(w, i),
        "vitest" => vitest(rest(w, i)),
        "jest" => full_unless_narrowed(rest(w, i), Shape::Node, JEST_NARROW),
        "pytest" | "py.test" => full_unless_narrowed(rest(w, i), Shape::Python, &[]),
        "tox" => tox(rest(w, i)),
        p if python_name(p) => python(w, i),
        _ => false,
    }
}

/// `go`: its command `test` runs the full suite on a package pattern that may hold every package
/// (`...`, `all`, `std`, `cmd`, or a word not written out); named packages, or none (the current
/// folder's), narrow it. `-run` and the like filter tests, as a cargo test name does: they do not
/// narrow.
fn go(w: &[Tok], i: usize) -> bool {
    let j = skip_options(w, i, &["-C"]);
    let Some(sub) = w.get(j) else {
        return false;
    };
    if sub.k == Kind::Lit && sub.v != "test" {
        return false;
    }
    let args = rest(w, j + 1);
    let end = args
        .iter()
        .position(|t| t.lit() == Some("-args"))
        .unwrap_or(args.len());
    let args = &args[..end];
    if help(args) {
        return false;
    }
    args.iter()
        .any(|t| t.k != Kind::Lit || matches!(t.v, "all" | "std" | "cmd") || t.v.contains("..."))
}

thread_local! {
    /// The folder whose config the readers below look at, set by the hook before it reads a
    /// command. None (the unit tests of the word reader) reads no config.
    static FOLDER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// Whether the command may run in another folder than that one.
    static MOVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Sets the folder of the project whose config (`package.json`, the tox config) says where the
/// words after `--` go, and whether the command may run elsewhere: it has a `cd`, `pushd` or
/// `popd`, or an option that names a folder, a workspace or a package.
pub(super) fn set_folder(dir: &Path, command: &str) {
    const MOVING: &[&str] = &[
        "cd",
        "pushd",
        "popd",
        "--prefix",
        "--cwd",
        "--dir",
        "-C",
        "-w",
        "--workspace",
        "--workspaces",
        "--filter",
        "-F",
        "--root",
        "--workdir",
    ];
    let spaced = command.replace(['(', ')', '{', '}', ';', '&', '|', '"', '\'', '\n'], " ");
    let moved = spaced
        .split_whitespace()
        .any(|w| MOVING.contains(&w.split_once('=').map_or(w, |(n, _)| n)));
    FOLDER.with(|f| *f.borrow_mut() = Some(dir.to_path_buf()));
    MOVED.with(|m| m.set(moved));
}

fn moved() -> bool {
    folder().is_some() && MOVED.with(|m| m.get())
}

fn folder() -> Option<PathBuf> {
    FOLDER.with(|f| f.borrow().clone())
}

/// Whether `package.json`'s `scripts.test` is one Vitest or Jest command, so that the arguments of
/// `npm test` reach it. Where no `package.json` is there, or it holds no test script, nothing
/// runs and the words narrow nothing that runs: true. A file that cannot be read as JSON, or a
/// script of several commands or of another program, is false.
fn test_script_is_a_runner() -> Result<Vec<String>, ()> {
    let Some(dir) = folder() else {
        return Ok(Vec::new());
    };
    let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else {
        return Ok(Vec::new());
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Err(());
    };
    let Some(line) = json.pointer("/scripts/test") else {
        return Ok(Vec::new());
    };
    // npm runs `pretest` and `posttest` around `test`, without the forwarded words.
    for hook in ["pretest", "posttest"] {
        if let Some(h) = json.pointer(&format!("/scripts/{hook}")) {
            // A hook that runs a runner, or another script, may run the suite: it is not
            // verified.
            let h = h.as_str().unwrap_or("vitest");
            if [
                "vitest", "jest", "npm", "yarn", "pnpm", "npx", "node", "run",
            ]
            .iter()
            .any(|n| h.contains(n))
            {
                return Err(());
            }
        }
    }
    let Some(line) = line.as_str() else {
        return Err(());
    };
    let Ok(commands) = words::simple_commands(line) else {
        return Err(());
    };
    let [command] = commands.as_slice() else {
        return Err(());
    };
    if command.iter().any(|w| w.value.contains(['$', '`'])) {
        return Err(());
    }
    let mut program = command.iter().filter(|w| !words::is_assignment(w));
    let mut name = program.next().map(|w| words::base(&w.value));
    if name.as_deref() == Some("npx") {
        name = program
            .by_ref()
            .find(|w| !w.value.starts_with('-'))
            .map(|w| words::base(&w.value));
    }
    let mut own: Vec<String> = program.map(|w| w.value.clone()).collect();
    if name.as_deref() == Some("vitest")
        && matches!(
            own.first().map(String::as_str),
            Some("run" | "watch" | "dev")
        )
    {
        own.remove(0);
    }
    if matches!(name.as_deref(), Some("vitest" | "jest")) {
        Ok(own)
    } else {
        Err(())
    }
}

/// A test script's arguments, which its runner (Vitest or Jest) reads after the words the script
/// itself holds, where the script is one command of it: both are read as one list, so that a
/// script ending in an option that takes a value takes the first forwarded word. A command that
/// changed folder first, or named one, reads another project's config than the one looked at: it
/// is the full suite.
fn script(args: &[Tok]) -> bool {
    let Ok(own) = test_script_is_a_runner() else {
        return !help(args);
    };
    if moved() {
        return !help(args);
    }
    let mut all: Vec<Tok> = own.iter().map(|v| Tok { v, k: Kind::Lit }).collect();
    // The package manager drops the `--`: the script's runner never sees it.
    all.extend(args.iter().filter(|t| t.lit() != Some("--")));
    full_unless_narrowed(&all, Shape::Node, &[])
}

/// Whether the tox config the run reads forwards `{posargs}` to its commands. Where no config is
/// there tox runs nothing, so true. The config is the file `-c` names (a folder holds the same
/// files below), else the tox config of the folder: `tox.ini`, `tox.toml`, a `setup.cfg` with a
/// `[tox:tox]` section, a `pyproject.toml` with a `[tool.tox` table. `posargs` is looked for as
/// text: any section of the config that names it counts.
fn tox_forwards_posargs(before: &[Tok]) -> bool {
    let Some(dir) = folder() else {
        return true;
    };
    let named = before
        .iter()
        .position(|t| t.lit() == Some("-c"))
        .and_then(|p| before.get(p + 1))
        .and_then(Tok::lit)
        .map(|p| dir.join(p));
    let (files, dir): (Vec<PathBuf>, PathBuf) = match named {
        Some(p) if p.is_file() => (vec![p], dir),
        Some(p) => (Vec::new(), p),
        None => (Vec::new(), dir),
    };
    let mut configs: Vec<String> = files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .collect();
    if files.is_empty() {
        for (name, section) in [
            ("tox.ini", ""),
            ("tox.toml", ""),
            ("setup.cfg", "[tox:tox]"),
            ("pyproject.toml", "[tool.tox"),
        ] {
            if let Ok(text) = std::fs::read_to_string(dir.join(name))
                && text.contains(section)
            {
                configs.push(text);
            }
        }
    }
    configs.is_empty() || configs.iter().all(|c| config_forwards_posargs(c))
}

/// Whether the words a config line writes after pytest (not the posargs) are options this reader
/// knows and select no test, or only test files: `pytest tests {posargs}` runs `tests` whatever is
/// forwarded.
fn fixed_words_narrow(line: &str) -> bool {
    let tokens: Vec<&str> = if line.contains('"') {
        line.split('"').skip(1).step_by(2).collect()
    } else {
        line.split_whitespace().collect()
    };
    let Some(at) = tokens
        .iter()
        .position(|t| matches!(*t, "pytest" | "py.test"))
    else {
        return true;
    };
    let toks: Vec<Tok> = tokens[at + 1..]
        .iter()
        .filter(|t| !t.is_empty() && !t.contains("posargs") && !t.contains(['{', '}', '[', ']']))
        .map(|v| Tok { v, k: Kind::Lit })
        .collect();
    selects(&toks, Shape::Python, &[]).is_some()
}

/// Whether the config text `text` forwards `posargs` to the commands that run pytest: some
/// command line holds it, and none that mentions pytest lacks it (a command that runs the suite
/// beside one that takes the words would run every test). The commands are the lines under a key
/// that starts with `commands` (its own line and the indented lines after it, or a TOML array's);
/// a `deps` entry or a comment is none. A config with several environments or commands is
/// read whole, so one that cannot be shown to narrow every run of pytest is read as not narrowing.
fn config_forwards_posargs(text: &str) -> bool {
    let text = text.replace("\\n", "\n");
    let mut commands = false;
    let mut forwards = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(['#', ';']) {
            continue;
        }
        if trimmed.len() == line.len() {
            commands = line.starts_with("commands") && line.contains('=');
        }
        if !commands {
            continue;
        }
        // Each run of pytest on the line takes the words: a line may hold several commands.
        let takes = ["{posargs", "\"posargs\"", "'posargs'"]
            .iter()
            .map(|p| line.matches(p).count())
            .sum::<usize>();
        let runs = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .filter(|t| matches!(*t, "pytest" | "py.test"))
            .count();
        forwards |= takes > 0;
        if runs > takes || !fixed_words_narrow(line) {
            return false;
        }
    }
    forwards
}

/// After `run` (or its other names), at `w[j..]`: whether it runs the test script.
fn run_test(w: &[Tok], j: usize) -> bool {
    let k = skip_options(w, j, &[]);
    match w.get(k) {
        Some(t) if t.k != Kind::Lit || t.v == "test" => script(rest(w, k + 1)),
        _ => false,
    }
}

/// After `npx`, `exec` or `dlx`, at `w[j..]`: the command it runs, read again.
fn exec(w: &[Tok], j: usize) -> bool {
    let mut k = j;
    while let Some(o) = w.get(k).and_then(Tok::lit).filter(|o| o.starts_with('-')) {
        k += 1;
        match o {
            // A call string is not the command's own words.
            "-c" | "--call" => return false,
            "-p" | "--package" => k += 1,
            "--" => break,
            _ => {}
        }
    }
    super::suite(rest(w, k))
}

fn npm(w: &[Tok], i: usize) -> bool {
    let j = skip_options(w, i, PACKAGE_MANAGER_VALUE);
    let Some(sub) = w.get(j) else {
        return false;
    };
    if sub.k != Kind::Lit {
        return script(rest(w, j + 1));
    }
    match sub.v {
        "test" | "t" | "tst" => script(rest(w, j + 1)),
        "run" | "run-script" | "rum" | "urn" => run_test(w, j + 1),
        "exec" | "x" => exec(w, j + 1),
        _ => false,
    }
}

fn pnpm(w: &[Tok], i: usize) -> bool {
    let j = skip_options(w, i, PACKAGE_MANAGER_VALUE);
    let Some(sub) = w.get(j) else {
        return false;
    };
    if sub.k != Kind::Lit {
        return script(rest(w, j + 1));
    }
    match sub.v {
        "test" | "t" => script(rest(w, j + 1)),
        "run" | "run-script" => run_test(w, j + 1),
        "exec" | "dlx" => exec(w, j + 1),
        // `pnpm <bin>` runs a package's program.
        _ => super::suite(rest(w, j)),
    }
}

fn yarn(w: &[Tok], i: usize) -> bool {
    let j = skip_options(w, i, PACKAGE_MANAGER_VALUE);
    let Some(sub) = w.get(j) else {
        return false;
    };
    if sub.k != Kind::Lit {
        return script(rest(w, j + 1));
    }
    match sub.v {
        "test" => script(rest(w, j + 1)),
        "run" => run_test(w, j + 1),
        "exec" | "dlx" => exec(w, j + 1),
        // `yarn <bin>` runs a package's program.
        _ => super::suite(rest(w, j)),
    }
}

/// `node`: the script word after its options is the program (`node .../vitest.mjs run`).
fn node(w: &[Tok], i: usize) -> bool {
    let mut k = i;
    while let Some(o) = w.get(k).and_then(Tok::lit).filter(|o| o.starts_with('-')) {
        k += 1;
        match o {
            // Code given on the command line is not read.
            "-e" | "--eval" | "-p" | "--print" | "-c" | "--check" => return false,
            o if NODE_VALUE.contains(&o) => k += 1,
            _ => {}
        }
    }
    match w.get(k).and_then(Tok::lit) {
        Some(script) => named(script, w, k + 1),
        None => false,
    }
}

/// `python`: `-m pytest` or `-m tox`, or a script word that is one of the programs here.
fn python(w: &[Tok], i: usize) -> bool {
    let mut k = i;
    while let Some(o) = w.get(k).and_then(Tok::lit).filter(|o| o.starts_with('-')) {
        k += 1;
        match o {
            "-m" => {
                return match w.get(k).and_then(Tok::lit) {
                    Some("pytest") => full_unless_narrowed(rest(w, k + 1), Shape::Python, &[]),
                    Some("tox") => tox(rest(w, k + 1)),
                    _ => false,
                };
            }
            "-c" => return false,
            "-X" | "-W" => k += 1,
            _ => {}
        }
    }
    match w.get(k).and_then(Tok::lit) {
        Some(script) => named(script, w, k + 1),
        None => false,
    }
}

/// Vitest: a first word `run`, `watch` or `dev` is its mode; `list`, `init`, `bench` and
/// `typecheck` run no tests.
fn vitest(args: &[Tok]) -> bool {
    let args = match args.first().and_then(Tok::lit) {
        Some("run" | "watch" | "dev") => &args[1..],
        Some("list" | "init" | "bench" | "typecheck") => return false,
        _ => args,
    };
    full_unless_narrowed(args, Shape::Node, &[])
}

/// tox: every environment's suite, unless the words after `--` (pytest's arguments) narrow it.
/// Its listing and configuring commands run nothing; `exec` runs the command after `--`.
fn tox(args: &[Tok]) -> bool {
    let end = args.iter().position(|t| t.lit() == Some("--"));
    let before = &args[..end.unwrap_or(args.len())];
    let after = end.map(|e| &args[e + 1..]);
    if help(before)
        || before.iter().any(|t| {
            matches!(
                t.lit(),
                Some("-l" | "--listenvs" | "-a" | "--listenvs-all" | "--showconfig")
            )
        })
    {
        return false;
    }
    if before.iter().any(|t| t.k != Kind::Lit) {
        return true;
    }
    let k = skip_options(before, 0, TOX_VALUE);
    match before.get(k).map(|t| t.v) {
        Some(
            "list" | "l" | "config" | "c" | "quickstart" | "q" | "devenv" | "d" | "depends" | "de",
        ) => return false,
        Some("exec" | "e") => return after.is_some_and(super::suite),
        _ => {}
    }
    match after {
        None => true,
        Some(a) => {
            full_unless_narrowed(a, Shape::Python, &[]) || moved() || !tox_forwards_posargs(before)
        }
    }
}
