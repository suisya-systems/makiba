//! What a worker or the curator may read (Issue 1995). Their sandbox denies the home folder and
//! `/mnt` as a whole (`denyRead`) and reopens (`allowRead`) only the task's own places and the
//! build tools found under home; the hook `worker-boundary` holds the Read, Grep and Glob tools,
//! which run outside the sandbox, to the same lists. The secretary's sandbox is narrowed the same
//! way (Issue 2032, `Prepare::secretary_read_scope`), its file tools held by
//! `secretary-boundary` instead.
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
/// entries reads nothing there until it is granted explicitly (Issue 1996). Each place is narrowed
/// around the credential places inside it (`narrow`, Issue 2044); what is left out is printed.
pub fn tools(home: &Path) -> Vec<PathBuf> {
    let home = resolve(home);
    let mut out: Vec<PathBuf> = Vec::new();
    let mut left: Vec<(PathBuf, String)> = Vec::new();
    for t in TOOLS {
        let s = spelled(t);
        // Before the split, as `reads` does: a place that resolves to home, or that holds or lies
        // in a place no read list reaches, is left out whole, or its pieces would reopen what
        // `allowed` refuses as a whole (diff review round 10).
        if let Some(why) = crossing(&s, &home) {
            left.push((PathBuf::from(s), why));
            continue;
        }
        if let Some(p) = present(&home, &s)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    let (kept, narrowed) = narrow(&out, WALK_CAP);
    left.extend(narrowed);
    for (p, why) in &left {
        eprintln!("makibad: read scope: {} left out: {why}", p.display());
    }
    dedup(kept)
}

/// `paths` without repeats, in their order.
fn dedup(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

// Issue 1996: the tool groups and their recognition, in a module of their own that the person's
// `makiba setup` reaches without the daemon.
pub use super::tool_groups::{ALWAYS, GROUPS, READS_KEY, paths_of, recognise, spelled};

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

/// Whether a file or folder named `name` can hold a credential (Issues 1996, 2044): a name of
/// `CREDENTIAL_NAMES`, or one starting `.yarnrc` or `credentials`. The one matcher of these names:
/// `crossing` refuses a spelling with such a part, and `narrow` closes such an entry inside a
/// tool place.
pub fn credential_named(name: &str) -> bool {
    CREDENTIAL_NAMES.contains(&name)
        || name.starts_with(".yarnrc")
        || name.starts_with("credentials")
}

/// Extensions of source code: a file named `credentials` with one of them is a library's code (a
/// crate's `credentials.rs`), not a store, and narrows no tool place (Issue 2044).
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "mjs", "cjs", "ts", "mts", "cts", "go", "rb", "java", "kt", "c", "h", "cc",
    "cpp", "hpp", "cs", "swift", "php",
];

/// Whether `name` starts `credentials` and ends in a source extension (Issue 2044).
fn stray_source(name: &str) -> bool {
    name.starts_with("credentials")
        && Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e))
}

/// The most entries `narrow` reads in one tool place (Issue 2044): about six times the largest
/// place measured (a `.rustup` of 107,118 entries). A place past it leaves every tool place of the
/// launch out.
pub const WALK_CAP: usize = 1_000_000;

/// Why `credential_hits` could not read a tool place whole.
enum Unfinished {
    /// A folder that cannot be entered at all: neither can the agent, which runs as the same user,
    /// so nothing inside it is reachable, by name or otherwise. The place alone is left out.
    Unreadable(String),
    /// What the walk did not read may be reachable to the agent, with credential links into other
    /// places: more than the cap was seen (diff review round 4), or a folder can be entered but
    /// not listed whole, or a listed entry's type cannot be read (round 6). Every place of the
    /// launch is left out: a check that cannot finish fails to the stop side.
    Unestablished(String),
}

/// Whether this process may enter the folder `dir` (search permission), whether or not it may
/// list it.
fn enterable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call; `access` only reads it.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// The characters the sandbox reads as a pattern in a path of its lists, which `allowed` and the
/// hook compare literally.
const PATTERN: [char; 4] = ['*', '?', '[', ']'];

fn patterned(p: &Path) -> bool {
    p.to_string_lossy().contains(PATTERN)
}

/// The credential places inside the tool place `entry` (resolved), each by its real path, added
/// to `hits` (Issue 2044): an entry named as a credential (`credential_named`; a regular file not
/// a `stray_source`), and a link so named, whatever its extension, with the place it really leads
/// to, wherever that lies.
/// A credential-named folder is still read, and so is a folder a credential link leads to, for
/// the links inside them: each of them, whatever its name, is a credential link too (as
/// `review::credential_entries` reads such a folder). Other links are not followed; a folder
/// already read as a credential is not read again, so links in a loop end. `Err(Unreadable)` when
/// a folder cannot be entered (after the rest has been read); `Err(Unestablished)` at once when a
/// folder can be entered but not listed whole, an entry's type cannot be read, or more than `cap`
/// entries are seen. A place that is no folder is not read.
fn credential_hits(entry: &Path, cap: usize, hits: &mut Vec<PathBuf>) -> Result<(), Unfinished> {
    let meta = std::fs::symlink_metadata(entry)
        .map_err(|e| Unfinished::Unreadable(format!("{} cannot be read: {e}", entry.display())))?;
    if !meta.is_dir() {
        return Ok(());
    }
    let mut seen = 0usize;
    // The folders read as a credential, by their real paths.
    let mut read_as_credential: std::collections::HashSet<PathBuf> = Default::default();
    // The first folder that could not be entered. The walk goes on past it (diff review round 5),
    // so the credential links in the readable folders beside it are still found.
    let mut unreadable: Option<String> = None;
    // Each folder to read, and whether it lies inside a credential-named folder.
    let mut folders = vec![(entry.to_path_buf(), false)];
    while let Some((dir, inside)) = folders.pop() {
        let items = match std::fs::read_dir(&dir) {
            Ok(items) => items,
            // A folder that can be entered but not listed may hold links reachable by name.
            Err(e) if enterable(&dir) => {
                return Err(Unfinished::Unestablished(format!(
                    "{} can be entered but not listed: {e}",
                    dir.display()
                )));
            }
            Err(e) => {
                unreadable.get_or_insert(format!("{} cannot be entered: {e}", dir.display()));
                continue;
            }
        };
        for item in items {
            let item = match item {
                Ok(item) => item,
                Err(e) => {
                    return Err(Unfinished::Unestablished(format!(
                        "{} cannot be listed whole: {e}",
                        dir.display()
                    )));
                }
            };
            seen += 1;
            if seen > cap {
                return Err(Unfinished::Unestablished(format!(
                    "{} holds more than {cap} entries, the most read for credential-named files",
                    entry.display()
                )));
            }
            let path = item.path();
            let kind = match item.file_type() {
                Ok(kind) => kind,
                Err(e) => {
                    return Err(Unfinished::Unestablished(format!(
                        "the type of {} cannot be read: {e}",
                        path.display()
                    )));
                }
            };
            let name = item.file_name();
            let name = name.to_string_lossy();
            let named = credential_named(&name);
            if kind.is_symlink() {
                // No source exception: a link's target may be a folder or a store, whatever the
                // link's name says. Inside a credential-named folder every link is a credential,
                // as `review::credential_entries` reads it (Issue 2044, diff review round 2).
                if named || inside {
                    if let Ok(real) = std::fs::canonicalize(&path) {
                        // A folder it leads to is read as a credential folder (diff review
                        // round 3), once.
                        if real.is_dir() && read_as_credential.insert(real.clone()) {
                            folders.push((real.clone(), true));
                        }
                        hits.push(real);
                    }
                    hits.push(path);
                }
            } else if kind.is_dir() {
                if named && !inside {
                    hits.push(path.clone());
                }
                let credential = inside || named;
                // A folder read as a credential already (through a link) is not read again.
                if !credential || read_as_credential.insert(path.clone()) {
                    folders.push((path, credential));
                }
            } else if named && !inside && !(kind.is_file() && stray_source(&name)) {
                hits.push(path);
            }
        }
    }
    match unreadable {
        Some(why) => Err(Unfinished::Unreadable(why)),
        None => Ok(()),
    }
}

/// The pieces of the folder `dir` that hold none of `hits` (each inside `dir`), added to
/// `pieces`: a child that is a hit is skipped, one on the way to a hit is split in turn, any
/// other is a piece; a link child, and a folder on the way whose path the sandbox would read as
/// a pattern, are added to `left` with why. `Err` when a folder cannot be listed.
fn split(
    dir: &Path,
    hits: &[&PathBuf],
    pieces: &mut Vec<PathBuf>,
    left: &mut Vec<(PathBuf, String)>,
) -> Result<(), String> {
    if patterned(dir) {
        left.push((
            dir.to_path_buf(),
            "it holds a credential-named place and a character the sandbox reads as a pattern"
                .into(),
        ));
        return Ok(());
    }
    let unreadable = |e: std::io::Error| format!("{} cannot be read: {e}", dir.display());
    for item in std::fs::read_dir(dir).map_err(unreadable)? {
        let item = item.map_err(unreadable)?;
        let path = item.path();
        if hits.iter().any(|h| **h == path) {
            continue;
        }
        let kind = item
            .file_type()
            .map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
        if kind.is_dir() && hits.iter().any(|h| h.starts_with(&path)) {
            split(&path, hits, pieces, left)?;
        } else if kind.is_symlink() {
            left.push((
                path,
                "it is a link in a folder that holds a credential-named place".into(),
            ));
        } else {
            pieces.push(path);
        }
    }
    Ok(())
}

/// The tool places `entries` (resolved) of one launch, narrowed so that no credential place
/// inside them is reopened (Issue 2044): the places and pieces to keep, and those left out with
/// why. Every place is read first (`credential_hits`, at most `cap` entries each), so that a
/// credential-named link in one place closes its target in another. A place past `cap`, or with a
/// folder that can be entered but not listed, leaves every place out, since a credential link in
/// what was not read may lead into any of them; a place with a folder that cannot be entered, or
/// that is or lies inside a credential place, is left out alone; one that holds none is kept
/// whole; any other is split into the pieces beside its credential places (`split`). Last, any
/// kept path that is not UTF-8 or that the sandbox would read as a pattern is left out.
pub fn narrow(entries: &[PathBuf], cap: usize) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let mut hits: Vec<PathBuf> = Vec::new();
    let mut walked: Vec<PathBuf> = Vec::new();
    let mut left: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries {
        match credential_hits(entry, cap, &mut hits) {
            Ok(()) => walked.push(entry.clone()),
            Err(Unfinished::Unreadable(why)) => left.push((entry.clone(), why)),
            Err(Unfinished::Unestablished(why)) => {
                let why = format!("{why}; every tool place of this launch is left out");
                return (
                    Vec::new(),
                    entries.iter().map(|e| (e.clone(), why.clone())).collect(),
                );
            }
        }
    }
    let mut kept: Vec<PathBuf> = Vec::new();
    for entry in walked {
        if hits.iter().any(|h| entry.starts_with(h)) {
            left.push((
                entry,
                "it is or lies inside a credential-named place".into(),
            ));
            continue;
        }
        let inside: Vec<&PathBuf> = hits.iter().filter(|h| h.starts_with(&entry)).collect();
        if inside.is_empty() {
            kept.push(entry);
            continue;
        }
        let mut pieces = Vec::new();
        let mut out = Vec::new();
        match split(&entry, &inside, &mut pieces, &mut out) {
            Ok(()) => {
                kept.extend(pieces);
                left.extend(out);
            }
            Err(why) => left.push((entry, why)),
        }
    }
    // Every kept place or piece, whole or split, is written into the settings as text and read by
    // the sandbox: a path that is not UTF-8 would be written with U+FFFD (diff review rounds 7
    // and 8), and one with a pattern character would match more than itself (round 9); either
    // could name a credential place the walk closed.
    let mut written = Vec::new();
    for p in kept {
        if p.to_str().is_none() {
            left.push((
                p,
                "its path is not UTF-8, which the settings cannot hold as it is".into(),
            ));
        } else if patterned(&p) {
            left.push((
                p,
                "its path holds a character the sandbox reads as a pattern".into(),
            ));
        } else {
            written.push(p);
        }
    }
    (written, left)
}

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
                credential_named(&n).then(|| n.into_owned())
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
/// under `home`. One that `crossing` refuses, or an unknown group, is left out with why. The places
/// kept are then narrowed around the credential places inside them (`narrow`, Issue 2044).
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
    let (kept, out) = narrow(&kept, WALK_CAP);
    left.extend(
        out.into_iter()
            .map(|(p, why)| (p.display().to_string(), why)),
    );
    (dedup(kept), left)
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
