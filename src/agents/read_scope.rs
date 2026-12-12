//! What a worker or the curator may read (Issue 1995). Their sandbox denies the home folder and
//! `/mnt` as a whole (`denyRead`) and reopens (`allowRead`) only the task's own places and the
//! build tools found under home; the hook `worker-boundary` holds the Read, Grep and Glob tools,
//! which run outside the sandbox, to the same lists.
//!
//! Claude Code 2.1.346 says `allowRead` "takes precedence over denyRead for matching paths"; its
//! reference says a specific `denyRead` entry stays blocked inside a broader `allowRead` folder.
//! No entry this module keeps is, holds or lies inside a `denyRead` entry other than the two broad
//! ones, so no other deny is reopened under either reading.
//!
//! Issue 1996: a worker's launch reopens not every `TOOLS` entry but `ALWAYS`, the `GROUPS` its
//! worktree's files show (`recognise`) and the project's kept list (`read_paths`, drafted at
//! `makiba setup`), each refused when it crosses a line (`crossing`). The curator keeps `tools`.
//!
//! Known limits:
//! - Other users' homes and a WSL automount root other than `/mnt` are not denied.
//! - A Claude Code without `allowRead` keeps the broad denies alone: its commands cannot read the
//!   worktree at all (it fails closed). `FLOOR` records the version the lists were read and probed
//!   on; nothing refuses a launch below it (Issue 1998 raises makiba's own floor).

use crate::hooks::worker_boundary::resolve;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The Claude Code version whose sandbox `allowRead` this module was written against (read in the
/// installed binary, probe P-1995).
pub const FLOOR: (u64, u64, u64) = (2, 1, 346);

/// The folder of the host's other file systems, denied as a whole (WSL mounts Windows drives
/// there, and `/mnt/wslg/distro` shows the whole distribution again).
pub const MOUNT_ROOT: &str = "/mnt";

/// The variable that names, for the hook, the settings file whose lists it applies.
pub const VAR: &str = "MAKIBA_READ_SCOPE";

/// Claude Code's shell snapshots, which every Bash command sources first (PATH).
pub const SHELL_SNAPSHOTS: &str = ".claude/shell-snapshots";

/// Build-tool places under home, reopened when present. Files that can hold a registry token
/// (`.cargo/credentials*`, `.npmrc`, `.yarnrc*`, `.bunfig.toml`, `.pypirc`, `.netrc`) are left out.
pub const TOOLS: &[&str] = &[
    ".rustup",
    ".cargo/bin",
    ".cargo/registry",
    ".cargo/git",
    ".cargo/config.toml",
    ".cargo/config",
    ".nvm",
    ".volta",
    ".local/share/fnm",
    ".bun/bin",
    ".bun/install",
    ".npm",
    ".local/share/pnpm",
    ".yarn/berry",
    ".cache/node",
    ".cache/node-gyp",
    ".cache/pnpm",
    ".cache/yarn",
    ".cache/typescript",
    ".cache/ms-playwright",
    ".cache/puppeteer",
    ".cache/deno",
    ".cache/pre-commit",
    ".cache/sccache",
    "go",
    "sdk",
    ".cache/go-build",
    ".local/lib",
    ".cache/pip",
    ".cache/uv",
    ".local/share/uv",
    ".pyenv",
    ".gitconfig",
    ".config/git/config",
    ".config/git/ignore",
    ".config/git/attributes",
    ".local/bin",
    "bin",
];

/// Why a Claude Code that printed `text` for `claude --version` is older than `FLOOR`, or cannot
/// be read; `None` at or above it.
pub fn floor_refusal(text: &str) -> Option<String> {
    let word = text.split_whitespace().next().unwrap_or("");
    let nums: Vec<u64> = word.split('.').map_while(|p| p.parse().ok()).collect();
    let (a, b, c) = FLOOR;
    match nums[..] {
        [x, y, z] if word.split('.').count() == 3 && (x, y, z) >= FLOOR => None,
        [_, _, _] if word.split('.').count() == 3 => Some(format!(
            "Claude Code {} is older than {a}.{b}.{c}, the first version whose sandbox was measured to reopen reads (allowRead)",
            text.trim()
        )),
        _ => Some(format!(
            "cannot read the Claude Code version from {:?}; {a}.{b}.{c} or newer is needed",
            text.trim()
        )),
    }
}

/// The home folder the lists are built on, absolute: `HOME`, or the account's own when that is
/// unset or empty (the password database's entry). The hook reads it the same way.
pub fn home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(account_home)?;
    std::path::absolute(home).ok()
}

/// The home folder of this process's account in the password database.
fn account_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed is a valid `passwd`; `getpwuid_r` writes only into `pwd` and `buf`, whose
    // length is passed, and `found` points at `pwd` or is null.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        );
        if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        let dir = CStr::from_ptr(pwd.pw_dir).to_bytes();
        (!dir.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(dir)))
    }
}

/// `spelling` as an absolute, resolved path: `~` and `~/x` in `home`, a relative spelling in
/// `base`, then links and `..` resolved.
pub fn expand(spelling: &str, home: &Path, base: &Path) -> PathBuf {
    let path = if spelling == "~" {
        home.to_path_buf()
    } else if let Some(rest) = spelling.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(spelling).is_absolute() {
        PathBuf::from(spelling)
    } else {
        base.join(spelling)
    };
    resolve(&path)
}

/// The build-tool places of `TOOLS` present under `home`, resolved. A link in `~/bin` or
/// `~/.local/bin` reopens nothing more (Issue 2025): a tool whose link points outside the `TOOLS`
/// entries reads nothing there until it is granted explicitly (Issue 1996).
pub fn tools(home: &Path) -> Vec<PathBuf> {
    let home = resolve(home);
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for t in TOOLS {
        if let Some(p) = present(&home, &spelled(t)) {
            add(p);
        }
    }
    out
}

/// The `TOOLS` entries every worker launch reopens, whatever its project (Issue 1996): git's
/// configuration and the folders of the person's own programs.
pub const ALWAYS: &[&str] = &[
    ".gitconfig",
    ".config/git/config",
    ".config/git/ignore",
    ".config/git/attributes",
    ".local/bin",
    "bin",
];

/// The tool groups (Issue 1996): each the `TOOLS` entries of one ecosystem, reopened for a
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
    ("yarn", &[".yarn/berry", ".cache/yarn"]),
    ("bun", &[".bun/bin", ".bun/install"]),
    (
        "python",
        &[
            ".pyenv",
            ".cache/pip",
            ".cache/uv",
            ".local/share/uv",
            ".local/lib",
        ],
    ),
    ("go", &["go", "sdk", ".cache/go-build"]),
    ("deno", &[".cache/deno"]),
    ("pre-commit", &[".cache/pre-commit"]),
];

/// The entries of the group `name`, or `None` when no group has that name.
pub fn paths_of(name: &str) -> Option<&'static [&'static str]> {
    GROUPS.iter().find(|(g, _)| *g == name).map(|(_, p)| *p)
}

/// A home-relative entry as a list spells it: `~/<entry>`.
pub fn spelled(entry: &str) -> String {
    format!("~/{entry}")
}

/// The most paths kept as the sources of one group.
const SOURCES: usize = 3;

/// The groups the repository-relative file paths `files` show (Issue 1996), each with the paths
/// that show it (at most `SOURCES`). A path with a `node_modules` part is not read. A manifest is
/// the sign: `package.json` (node; pnpm, yarn and bun by their own files, only in a repository
/// that has a `package.json` somewhere, not necessarily in the same folder),
/// `pyproject.toml`, `setup.py`, `setup.cfg`, `Pipfile`, `uv.lock`, `requirements*.txt` or a
/// `.py` file (python), `Cargo.toml` (rust), `go.mod` (go), `deno.json(c)` (deno),
/// `.pre-commit-config.yaml` (pre-commit). A lockfile alone shows nothing.
pub fn recognise(files: &[&str]) -> std::collections::BTreeMap<&'static str, Vec<String>> {
    let mut found: std::collections::BTreeMap<&'static str, Vec<String>> = Default::default();
    for path in files {
        if path.split('/').any(|c| c == "node_modules") {
            continue;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        let group = match name {
            "package.json" => "node",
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
    if !found.contains_key("node") {
        for g in ["pnpm", "yarn", "bun"] {
            found.remove(g);
        }
    }
    found
}

/// File names that can hold a credential (Issue 1996): no path that is or holds a part of this
/// name enters a read list.
const CREDENTIAL_NAMES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".bunfig.toml",
    ".git-credentials",
    ".pgpass",
];

/// The places under home no read list reaches beside `PRIVATE_PLACES` and the git credential
/// files (Issue 1996).
const MORE_PRIVATE: &[&str] = &["~/.gnupg", "~/.config/gh"];

/// Why `spelling` crosses a line no read list crosses (Issue 1996), or `None`: the path, with `~`
/// in `home` and its links resolved, is, lies inside or holds `/mnt`, a home place of
/// `PRIVATE_PLACES`, `~/.gnupg`, `~/.config/gh` or a git credential file; or a part of it (as
/// spelled or resolved) is a credential name (`CREDENTIAL_NAMES`, or one starting `.yarnrc` or
/// `credentials`). Home and `/` hold `~/.ssh`. A spelling that is not absolute nor `~/` crosses.
/// Every route that writes or applies a read list asks this.
pub fn crossing(spelling: &str, home: &Path) -> Option<String> {
    if spelling != "~" && !spelling.starts_with("~/") && !Path::new(spelling).is_absolute() {
        return Some(format!("{spelling} is neither absolute nor under ~/"));
    }
    let home = resolve(home);
    let raw = if spelling == "~" {
        home.clone()
    } else if let Some(rest) = spelling.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(spelling)
    };
    let real = resolve(&raw);
    // Below home, only the parts after it: the home folder's own name is the account's.
    let named = |p: &Path| {
        p.strip_prefix(&home)
            .unwrap_or(p)
            .components()
            .find_map(|c| {
                let n = c.as_os_str().to_string_lossy();
                (CREDENTIAL_NAMES.contains(&n.as_ref())
                    || n.starts_with(".yarnrc")
                    || n.starts_with("credentials"))
                .then(|| n.into_owned())
            })
    };
    if let Some(n) = named(&raw).or_else(|| named(&real)) {
        return Some(format!("{spelling}: {n} can hold a credential"));
    }
    let (_, files) = crate::daemon::prepare::credentials();
    let lines = crate::agents::PRIVATE_PLACES
        .iter()
        .copied()
        .chain(MORE_PRIVATE.iter().copied())
        .map(String::from)
        .chain(files.iter().map(|f| f.to_string_lossy().into_owned()));
    for line in lines {
        let place = expand(&line, &home, Path::new("/"));
        if real.starts_with(&place) || place.starts_with(&real) {
            return Some(format!(
                "{spelling} is, holds or lies inside {line}, which no read list reaches"
            ));
        }
    }
    None
}

/// `spelling` (`~/x` in `home`, or absolute), resolved, when something is there; `None` when
/// nothing is, or for any other spelling. Every reader of a tool place goes through it.
pub fn present(home: &Path, spelling: &str) -> Option<PathBuf> {
    let path = match spelling.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(spelling).is_absolute() => PathBuf::from(spelling),
        None => return None,
    };
    std::fs::symlink_metadata(&path).ok()?;
    Some(resolve(&path))
}

/// A worker launch's tool places (Issue 1996): `ALWAYS`, then the entries of each group of
/// `groups`, then the spellings of `listed` (the project's `read_paths`), each kept when present
/// under `home`. One that `crossing` refuses, or an unknown group, is left out with why.
pub fn reads(
    home: &Path,
    groups: &[&str],
    listed: &[String],
) -> (Vec<PathBuf>, Vec<(String, String)>) {
    let home = resolve(home);
    let mut spellings: Vec<String> = ALWAYS.iter().map(|e| spelled(e)).collect();
    let mut left = Vec::new();
    for g in groups {
        match paths_of(g) {
            Some(entries) => spellings.extend(entries.iter().map(|e| spelled(e))),
            None => left.push((g.to_string(), "no tool group has this name".to_string())),
        }
    }
    spellings.extend(listed.iter().cloned());
    let mut kept: Vec<PathBuf> = Vec::new();
    for s in spellings {
        if let Some(why) = crossing(&s, &home) {
            left.push((s, why));
            continue;
        }
        if let Some(p) = present(&home, &s)
            && !kept.contains(&p)
        {
            kept.push(p);
        }
    }
    (kept, left)
}

/// What `allowed` keeps and what it leaves out, each with the deny it would reopen.
#[derive(Debug, Default, PartialEq)]
pub struct Scope {
    pub kept: Vec<PathBuf>,
    pub left: Vec<(PathBuf, PathBuf)>,
}

/// The `allowRead` entries for the task's own places `own` and the build tools `tools`, given the
/// settings' `denyRead` entries `deny` as spelled there. An entry is left out when it is, holds or
/// lies inside a `denyRead` entry other than `home` and `mount_root`, when it holds `home` or
/// `mount_root` (it would undo the broad deny), and, for a tool, when it lies under `mount_root`
/// (the task's own places may: a person may keep workers there).
pub fn allowed(
    own: &[PathBuf],
    tools: &[PathBuf],
    deny: &[String],
    home: &Path,
    mount_root: &Path,
) -> Scope {
    let home = resolve(home);
    let mount = resolve(mount_root);
    let specific: Vec<PathBuf> = deny
        .iter()
        .map(|d| expand(d, &home, Path::new("/")))
        .filter(|d| *d != home && *d != mount)
        .collect();
    let mut scope = Scope::default();
    let entries = own
        .iter()
        .map(|p| (p, true))
        .chain(tools.iter().map(|p| (p, false)));
    for (entry, is_own) in entries {
        let entry = resolve(entry);
        let met = if home.starts_with(&entry) {
            Some(home.clone())
        } else if mount.starts_with(&entry) || (!is_own && entry.starts_with(&mount)) {
            Some(mount.clone())
        } else {
            specific
                .iter()
                .find(|d| entry.starts_with(d) || d.starts_with(&entry))
                .cloned()
        };
        match met {
            Some(d) => scope.left.push((entry, d)),
            None if !scope.kept.contains(&entry) => scope.kept.push(entry),
            None => {}
        }
    }
    scope
}

/// The lists of one settings file as the hook applies them, every entry expanded.
#[derive(Debug)]
pub struct Lists {
    allow: Vec<PathBuf>,
    /// `denyRead` entries other than the two broad ones.
    specific: Vec<PathBuf>,
    /// Every `denyRead` entry.
    deny: Vec<PathBuf>,
}

impl Lists {
    /// The `allowRead` and `denyRead` lists of `settings`, with `home` for `~`.
    pub fn of(settings: &Value, home: &Path) -> Lists {
        let home = resolve(home);
        let mount = resolve(Path::new(MOUNT_ROOT));
        let list = |key: &str| -> Vec<PathBuf> {
            settings
                .pointer(&format!("/sandbox/filesystem/{key}"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|s| expand(s, &home, Path::new("/")))
                .collect()
        };
        let deny = list("denyRead");
        let specific = deny
            .iter()
            .filter(|d| **d != home && **d != mount)
            .cloned()
            .collect();
        Lists {
            allow: list("allowRead"),
            specific,
            deny,
        }
    }

    /// Lists that close everything but `allow` (Issue 2011, the secretary's reads): `specific`
    /// are the places never read even inside `allow`, and the root `/` is the broad deny, so a
    /// path under no `allow` entry is never read.
    pub fn new(allow: Vec<PathBuf>, specific: Vec<PathBuf>) -> Lists {
        let mut deny = specific.clone();
        deny.push(PathBuf::from("/"));
        Lists {
            allow,
            specific,
            deny,
        }
    }

    /// Whether the file `path` (expanded) may be read: under an `allowRead` entry and under no
    /// specific `denyRead` entry, or under no `denyRead` entry at all.
    pub fn may_read(&self, path: &Path) -> bool {
        if self.denies_specifically(path) {
            return false;
        }
        self.allow.iter().any(|a| path.starts_with(a))
            || !self.deny.iter().any(|d| path.starts_with(d))
    }

    /// Whether `path` (expanded) lies under a `denyRead` entry other than the two broad ones.
    pub fn denies_specifically(&self, path: &Path) -> bool {
        self.specific.iter().any(|d| path.starts_with(d))
    }

    /// Whether a search of the tree at `root` (expanded) may run: `root` may be read and no
    /// `denyRead` entry lies at or below it.
    pub fn may_search(&self, root: &Path) -> bool {
        !self.deny.iter().any(|d| d.starts_with(root)) && self.may_read(root)
    }
}
