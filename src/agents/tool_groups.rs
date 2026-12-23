//! The tool groups a project's files show (Issue 1996): the `read_scope::TOOLS` entries split
//! into those every worker launch reopens and one group per ecosystem, and the recognition of the
//! groups from a repository's file paths. It names nothing else of the crate: the person's
//! `makiba setup` drafts with it and reaches neither the daemon nor the database.

use std::collections::BTreeMap;

/// The project setting that holds the folders under home its workers may read beside their own
/// places and the tool groups their worktree's files show. Written by makibad only (the door's
/// `setup apply`, and `project` with the groups it names, Issue 2324); `config get` reads it, no
/// `config` verb sets it.
pub const READS_KEY: &str = "read_paths";

/// The `TOOLS` entries every worker launch reopens, whatever its project: git's configuration and
/// the folders of the person's own programs.
pub const ALWAYS: &[&str] = &[
    ".gitconfig",
    ".config/git/config",
    ".config/git/ignore",
    ".config/git/attributes",
    ".local/bin",
    "bin",
];

/// Where macOS keeps what `pip install --user` installs with a framework build of Python, such as
/// Apple's (Issue 2744): a folder per version, as `.local/lib` holds one elsewhere (CPython's
/// `site.py`). Reopened as each version's `bin` and `lib` alone (`read_scope::MANAGERS`).
pub const MAC_PYTHON: &str = "Library/Python";

/// The entries of the group `python` on macOS (`macos`) or elsewhere.
pub const fn python(macos: bool) -> &'static [&'static str] {
    if macos {
        &[
            ".pyenv",
            ".cache/pip",
            ".cache/uv",
            ".local/share/uv",
            ".local/lib",
            MAC_PYTHON,
        ]
    } else {
        &[
            ".pyenv",
            ".cache/pip",
            ".cache/uv",
            ".local/share/uv",
            ".local/lib",
        ]
    }
}

/// The tool groups: each the `TOOLS` entries of one ecosystem on this system, reopened for a
/// project whose files show it (`recognise`). With `ALWAYS` they are exactly `TOOLS`.
pub const GROUPS: &[(&str, &[&str])] = &[
    (
        "rust",
        &[
            ".rustup",
            ".cargo/bin",
            ".cargo/registry",
            ".cargo/git",
            ".cargo/config.toml",
            ".cargo/config",
            ".cache/sccache",
        ],
    ),
    (
        "node",
        &[
            ".nvm",
            ".volta",
            ".local/share/fnm",
            ".npm",
            ".cache/node",
            ".cache/node-gyp",
            ".cache/typescript",
            ".cache/ms-playwright",
            ".cache/puppeteer",
        ],
    ),
    ("pnpm", &[".local/share/pnpm", ".cache/pnpm"]),
    ("yarn", &[".yarn/berry", ".yarn/bin", ".cache/yarn"]),
    ("bun", &[".bun/bin", ".bun/install"]),
    ("python", python(cfg!(target_os = "macos"))),
    ("go", &["go", "sdk", ".cache/go-build"]),
    ("deno", &[".cache/deno"]),
    ("pre-commit", &[".cache/pre-commit"]),
];

/// The entries of the group `name`, or `None` when no group has that name.
pub fn paths_of(name: &str) -> Option<&'static [&'static str]> {
    paths_on(name, cfg!(target_os = "macos"))
}

/// `paths_of`, on macOS (`macos`) or elsewhere.
pub fn paths_on(name: &str, macos: bool) -> Option<&'static [&'static str]> {
    if name == "python" {
        return Some(python(macos));
    }
    GROUPS.iter().find(|(g, _)| *g == name).map(|(_, p)| *p)
}

/// The hosts the packages of the group `name` usually come from (Issue 2745). None for a group
/// with no package host of its own (`pre-commit`, whose hooks come mostly from GitHub, never
/// listed).
pub fn package_hosts(name: &str) -> &'static [&'static str] {
    match name {
        "rust" => &["index.crates.io", "static.crates.io"],
        "node" | "pnpm" | "bun" => &["registry.npmjs.org"],
        "yarn" => &["registry.yarnpkg.com"],
        "python" => &["pypi.org", "files.pythonhosted.org"],
        "go" => &["proxy.golang.org", "sum.golang.org"],
        "deno" => &["jsr.io", "deno.land", "registry.npmjs.org"],
        _ => &[],
    }
}

/// The groups of `shown` for which the list `listed` holds no usual package host, neither by its
/// name nor by a `*.` entry over it, each with its hosts, in the order of [`GROUPS`]. `node` is
/// left out beside a package manager of its own, whose host is where the packages come from.
pub fn without_package_hosts(
    shown: &[&str],
    listed: &[String],
) -> Vec<(&'static str, &'static [&'static str])> {
    let manager = ["pnpm", "yarn", "bun"].iter().any(|g| shown.contains(g));
    let serves = |host: &str| {
        listed.iter().any(|l| match l.strip_prefix('*') {
            Some(domain) => host.ends_with(domain),
            None => l == host,
        })
    };
    GROUPS
        .iter()
        .map(|(g, _)| (*g, package_hosts(g)))
        .filter(|(g, _)| shown.contains(g) && !(manager && *g == "node"))
        .filter(|(_, hosts)| !hosts.is_empty() && !hosts.iter().any(|h| serves(h)))
        .collect()
}

/// A home-relative entry as a list spells it: `~/<entry>`.
pub fn spelled(entry: &str) -> String {
    format!("~/{entry}")
}

/// The most paths kept as the sources of one group.
const SOURCES: usize = 3;

/// The groups the repository-relative file paths `files` show, each with the paths that show it
/// (at most `SOURCES`). A path with a `node_modules` part is not read. A manifest is the sign:
/// `package.json` (node; pnpm, yarn and bun by their own files, only in a repository that has a
/// `package.json` somewhere, not necessarily in the same folder), `pyproject.toml`, `setup.py`,
/// `setup.cfg`, `Pipfile`, `uv.lock`, `requirements*.txt` or a `.py` file (python), `Cargo.toml`
/// (rust), `go.mod` (go), `deno.json(c)` (deno), `.pre-commit-config.yaml` (pre-commit). A
/// lockfile alone shows nothing. A `*.test.js`, `*.test.mjs` or `*.test.cjs` file directly in a
/// folder `tests` also shows node (Issue 2121), and node alone.
pub fn recognise(files: &[&str]) -> BTreeMap<&'static str, Vec<String>> {
    let mut found: BTreeMap<&'static str, Vec<String>> = Default::default();
    let mut package_json = false;
    for path in files {
        if path.split('/').any(|c| c == "node_modules") {
            continue;
        }
        let mut parts = path.rsplit('/');
        let name = parts.next().unwrap_or(path);
        let in_tests = parts.next() == Some("tests");
        package_json |= name == "package.json";
        let group = match name {
            "package.json" => "node",
            n if in_tests
                && [".test.js", ".test.mjs", ".test.cjs"]
                    .iter()
                    .any(|e| n.ends_with(e)) =>
            {
                "node"
            }
            "pnpm-lock.yaml" | "pnpm-workspace.yaml" => "pnpm",
            "yarn.lock" | ".yarnrc.yml" => "yarn",
            "bun.lock" | "bun.lockb" | "bunfig.toml" => "bun",
            "pyproject.toml" | "setup.py" | "setup.cfg" | "Pipfile" | "uv.lock" => "python",
            n if n.starts_with("requirements") && n.ends_with(".txt") => "python",
            n if n.ends_with(".py") => "python",
            "Cargo.toml" => "rust",
            "go.mod" => "go",
            "deno.json" | "deno.jsonc" => "deno",
            ".pre-commit-config.yaml" => "pre-commit",
            _ => continue,
        };
        let sources = found.entry(group).or_default();
        if sources.len() < SOURCES && !sources.iter().any(|s| s == path) {
            sources.push(path.to_string());
        }
    }
    if !package_json {
        for g in ["pnpm", "yarn", "bun"] {
            found.remove(g);
        }
    }
    found
}
