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
    /// Whether the command line names a `TOX_` variable, which may replace what tox's config says.
    static TOX_IN_LINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the command line names `HOME` or `XDG_CONFIG_HOME`, which move tox's user config.
    static USER_CONFIG_IN_LINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Sets the folder of the project whose config (`package.json`, the tox config) says where the
/// words after `--` go, and whether the command may run elsewhere: any command line that is not
/// plainly written out, a `cd`, `pushd` or `popd`, or an option that names a folder, a workspace
/// or a package.
pub(super) fn set_folder(dir: &Path, command: &str) {
    const CHANGING: &[&str] = &["cd", "pushd", "popd"];
    const MOVING: &[&str] = &[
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
        "--chdir",
    ];
    let option = |w: &str| MOVING.contains(&w.split_once('=').map_or(w, |(n, _)| n));
    // The positive rule: the command line is one simple command or a chain of `&&` of simple
    // commands with every word written out (no expansion, substitution, subshell, pipe, list
    // separator, redirection, glob or escape), and none of them runs a program that may run
    // another command line or change the folder. Any other line may run in another folder.
    const OTHER_LINES: &[&str] = &[
        "builtin", "command", "eval", "source", ".", "sh", "bash", "zsh", "dash", "ksh", "xargs",
        "find", "script", "setsid", "watch", "parallel", "su", "ssh",
    ];
    let written_out = written_out(command);
    let plain = |c: &Vec<words::Word>| {
        let program = c
            .iter()
            .find(|w| !words::is_assignment(w))
            .map(|w| w.value.as_str());
        let runs_others = program.is_some_and(|p| {
            CHANGING.contains(&p)
                || OTHER_LINES.contains(&p)
                || super::WRAPPERS.iter().any(|(n, _)| *n == p)
        });
        !runs_others && !c.iter().any(|w| option(&w.value))
    };
    let moved = match words::simple_commands(command) {
        Ok(simple) => !written_out || !simple.iter().all(plain),
        Err(words::Lost) => true,
    };
    // Any `TOX_` at a word's start: an assignment, `export`, `env`, `declare`, or a mere mention,
    // which costs a refusal and never a pass. It is looked for with the quotes taken out, as the
    // shell takes them out (`"TOX"_X=`, `TOX''_X=`); a backslash or `$` already makes the line not
    // written out, so moved.
    let unquoted = command.replace(['"', '\''], "");
    let tox_in_line = unquoted.match_indices("TOX_").any(|(at, _)| {
        unquoted[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
    });
    // `HOME` or `XDG_CONFIG_HOME` as a whole word, in any use, as `TOX_` above.
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let user_config_in_line = ["HOME", "XDG_CONFIG_HOME"].iter().any(|name| {
        unquoted.match_indices(name).any(|(at, _)| {
            unquoted[..at].chars().next_back().is_none_or(|c| !ident(c))
                && unquoted[at + name.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !ident(c))
        })
    });
    FOLDER.with(|f| *f.borrow_mut() = Some(dir.to_path_buf()));
    MOVED.with(|m| m.set(moved));
    TOX_IN_LINE.with(|t| t.set(tox_in_line));
    USER_CONFIG_IN_LINE.with(|t| t.set(user_config_in_line));
}

/// Whether tox's per-user config may set the defaults of its options (an override, another
/// config file): the command line names `HOME` or `XDG_CONFIG_HOME`, or a file is, or may be, at a
/// place tox reads it from. The places are a superset of platformdirs' user config folder on Linux
/// and macOS, `<folder>/tox/config.ini` under `$XDG_CONFIG_HOME`, `~/.config` and
/// `~/Library/Application Support`; an entry that cannot be judged absent counts, and so does an
/// unknown home. `TOX_USER_CONFIG_FILE` is a `TOX_` variable, read by `tox_env_set`. Read only
/// where a folder was set, as `moved()` is. The homes are the hook's own: a value the Bash tool's
/// shell sets from its profile is not seen, as for `TOX_` variables, nor a file the same command
/// line writes before tox runs.
fn tox_user_config() -> bool {
    let Some(dir) = folder() else {
        return false;
    };
    if USER_CONFIG_IN_LINE.with(|t| t.get()) {
        return true;
    }
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.to_string_lossy().trim().is_empty())
    else {
        return true;
    };
    let home = PathBuf::from(home);
    let mut places = vec![
        home.join(".config"),
        home.join("Library/Application Support"),
    ];
    if let Some(xdg) =
        std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.to_string_lossy().trim().is_empty())
    {
        places.push(dir.join(xdg));
    }
    places.iter().any(
        |p| match std::fs::symlink_metadata(p.join("tox").join("config.ini")) {
            Ok(_) => true,
            Err(e) => !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ),
        },
    )
}

/// Whether a `TOX_` variable may change what tox runs: one named in the command line, or one in
/// the hook's own environment, which the command inherits. Read only where a folder was set, as
/// `moved()` is.
fn tox_env_set() -> bool {
    folder().is_some()
        && (TOX_IN_LINE.with(|t| t.get())
            || std::env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("TOX_")))
}

/// Whether the words `before` tox's `--` hold an override, which may replace the commands of
/// the config: a word of short options that holds `x` anywhere (`-x…`, or `-rx…` where tox's
/// parser takes `-x` after the flag `-r`), or `--override` or a prefix of it from `--o` on (tox's
/// parser takes an abbreviated long option), with or without `=value`.
fn tox_overridden(before: &[Tok]) -> bool {
    before.iter().any(|t| {
        let name = t.v.split_once('=').map_or(t.v, |(n, _)| n);
        let short = t.v.strip_prefix('-').filter(|s| !s.starts_with('-'));
        short.is_some_and(|s| s.contains('x'))
            || (name.len() >= 3 && "--override".starts_with(name))
    })
}

/// Whether the shell text `s` is one simple command or a chain of `&&`, every word written out:
/// no expansion, substitution, subshell, pipe, list separator, redirection, glob, escape or
/// comment (a comment would swallow the words a package manager appends).
fn written_out(s: &str) -> bool {
    !s.replace("&&", " ").contains([
        '$', '`', '(', ')', '{', '}', ';', '|', '&', '<', '>', '\n', '\\', '*', '?', '[', ']', '~',
        '!', '#',
    ])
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
    // npm reads the nearest package.json of the folder or its parents.
    let Some(text) = dir
        .ancestors()
        .find_map(|d| std::fs::read_to_string(d.join("package.json")).ok())
    else {
        return Ok(Vec::new());
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Err(());
    };
    let Some(line) = json.pointer("/scripts/test") else {
        return Ok(Vec::new());
    };
    // npm runs `pretest` and `posttest` around `test`, without the forwarded words.
    // A hook may run any suite or another script, and none is read: one is the full suite.
    for hook in ["pretest", "posttest"] {
        if json.pointer(&format!("/scripts/{hook}")).is_some() {
            return Err(());
        }
    }
    let Some(line) = line.as_str() else {
        return Err(());
    };
    if !written_out(line) {
        return Err(());
    }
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
    // A script that is not read may run tests whatever words it is given, `--help` too.
    let Ok(own) = test_script_is_a_runner() else {
        return true;
    };
    if moved() {
        return true;
    }
    let mut all: Vec<Tok> = own.iter().map(|v| Tok { v, k: Kind::Lit }).collect();
    // The package manager drops the `--`: the script's runner never sees it.
    all.extend(args.iter().filter(|t| t.lit() != Some("--")));
    full_unless_narrowed(&all, Shape::Node, &[])
}

/// Whether the tox config the run reads leaves the words `after` the `--` narrowing: every
/// command of it that runs pytest, read as plain words, takes them and selects only test files
/// with them. Where no config is there tox runs nothing, so true. The config is the file `-c`
/// names (a folder holds the same files below), else the tox config of the folder: `tox.ini`,
/// `tox.toml`, a `setup.cfg` with a `[tox:tox]` section, a `pyproject.toml` that may hold tox's
/// table. A config with several environments is read whole; one command that cannot be read, or
/// a TOML table header outside the allowlist of `toml_tables_read`, is not narrowing.
fn tox_narrows(before: &[Tok], after: &[Tok]) -> bool {
    let Some(dir) = folder() else {
        return true;
    };
    // tox uses the last of repeated config options, and its other spellings are not read.
    let configs_named = before
        .iter()
        .filter(|t| matches!(t.lit(), Some("-c" | "--conf")))
        .count();
    let attached = before
        .iter()
        .any(|t| (t.v.starts_with("-c") && t.v.len() > 2) || t.v.starts_with("--conf="));
    if configs_named > 1 || attached {
        return false;
    }
    let named = before
        .iter()
        .position(|t| matches!(t.lit(), Some("-c" | "--conf")))
        .and_then(|p| before.get(p + 1))
        .and_then(Tok::lit)
        .map(|p| dir.join(p));
    let (files, dir): (Vec<PathBuf>, PathBuf) = match named {
        Some(p) if p.is_file() => (vec![p], dir),
        Some(p) => (Vec::new(), p),
        None => (Vec::new(), dir),
    };
    // Each config with the kind its file name gives it.
    let mut configs: Vec<(String, TomlKind)> = files
        .iter()
        .filter_map(|f| Some((std::fs::read_to_string(f).ok()?, toml_kind(f))))
        .collect();
    if files.is_empty() {
        // tox looks in the folder and then in its parents; the first folder with a config wins.
        for dir in dir.ancestors() {
            // tox reads tox.ini, and a setup.cfg with `[tox:tox]`, before pyproject.toml.
            let mut ini = false;
            for (name, section) in [
                ("tox.ini", ""),
                ("tox.toml", ""),
                ("setup.cfg", "[tox:tox]"),
                ("pyproject.toml", ""),
            ] {
                let path = dir.join(name);
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let kind = toml_kind(&path);
                let found = match kind {
                    // Beside a tox.ini or a setup.cfg of tox, which tox reads first, a
                    // pyproject.toml is read only where it names tox's table, as before.
                    TomlKind::PyProject if ini => text.contains("[tool.tox"),
                    // Alone, a pyproject.toml may name tox's table in a spelling not read: it is
                    // tox's config unless every header is a plain table of another tool and its
                    // root holds only plain keys other than `tool`. A mention of tox elsewhere
                    // (a dependency) sets no table of tox.
                    TomlKind::PyProject => toml_scan(&text).is_none_or(|s| {
                        !s.headers.iter().all(|h| not_tox_table(&h.0)) || !plain_root(&s)
                    }),
                    _ => text.contains(section),
                };
                if found {
                    ini |= matches!(name, "tox.ini" | "setup.cfg");
                    configs.push((text, kind));
                }
            }
            if !configs.is_empty() {
                break;
            }
        }
    }
    if configs.is_empty() {
        return true;
    }
    let forwarded: Vec<Tok> = after
        .iter()
        .filter(|t| t.lit() != Some("--"))
        .copied()
        .collect();
    configs.iter().all(|(c, kind)| match pytest_commands(c) {
        _ if !toml_tables_read(c, *kind) => false,
        Some(commands) => {
            !commands.is_empty() && commands.iter().all(|cmd| command_narrows(cmd, &forwarded))
        }
        None => false,
    })
}

/// How a tox config file is read for its table headers: by its name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TomlKind {
    /// Not TOML (tox.ini, setup.cfg, any name not ending in `.toml`): no header check.
    Ini,
    /// tox.toml, or another `.toml` file `-c` names.
    Tox,
    /// pyproject.toml.
    PyProject,
}

fn toml_kind(path: &Path) -> TomlKind {
    match path.file_name().and_then(|n| n.to_str()) {
        Some("pyproject.toml") => TomlKind::PyProject,
        Some(n) if n.ends_with(".toml") => TomlKind::Tox,
        _ => TomlKind::Ini,
    }
}

/// The table headers and the keys of a TOML text, as `toml_scan` finds them.
struct TomlScan {
    /// Each header as its name written between its brackets (blanks and quotes kept) and whether
    /// it is an array of tables (`[[...]]`).
    headers: Vec<(String, bool)>,
    /// Each key line: the index of the header it stands under (None before the first header),
    /// its key as written, and whether it is plain: a bare key (only `A-Za-z0-9_-`, so neither
    /// dotted, quoted nor escaped) whose value is not an inline table.
    keys: Vec<(Option<usize>, String, bool)>,
}

/// Whether `key` is a bare TOML key: only `A-Za-z0-9_-`, so neither dotted, quoted nor escaped.
fn bare_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The table headers and key lines of the TOML text `text`. A small lexer finds them: it carries
/// across lines whether it is inside a string (`"`, `'`, `"""`, `'''`) and the depth of brackets
/// outside strings and `#` comments; a line that starts outside both with `[` is a header, and
/// any other such line that is not blank or a comment is a key line. None where the text cannot
/// be placed: a one-line string open at its line's end, a bracket closed that was not open, a
/// string or bracket still open at the end, or a header line with more than a comment after its
/// closing bracket.
fn toml_scan(text: &str) -> Option<TomlScan> {
    #[derive(PartialEq)]
    enum S {
        Normal,
        Basic,
        Literal,
        MultiBasic,
        MultiLiteral,
    }
    let mut s = S::Normal;
    let mut depth: i64 = 0;
    let mut headers = Vec::new();
    let mut keys = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if s == S::Normal && depth == 0 && trimmed.starts_with('[') {
            let array = trimmed.starts_with("[[");
            let (open, close) = if array { ("[[", "]]") } else { ("[", "]") };
            let inner = &trimmed[open.len()..];
            let end = inner.find(close)?;
            let rest = inner[end + close.len()..].trim_start();
            if !(rest.is_empty() || rest.starts_with('#')) {
                return None;
            }
            headers.push((inner[..end].to_string(), array));
            continue;
        }
        if s == S::Normal && depth == 0 && !trimmed.is_empty() && !trimmed.starts_with('#') {
            // A key line; a line without `=` is no key this reader can place.
            let (key, plain) = match trimmed.split_once('=') {
                Some((k, v)) => (
                    k.trim(),
                    bare_key(k.trim()) && !v.trim_start().starts_with('{'),
                ),
                None => (trimmed, false),
            };
            keys.push((headers.len().checked_sub(1), key.to_string(), plain));
        }
        let b = line.as_bytes();
        let at = |i: usize, q: &[u8]| b[i..].starts_with(q);
        let mut i = 0;
        while i < b.len() {
            match s {
                S::Normal => match b[i] {
                    b'#' => break,
                    b'"' if at(i, b"\"\"\"") => {
                        s = S::MultiBasic;
                        i += 2;
                    }
                    b'\'' if at(i, b"'''") => {
                        s = S::MultiLiteral;
                        i += 2;
                    }
                    b'"' => s = S::Basic,
                    b'\'' => s = S::Literal,
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth < 0 {
                            return None;
                        }
                    }
                    _ => {}
                },
                S::Basic | S::MultiBasic if b[i] == b'\\' => i += 1,
                S::Basic if b[i] == b'"' => s = S::Normal,
                S::Literal if b[i] == b'\'' => s = S::Normal,
                S::MultiBasic if at(i, b"\"\"\"") => {
                    s = S::Normal;
                    i += 2;
                }
                S::MultiLiteral if at(i, b"'''") => {
                    s = S::Normal;
                    i += 2;
                }
                _ => {}
            }
            i += 1;
        }
        if matches!(s, S::Basic | S::Literal) {
            return None;
        }
    }
    (s == S::Normal && depth == 0).then_some(TomlScan { headers, keys })
}

/// Whether the key lines of a pyproject.toml before its first header are plain bare keys other
/// than `tool`: any other root line (`tool.tox... = `, `tool = { ... }`, a quoted or escaped key)
/// may set tox's table where no header names it.
fn plain_root(scan: &TomlScan) -> bool {
    scan.keys
        .iter()
        .filter(|(table, _, _)| table.is_none())
        .all(|(_, key, plain)| *plain && key != "tool")
}

/// Whether the header name `name` of a pyproject.toml is a plain table of something other than
/// tox: only bare-key characters, and a first part other than `tool`, or `tool.` with a second
/// part other than `tox`.
fn not_tox_table(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    let bare = parts.iter().all(|p| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    });
    bare && match parts.as_slice() {
        ["tool"] => false,
        ["tool", second, ..] => *second != "tox",
        _ => true,
    }
}

/// Whether the tables and keys of the config text `text` of kind `kind` leave it read: an
/// allowlist of exact spellings. tox.toml holds only `[env_run_base]`; a pyproject.toml holds
/// `[tool.tox]` or `[tool.tox.env_run_base]`, at least one of them, and otherwise only plain
/// tables of other tools. Every key of tox's tables (all of tox.toml) is plain, and a
/// pyproject.toml's root holds only plain keys other than `tool`: a dotted, quoted or escaped key,
/// or an inline table, may set commands this reader does not see.
fn toml_tables_read(text: &str, kind: TomlKind) -> bool {
    if kind == TomlKind::Ini {
        return true;
    }
    let Some(scan) = toml_scan(text) else {
        return false;
    };
    let headers = &scan.headers;
    let tox = |(name, array): &(String, bool)| {
        !*array && matches!(name.as_str(), "tool.tox" | "tool.tox.env_run_base")
    };
    match kind {
        TomlKind::Tox => {
            headers
                .iter()
                .all(|(name, array)| !*array && name == "env_run_base")
                && scan.keys.iter().all(|(_, _, plain)| *plain)
        }
        _ => {
            headers.iter().any(tox)
                && headers.iter().all(|h| tox(h) || not_tox_table(&h.0))
                && plain_root(&scan)
                && scan
                    .keys
                    .iter()
                    .filter(|(table, _, _)| table.is_some_and(|t| tox(&headers[t])))
                    .all(|(_, _, plain)| *plain)
        }
    }
}

/// One word of a command the tox config writes: a word as it is, or the place where tox puts the
/// words after `--`.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    Word(String),
    Posargs,
}

/// A command of an INI config (`pytest -q {posargs}`): only plain words and `{posargs}` (or
/// `{posargs:default}` without a blank) are read; a quote, an escape, a substitution, a shell
/// operator or another `{...}` makes the command unread (None).
fn read_ini_command(v: &str) -> Option<Vec<Item>> {
    let v = v.trim();
    // The closing quote of a `legacy_tox_ini` string in pyproject.toml.
    let v = match v.strip_suffix('"') {
        Some(s) if !s.contains('"') => s,
        _ => v,
    };
    if v.contains([
        '"', '\'', '\\', '$', '`', '#', ';', '|', '&', '>', '<', '(', ')',
    ]) {
        return None;
    }
    let mut out = Vec::new();
    for t in v.split_whitespace() {
        if t.starts_with("{posargs") && t.ends_with('}') && t.matches('{').count() == 1 {
            out.push(Item::Posargs);
        } else if t.contains(['{', '}']) {
            return None;
        } else {
            out.push(Item::Word(t.to_string()));
        }
    }
    Some(out)
}

/// The commands of a TOML array of arrays on a line (`[["pytest", { replace = "posargs" }]]`):
/// strings without a quote or escape inside and `{ replace = "posargs" }` are read; anything else
/// makes the line unread (None).
fn read_toml_lists(v: &str) -> Option<Vec<Vec<Item>>> {
    if v.contains(['\'', '\\']) || v.contains("default") || v.contains("extend") {
        return None;
    }
    let mut out = Vec::new();
    for seg in v.split('[').skip(1) {
        let inner = seg.split(']').next().unwrap_or("");
        if inner.trim().is_empty() {
            continue;
        }
        let mut cmd = Vec::new();
        for item in inner.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let squeezed: String = item.split_whitespace().collect();
            if squeezed == "{replace=\"posargs\"}" {
                cmd.push(Item::Posargs);
            } else if item.len() >= 2
                && item.starts_with('"')
                && item.ends_with('"')
                && !item[1..item.len() - 1].contains(['"', '{', '}'])
            {
                cmd.push(Item::Word(item[1..item.len() - 1].to_string()));
            } else {
                return None;
            }
        }
        out.push(cmd);
    }
    Some(out)
}

/// The commands of the config text `text` that run pytest, each as its words; None when a
/// command that mentions pytest cannot be read. The commands are the values of the keys that
/// start with `commands`, quoted or not (indented: `commands`, `commands_pre` or `commands_post`),
/// the key's own line and the indented lines after it. A comment, a `deps` entry or a command
/// that does not mention pytest is none. An indented
/// `commands` key inside another `commands` value is None: in INI it continues that value (a
/// command whose program is `commands`), in TOML it is a key, and neither reading may clear what
/// the other refuses.
fn pytest_commands(text: &str) -> Option<Vec<Vec<Item>>> {
    let text = text.replace("\\n", "\n");
    let mut in_commands = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(['#', ';']) {
            continue;
        }
        // A TOML key may be quoted (`"commands_pre" = ...`). Indented, only tox's own command
        // keys count, so that an INI continuation such as `commands-lib==1.0` under `deps` starts
        // no command value.
        let name = trimmed
            .split_once('=')
            .map(|(k, _)| k.trim().trim_matches(['"', '\'']));
        let indented = trimmed.len() != line.len();
        let key = name.is_some_and(|n| {
            if indented {
                matches!(n, "commands" | "commands_pre" | "commands_post")
            } else {
                n.starts_with("commands")
            }
        });
        let mut value = trimmed;
        if !indented || key {
            if key && in_commands && indented {
                return None;
            }
            in_commands = key;
            if in_commands {
                value = trimmed.split_once('=').map_or("", |(_, v)| v);
            }
        }
        let value = value.trim();
        // A line of only the brackets and commas of a TOML array holds no command.
        if !in_commands || value.chars().all(|c| matches!(c, '[' | ']' | ',' | ' ')) {
            continue;
        }
        let read = if value.starts_with('[') {
            read_toml_lists(value)
        } else {
            read_ini_command(value).map(|c| vec![c])
        };
        // A command that is not read, or is not one of the known forms of pytest, is not narrow.
        out.extend(read?);
    }
    Some(out)
}

/// Whether the command `cmd` of the config, with the words `forwarded` put where it takes them,
/// selects only some tests: it has a `{posargs}` after pytest, and all its words after pytest
/// together are read as the arguments of a run (so `pytest tests {posargs}` and `pytest --ignore
/// {posargs}` do not narrow).
fn command_narrows(cmd: &[Item], forwarded: &[Tok]) -> bool {
    // The known forms: `pytest ...`, `py.test ...` and `python -m pytest ...`.
    let word = |n: usize| match cmd.get(n) {
        Some(Item::Word(w)) => w.as_str(),
        _ => "",
    };
    let at = match (word(0), word(1), word(2)) {
        ("pytest" | "py.test", _, _) => 0,
        ("python" | "python3", "-m", "pytest") => 2,
        _ => return false,
    };
    let mut toks: Vec<Tok> = Vec::new();
    let mut takes = false;
    for item in &cmd[at + 1..] {
        match item {
            Item::Word(w) => toks.push(Tok { v: w, k: Kind::Lit }),
            Item::Posargs => {
                takes = true;
                toks.extend_from_slice(forwarded);
            }
        }
    }
    takes && selects(&toks, Shape::Python, &[]) == Some(true)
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
            // An override, a `TOX_` variable or the user config may replace the commands, with
            // or without a config.
            full_unless_narrowed(a, Shape::Python, &[])
                || moved()
                || tox_overridden(before)
                || tox_env_set()
                || tox_user_config()
                || !tox_narrows(before, a)
        }
    }
}
