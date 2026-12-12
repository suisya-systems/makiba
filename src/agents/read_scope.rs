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
//! Known limits:
//! - Other users' homes and a WSL automount root other than `/mnt` are not denied.
//! - A Claude Code without `allowRead` keeps the broad denies alone: its commands cannot read the
//!   worktree at all (it fails closed). `FLOOR` records the version the lists were read and probed
//!   on; nothing refuses a launch below it (Issue 1998 raises makiba's own floor).
//! - A tool link never reopens a credential-named file beyond what `TOOLS` reopens by itself
//!   (Issue 2025); a credential-named file inside a present `TOOLS` entry (`.cargo/bin`, `.npm`,
//!   ...) is readable as before (Issue 1996).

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

/// Folders of tool links: the target of each link in them is reopened too.
const LINK_DIRS: [&str; 2] = [".local/bin", "bin"];

/// Folders too wide to reopen for one link's sake: the link's target file alone is.
const TOO_WIDE: [&str; 5] = ["", ".local", ".local/share", ".local/state", ".config"];

/// The most entries `holds_credential` reads in one folder's tree before it gives up (and answers
/// that the folder may hold one).
const WALK_BOUND: usize = 4096;

/// Whether the folder `rel` (relative to home) is one `TOOLS` reopens only in part: a proper
/// ancestor of a `TOOLS` entry that is not itself one (`.cargo`, `.bun`, ...).
fn partial(rel: &Path) -> bool {
    !rel.as_os_str().is_empty()
        && !TOOLS.iter().any(|t| Path::new(t) == rel)
        && TOOLS
            .iter()
            .any(|t| Path::new(t).starts_with(rel) && Path::new(t) != rel)
}

/// Whether a file name is one `TOOLS` leaves out because it can hold a registry token.
fn credential_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with("credentials")
        || name.starts_with(".yarnrc")
        || [".npmrc", ".bunfig.toml", ".pypirc", ".netrc"].contains(&name.as_ref())
}

/// Whether resolving `path` passes through a credential-named entry: the path is resolved part by
/// part as the kernel does, every part of it and of each link's target checked by name, at most
/// 40 links followed. Past 40 links, or at a part that cannot be read, it may: true. Where a
/// credential-named entry met really lives is pushed onto `found`.
fn resolves_through_credential(path: &Path, found: &mut Vec<PathBuf>) -> bool {
    use std::path::Component;
    let mut pending: Vec<PathBuf> = path
        .components()
        .rev()
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect();
    let mut at = PathBuf::from("/");
    let mut links = 0usize;
    while let Some(part) = pending.pop() {
        match part.components().next() {
            Some(Component::RootDir) => at = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::Normal(name)) => {
                let next = at.join(name);
                if credential_name(name) {
                    found.push(resolve(&next));
                    return true;
                }
                let Ok(meta) = std::fs::symlink_metadata(&next) else {
                    return true;
                };
                if !meta.file_type().is_symlink() {
                    at = next;
                    continue;
                }
                links += 1;
                let Ok(target) = std::fs::read_link(&next) else {
                    return true;
                };
                if links > 40 {
                    return true;
                }
                pending.extend(
                    target
                        .components()
                        .rev()
                        .map(|c| PathBuf::from(c.as_os_str())),
                );
            }
            _ => {}
        }
    }
    false
}

/// Whether the tree at `dir` holds a credential-named entry, links judged by their own name and
/// not followed. A folder that cannot be read, or a tree of more than `WALK_BOUND` entries, may
/// hold one: true.
fn holds_credential(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            return true;
        };
        for e in entries {
            let Ok(e) = e else {
                return true;
            };
            seen += 1;
            if seen > WALK_BOUND || credential_name(&e.file_name()) {
                return true;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => {}
                Err(_) => return true,
            }
        }
    }
    false
}

/// Where the credential places `TOOLS` leaves out really live, links resolved: each
/// credential-named entry directly in `home` (`.npmrc`, `.yarnrc*`, `.bunfig.toml`, `.pypirc`,
/// `.netrc`) or in `home/.cargo` (`credentials*`).
fn credential_places(home: &Path) -> Vec<PathBuf> {
    [home.to_path_buf(), home.join(".cargo")]
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|e| credential_name(&e.file_name()))
        .map(|e| resolve(&e.path()))
        .collect()
}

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

/// The build-tool places of `TOOLS` present under `home`, and the target of each link in
/// `LINK_DIRS` that lies under `home`, resolved: a folder alone, or nothing of it when it is one
/// `TOOLS` reopens only in part, may hold a credential-named file anywhere in its tree, or holds
/// where a credential file really lives; a file's folder, or the file alone when that folder is
/// too wide or is such a folder. A link that goes through a credential-named entry, or ends where
/// a credential file really lives, reopens nothing (Issue 2025).
pub fn tools(home: &Path) -> Vec<PathBuf> {
    let home = resolve(home);
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for t in TOOLS {
        let p = home.join(t);
        if std::fs::symlink_metadata(&p).is_ok() {
            add(resolve(&p));
        }
    }
    // First pass: the links, and where the credential files really live (the left-out places, the
    // credential-named entries a link goes through, and the ends of the links refused for it).
    let mut secrets = credential_places(&home);
    let mut links: Vec<PathBuf> = Vec::new();
    for d in LINK_DIRS {
        let Ok(entries) = std::fs::read_dir(home.join(d)) else {
            continue;
        };
        for e in entries.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            let target = resolve(&e.path());
            if !target.starts_with(&home) || !target.exists() {
                continue;
            }
            // A link whose resolution passes through a credential-named entry reopens nothing.
            if resolves_through_credential(&e.path(), &mut secrets) {
                secrets.push(target);
            } else {
                links.push(target);
            }
        }
    }
    // A place that is, holds or lies inside where a credential file really lives.
    let exposes = |p: &Path| secrets.iter().any(|s| s.starts_with(p) || p.starts_with(s));
    for target in links {
        // A link to a folder reopens that folder, never its siblings, and nothing when the
        // folder is one `TOOLS` reopens only in part or may hold a credential file.
        if target.is_dir() {
            let rel = target.strip_prefix(&home).unwrap_or(&target);
            if !partial(rel) && !holds_credential(&target) && !exposes(&target) {
                add(target);
            }
            continue;
        }
        if exposes(&target) {
            continue;
        }
        let Some(parent) = target.parent() else {
            continue;
        };
        let rel = parent.strip_prefix(&home).unwrap_or(parent);
        if TOO_WIDE.iter().any(|w| rel == Path::new(w))
            || partial(rel)
            || holds_credential(parent)
            || exposes(parent)
        {
            add(target.clone());
        } else {
            add(parent.to_path_buf());
        }
    }
    out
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
