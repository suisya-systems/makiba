//! What a worker or the curator may read (Issue 1995). Their sandbox denies the home folder and
//! `MOUNT_ROOT` as a whole (`denyRead`) and reopens (`allowRead`) only the task's own places and the
//! build tools found under home; the hook `worker-boundary` holds the Read, Grep and Glob tools,
//! which run outside the sandbox, to the same lists. The secretary's sandbox is narrowed the same
//! way (Issue 2032, `Prepare::secretary_read_scope`), its file tools held by
//! `secretary-boundary` instead.
//!
//! Claude Code 2.1.346 says `allowRead` "takes precedence over denyRead for matching paths"; its
//! reference says a specific `denyRead` entry stays blocked inside a broader `allowRead` folder.
//! No entry this module keeps is, holds or lies inside a `denyRead` entry other than the broad
//! ones, so no other deny is reopened under either reading.
//!
//! Issue 2618: on macOS the account's temporary and cache folders (`user_folders`) are denied as
//! `MOUNT_ROOT` is: only the launch's own places inside one are reopened.
//!
//! Issue 1996: a worker's launch reopens not every `TOOLS` entry but `ALWAYS`, the `GROUPS` its
//! worktree's files show (`recognise`) and the project's kept list (`read_paths`, drafted at
//! `makiba setup`), each refused when it crosses a line (`crossing`). The curator keeps `tools`.
//!
//! Issue 2044: a tool place never reopens a credential-named file inside it. Each spelling is
//! reopened as `places` gives it: a manager's folder as the parts its tools read (`MANAGERS`), a
//! bin folder as one entry or as its plain files, a tree or a file whole; a tree or bin folder
//! that holds another tool location, or a path the sandbox would read as a pattern, is left out.
//! `read_extend` refuses a grant a relaunch would not reopen as one place.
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

/// The folder of the host's other file systems, denied as a whole: `mount_root` of this system.
pub const MOUNT_ROOT: &str = mount_root(cfg!(target_os = "macos"));

/// Where macOS (`macos`) or Linux mounts other disks. Linux: `/mnt` (WSL mounts Windows drives
/// there, and `/mnt/wslg/distro` shows the whole distribution again). macOS: `/Volumes` (Issue
/// 2617), which an agent could list on one Intel Mac before it was denied, and could not with the
/// deny (`lines::MAC_RUN`); reading a file on another disk there was not tried.
pub const fn mount_root(macos: bool) -> &'static str {
    if macos { "/Volumes" } else { "/mnt" }
}

/// The folders under which the system shows the whole disk a second time, homes included, so that a
/// denied place has a second path there (Issue 2556). On macOS `/Users` is a firmlink into the data
/// volume, mounted at `/System/Volumes/Data`: said from documentation, not measured. The hook's
/// lists close them (`Lists::of`). The settings' `denyRead`, which Bash is held to, does not name
/// them, as the person decided (Issue 2617): on one Mac (Intel, macOS 26.7.5, Claude Code 2.1.354)
/// the Bash of a worker, the secretary and the curator was refused the home by that path without
/// it. Whether such a deny would work was not answered there, and no Apple silicon was measured.
pub const SEEN_AGAIN: &[&str] = if cfg!(target_os = "macos") {
    &["/System/Volumes/Data"]
} else {
    &[]
};

/// The folders the system gives this account for temporary files and caches outside its home,
/// links resolved, denied to every agent as a whole (Issue 2618). On macOS the two that
/// `getconf DARWIN_USER_TEMP_DIR` and `DARWIN_USER_CACHE_DIR` name, whatever `TMPDIR` and `HOME`
/// say; elsewhere none. An error, when the system names one that no list can hold, refuses the
/// launch.
pub fn user_folders() -> Result<Vec<PathBuf>, String> {
    system_folders()
        .into_iter()
        .map(|(name, said)| user_folder(&said).map_err(|why| format!("{name}: {why}")))
        .collect()
}

/// The folder the system named by `said`, links resolved, or why no read list can hold it.
pub fn user_folder(said: &[u8]) -> Result<PathBuf, String> {
    let text = std::str::from_utf8(said).map_err(|_| "the system names no UTF-8 path")?;
    if !Path::new(text).is_absolute() {
        return Err(format!("the system names no absolute path: {text:?}"));
    }
    let real = resolve(Path::new(text));
    match unwritable(text, &real) {
        Some(why) => Err(why),
        None => Ok(real),
    }
}

/// What the system answers for each of the account's folders; empty when it has no answer.
#[cfg(target_os = "macos")]
fn system_folders() -> Vec<(&'static str, Vec<u8>)> {
    let ask = |name: libc::c_int| {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: `confstr` writes at most the length it is given into `buf`.
        let n = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), buf.len()) };
        // The length counts the closing NUL; one longer than `buf` was cut short.
        buf.truncate(if n > buf.len() {
            0
        } else {
            n.saturating_sub(1)
        });
        buf
    };
    vec![
        (
            "the per-user temporary folder",
            ask(libc::_CS_DARWIN_USER_TEMP_DIR),
        ),
        (
            "the per-user cache folder",
            ask(libc::_CS_DARWIN_USER_CACHE_DIR),
        ),
    ]
}

/// Linux keeps such files in the home, which is denied.
#[cfg(not(target_os = "macos"))]
fn system_folders() -> Vec<(&'static str, Vec<u8>)> {
    Vec::new()
}

/// The variable of makibad's environment that names the short root (Issue 2663): the folder that
/// holds the temporary folders of the launches whose `<state>/tmp/<id>` is too long a path for the
/// agent program. Unset or empty: `default_short_root`. Both are closed to every launch. Two
/// organizations of one user that name different ones do not close each other's: a launch of one
/// can read, not write, what the other's keep there.
pub const SHORT_TMP_VAR: &str = "MAKIBA_SHORT_TMP";

/// The short root where none is named: `mk-<uid>` in the system's shared temporary folder, short
/// whatever the home's path. On macOS spelled as it resolves: `/tmp` is a link there.
pub fn default_short_root() -> PathBuf {
    let shared = if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    };
    // SAFETY: geteuid has no preconditions.
    Path::new(shared).join(format!("mk-{}", unsafe { libc::geteuid() }))
}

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
    ".yarn/bin",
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
    #[cfg(target_os = "macos")]
    MAC_PYTHON,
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
    resolve(&unresolved(spelling, home, base))
}

/// `spelling` as an absolute path as spelled (Issue 2110): `~` and `~/x` in `home`, a relative
/// spelling in `base`; no link or `..` resolved.
pub fn unresolved(spelling: &str, home: &Path, base: &Path) -> PathBuf {
    if spelling == "~" {
        home.to_path_buf()
    } else if let Some(rest) = spelling.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(spelling).is_absolute() {
        PathBuf::from(spelling)
    } else {
        base.join(spelling)
    }
}

/// The build-tool places of `TOOLS` present under `home`, resolved, each reopened as `places`
/// gives it. A link in `~/bin` or `~/.local/bin` reopens nothing more (Issue 2025): a tool whose
/// link points outside the `TOOLS` entries reads nothing there until it is granted explicitly
/// (Issue 1996).
pub fn tools(home: &Path) -> Vec<PathBuf> {
    tool_reach(home).kept
}

/// What a launch's tool spellings reach (Issue 2100): the paths reopened, the spellings left out
/// with why, and the resolved targets of those left out because a part of their name can hold a
/// credential, which `write` closes as `denyRead` entries.
#[derive(Debug, Default)]
pub struct Reach {
    pub kept: Vec<PathBuf>,
    pub left: Vec<(String, String)>,
    pub closed: Vec<PathBuf>,
}

/// The curator's reach: every `TOOLS` entry present under `home`, as `tools` reopens them, with
/// what is left out and closed.
pub fn tool_reach(home: &Path) -> Reach {
    let home = resolve(home);
    let locs = locations(&home, cfg!(target_os = "macos"));
    let mut out = Places::default();
    for t in TOOLS {
        out.top(&home, &spelled(t), &locs);
    }
    out.reach()
}

/// What a tool location is (Issue 2044): a manager's folder, reopened as its parts (`MANAGERS`);
/// a bin folder, listed one level (`Places::bin`); a tree, reopened whole; a file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Manager(usize),
    Bin,
    Tree,
    File,
}

/// rustup's folder under home, an entry of `MANAGERS`.
const RUSTUP: &str = ".rustup";

/// The managers' folders and the parts their tools read (Issue 2044), each a pattern under the
/// folder and its kind. A `*` part stands for each child folder there (or link to one), listed at
/// the launch; `.` is the folder itself. What is not a part is not reopened. Lib folders, install
/// trees and caches are reopened whole and not searched (a recorded residual: a credential-named
/// file inside one, such as npm's own packaged `.npmrc`, stays readable).
const MANAGERS: &[(&str, &[(&str, Kind)])] = &[
    (
        RUSTUP,
        &[
            ("settings.toml", Kind::File),
            ("toolchains/*/bin", Kind::Bin),
            ("toolchains/*/lib", Kind::Tree),
            ("toolchains/*/libexec", Kind::Tree),
            ("toolchains/*/share", Kind::Tree),
        ],
    ),
    (
        ".nvm",
        &[
            ("nvm.sh", Kind::File),
            ("nvm-exec", Kind::File),
            ("bash_completion", Kind::File),
            ("alias", Kind::Tree),
            ("versions/node/*/bin", Kind::Bin),
            ("versions/node/*/lib", Kind::Tree),
            ("versions/node/*/include", Kind::Tree),
            ("versions/node/*/share", Kind::Tree),
        ],
    ),
    (
        ".volta",
        &[
            ("bin", Kind::Bin),
            ("layout.v4", Kind::File),
            ("tools/image", Kind::Tree),
            ("tools/user", Kind::Tree),
        ],
    ),
    (
        ".local/share/fnm",
        &[
            ("fnm", Kind::File),
            ("aliases", Kind::Tree),
            ("node-versions/*/installation/bin", Kind::Bin),
            ("node-versions/*/installation/lib", Kind::Tree),
            ("node-versions/*/installation/include", Kind::Tree),
            ("node-versions/*/installation/share", Kind::Tree),
        ],
    ),
    (
        ".pyenv",
        &[
            ("bin", Kind::Bin),
            ("shims", Kind::Bin),
            ("version", Kind::File),
            ("libexec", Kind::Tree),
            ("plugins", Kind::Tree),
            ("versions/*/bin", Kind::Bin),
            ("versions/*/lib", Kind::Tree),
            ("versions/*/include", Kind::Tree),
            ("versions/*/share", Kind::Tree),
        ],
    ),
    // On macOS alone (`locations`).
    (MAC_PYTHON, &[("*/bin", Kind::Bin), ("*/lib", Kind::Tree)]),
    ("go", &[("bin", Kind::Bin), ("pkg", Kind::Tree)]),
    // A Go toolchain reads its own `src` and `pkg`: each version stays whole.
    ("sdk", &[("*", Kind::Tree)]),
    // pnpm's home holds its executables.
    (
        ".local/share/pnpm",
        &[
            (".", Kind::Bin),
            ("store", Kind::Tree),
            ("global", Kind::Tree),
        ],
    ),
];

/// The bin folders of `TOOLS` outside the managers.
const BINS: &[&str] = &[".cargo/bin", ".bun/bin", ".yarn/bin", ".local/bin", "bin"];

/// The files of `TOOLS`.
const FILES: &[&str] = &[
    ".cargo/config.toml",
    ".cargo/config",
    ".gitconfig",
    ".config/git/config",
    ".config/git/ignore",
    ".config/git/attributes",
];

/// Folders whose every entry can hold a credential (as the model of Issue 2041).
const CREDENTIAL_DIRS: &[&str] = &[".ssh", ".aws", ".docker"];

/// Whether the name `name` can hold a credential: a name of `CREDENTIAL_NAMES` or
/// `CREDENTIAL_DIRS`, or one starting `.yarnrc` or `credentials`, compared on bytes.
fn credential_named(name: &std::ffi::OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let n = name.as_bytes();
    CREDENTIAL_NAMES
        .iter()
        .chain(CREDENTIAL_DIRS)
        .any(|c| c.as_bytes() == n)
        || n.starts_with(b".yarnrc")
        || n.starts_with(b"credentials")
}

/// Whether the sandbox reads `text`, in a read list, as the path it spells: no character it reads
/// as a pattern (`* ? [ ] { } \`) and no control character. The one owner of those characters
/// for every writer of a read list (Issue 2117: the secretary's launch and `read_extend` ask it).
pub fn plain(text: &str) -> bool {
    !text.contains(['*', '?', '[', ']', '{', '}', '\\']) && !text.chars().any(char::is_control)
}

/// Why the spelling `s`, resolved to `r`, cannot enter a read list as spelled, or `None`.
fn unwritable(s: &str, r: &Path) -> Option<String> {
    match r.to_str() {
        None => Some(format!("{s} resolves to a path that is not UTF-8")),
        Some(t) if !plain(s) || !plain(t) => Some(format!(
            "{s} resolves to {t}, which the sandbox would read as a pattern"
        )),
        Some(_) => None,
    }
}

/// `spelling` as a path under `home`, links not resolved; `None` for a spelling that is neither
/// absolute nor `~/`.
fn path_of(home: &Path, spelling: &str) -> Option<PathBuf> {
    match spelling.strip_prefix("~/") {
        Some(rest) => Some(home.join(rest)),
        None if Path::new(spelling).is_absolute() => Some(PathBuf::from(spelling)),
        None => None,
    }
}

/// The spelling `s` without a trailing `/`.
fn trimmed(s: &str) -> &str {
    match s.trim_end_matches('/') {
        "" => s,
        t => t,
    }
}

/// What `concrete` finds: the spellings a manager pattern names, those left out with why, and the
/// resolved paths of the children left out because their name can hold a credential (Issue 2100).
#[derive(Default)]
struct Concrete(Vec<String>, Vec<(String, String)>, Vec<PathBuf>);

/// The spellings the manager pattern `pattern` names under the spelling `s`, with each child of a
/// `*` part left out (and why) when its name is no plain name or can hold a credential (its
/// resolved path then closed), or when its folder cannot be listed.
fn concrete(home: &Path, s: &str, pattern: &str) -> Concrete {
    let join = |a: &str, b: &str| match b {
        "" | "." => a.to_string(),
        b => format!("{a}/{b}"),
    };
    let Some((pre, post)) = pattern.split_once('*') else {
        return Concrete(vec![join(s, pattern)], vec![], vec![]);
    };
    let dir = join(s, pre.trim_end_matches('/'));
    let post = post.trim_start_matches('/');
    let mut out = Concrete::default();
    let Some(path) = path_of(home, &dir) else {
        return out;
    };
    let entries = match std::fs::read_dir(&path) {
        Ok(e) => e,
        Err(_) if std::fs::symlink_metadata(&path).is_err() => return out,
        Err(e) => {
            out.1
                .push((dir, format!("its folder cannot be listed: {e}")));
            return out;
        }
    };
    let mut children: Vec<std::ffi::OsString> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir())
                || std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir())
        })
        .map(|e| e.file_name())
        .collect();
    children.sort();
    for name in children {
        let shown = format!("{dir}/{}", name.to_string_lossy());
        match name.to_str() {
            Some(n) if plain(n) && !credential_named(&name) => {
                out.0.push(join(&join(&dir, n), post))
            }
            _ if credential_named(&name) => {
                out.2.push(resolve(&path.join(&name)));
                out.1.push((shown, "its name can hold a credential".into()))
            }
            _ => out.1.push((shown, "its name is no plain name".into())),
        }
    }
    out
}

/// A tool location present under home: a manager's folder or a bin folder, by its spelling and
/// its resolved path.
struct Loc {
    spelling: String,
    real: PathBuf,
    kind: Kind,
}

/// Every tool location present under `home` (resolved): the managers' folders, their bin parts
/// and `BINS`. `MAC_PYTHON` is one on macOS (`macos`) alone.
fn locations(home: &Path, macos: bool) -> Vec<Loc> {
    let mut locs = vec![];
    for (i, (entry, parts)) in MANAGERS.iter().enumerate() {
        if *entry == MAC_PYTHON && !macos {
            continue;
        }
        let s = spelled(entry);
        let Some(real) = present(home, &s) else {
            continue;
        };
        locs.push(Loc {
            spelling: s.clone(),
            real,
            kind: Kind::Manager(i),
        });
        for (pattern, _) in parts.iter().filter(|(_, k)| *k == Kind::Bin) {
            for sp in concrete(home, &s, pattern).0 {
                // What it closes is closed where the manager is reopened (`Places::as_kind`).
                if let Some(real) = present(home, &sp) {
                    locs.push(Loc {
                        spelling: sp,
                        real,
                        kind: Kind::Bin,
                    });
                }
            }
        }
    }
    for b in BINS {
        let s = spelled(b);
        if let Some(real) = present(home, &s) {
            locs.push(Loc {
                spelling: s,
                real,
                kind: Kind::Bin,
            });
        }
    }
    locs
}

/// The paths a launch reopens for tool spellings, those left out with why, and the resolved
/// targets of those left out by a credential name (Issue 2100).
#[derive(Default)]
struct Places {
    kept: Vec<PathBuf>,
    left: Vec<(String, String)>,
    closed: Vec<PathBuf>,
}

impl Places {
    fn keep(&mut self, p: PathBuf) {
        if !self.kept.contains(&p) {
            self.kept.push(p);
        }
    }

    /// Close the resolved path `p`, whatever its form (`write` judges whether it can be written).
    fn close(&mut self, p: PathBuf) {
        if !self.closed.contains(&p) {
            self.closed.push(p);
        }
    }

    fn reach(self) -> Reach {
        Reach {
            kept: self.kept,
            left: self.left,
            closed: self.closed,
        }
    }

    /// The spelling `s` as the place `crossing` and `present` find, or `None` (left out, or
    /// nothing there). One `crossing` refuses by a credential name closes what is there (Issue
    /// 2100); a refusal for another reason is a deny already.
    fn find(&mut self, home: &Path, s: &str) -> Option<PathBuf> {
        if let Some(why) = crossing(s, home) {
            if credential_part(s, home).is_some()
                && let Some(r) = present(home, s)
            {
                self.close(r);
            }
            self.left.push((s.to_string(), why));
            return None;
        }
        let r = present(home, s)?;
        if let Some(why) = unwritable(s, &r) {
            self.left.push((s.to_string(), why));
            return None;
        }
        Some(r)
    }

    /// A spelling a list names: a manager's own folder keeps its kind (another location that is
    /// an alias of it does not change it); any other spelling's kind is that of the place it
    /// really is (another manager's folder, then another bin folder), else its own (a bin
    /// location, `FILES`, else a tree).
    fn top(&mut self, home: &Path, s: &str, locs: &[Loc]) {
        let s = trimmed(s);
        let Some(r) = self.find(home, s) else {
            return;
        };
        let other = |want: fn(Kind) -> bool| {
            locs.iter()
                .find(|l| l.spelling != s && l.real == r && want(l.kind))
                .map(|l| l.kind)
        };
        let own = locs
            .iter()
            .find(|l| l.spelling == s && matches!(l.kind, Kind::Manager(_)))
            .map(|l| l.kind);
        let kind = own
            .or_else(|| other(|k| matches!(k, Kind::Manager(_))))
            .or_else(|| other(|k| k == Kind::Bin))
            .unwrap_or_else(|| {
                if locs.iter().any(|l| l.spelling == s && l.kind == Kind::Bin) {
                    Kind::Bin
                } else if FILES.iter().any(|f| spelled(f) == s) {
                    Kind::File
                } else {
                    Kind::Tree
                }
            });
        self.as_kind(home, s, r, kind, locs);
    }

    /// A manager's part: found, then of the kind its table gives it, never dispatched again. With
    /// `at`, one that a link leads anywhere but there is left out.
    fn part(&mut self, home: &Path, s: &str, at: Option<PathBuf>, kind: Kind, locs: &[Loc]) {
        let Some(r) = self.find(home, s) else {
            return;
        };
        if at.is_some_and(|at| at != r) {
            let why = "a link leads it out of its own place".to_string();
            self.left.push((s.to_string(), why));
            return;
        }
        self.as_kind(home, s, r, kind, locs);
    }

    fn as_kind(&mut self, home: &Path, s: &str, r: PathBuf, kind: Kind, locs: &[Loc]) {
        match kind {
            Kind::Manager(i) => {
                let (entry, parts) = MANAGERS[i];
                for (pattern, kind) in parts {
                    let Concrete(spellings, left, closed) = concrete(home, s, pattern);
                    self.left.extend(left);
                    for c in closed {
                        self.close(c);
                    }
                    for sp in spellings {
                        // Issue 2744: beside this one lies the rest of `~/Library`.
                        let at = (entry == MAC_PYTHON)
                            .then(|| home.join(format!("{entry}{}", &sp[s.len()..])));
                        self.part(home, &sp, at, *kind, locs);
                    }
                }
            }
            Kind::Bin => self.bin(home, s, r, locs),
            Kind::Tree => match locs.iter().find(|l| l.real.starts_with(&r)) {
                Some(l) => self.left.push((
                    s.to_string(),
                    format!(
                        "it holds {}, which is reopened only as its parts",
                        l.spelling
                    ),
                )),
                None => self.keep(r),
            },
            Kind::File => match std::fs::metadata(&r) {
                Ok(m) if m.is_file() => self.keep(r),
                _ => self
                    .left
                    .push((s.to_string(), "it is not a regular file".into())),
            },
        }
    }

    /// A bin folder `s` at `r`: one entry when no entry of it is credential-named, leads to a
    /// path with a credential-named part (`credential_path`, Issue 2111) or is a folder; else its
    /// plain regular files, each its own entry (a link is read where it leads, so it is not
    /// written); left out when it cannot be listed or holds another tool location. Every entry
    /// that is credential-named or leads to a credential-named path has its resolved target
    /// closed, also when the folder is left out for holding another tool location.
    fn bin(&mut self, home: &Path, s: &str, r: PathBuf, locs: &[Loc]) {
        let listed: std::io::Result<Vec<(std::ffi::OsString, std::fs::FileType)>> =
            std::fs::read_dir(&r).and_then(|entries| {
                entries
                    .map(|e| e.and_then(|e| Ok((e.file_name(), e.file_type()?))))
                    .collect()
            });
        let listed = listed.map(|mut c| {
            c.sort_by(|a, b| a.0.cmp(&b.0));
            c
        });
        let leads = |n: &std::ffi::OsStr| credential_path(&r.join(n), home).is_some();
        if let Ok(children) = &listed {
            for (name, _) in children {
                if credential_named(name) || leads(name) {
                    self.close(resolve(&r.join(name)));
                }
            }
        }
        if let Some(l) = locs.iter().find(|l| l.real != r && l.real.starts_with(&r)) {
            self.left.push((
                s.to_string(),
                format!(
                    "it holds {}, which is reopened only as its parts",
                    l.spelling
                ),
            ));
            return;
        }
        let children = match listed {
            Ok(c) => c,
            Err(e) => {
                self.left
                    .push((s.to_string(), format!("it cannot be listed: {e}")));
                return;
            }
        };
        if !children
            .iter()
            .any(|(n, t)| credential_named(n) || leads(n) || t.is_dir())
        {
            self.keep(r);
            return;
        }
        for (name, t) in children {
            let shown = format!("{s}/{}", name.to_string_lossy());
            // Closed above.
            let why = if credential_named(&name) {
                "its name can hold a credential"
            } else if leads(&name) {
                "it leads to a credential-named path"
            } else if !t.is_file() {
                "a split bin folder reopens only its plain files"
            } else if !name.to_str().is_some_and(plain) {
                "its name is no plain name"
            } else {
                self.keep(r.join(&name));
                continue;
            };
            self.left.push((shown, why.into()));
        }
    }
}

/// The paths the tool spelling `spelling` (`~/x` in `home`, or absolute) is reopened as (Issue
/// 2044), and the spellings left out with why: refused by `crossing`, nothing when nothing is
/// there, and left out when its path or resolved path is not UTF-8 or holds a character the
/// sandbox reads as a pattern. Its kind is that of the place it really is: a manager's folder is
/// reopened as its parts (`MANAGERS`), each found again and of the kind its table gives it; a bin
/// folder as one entry, or as its plain regular files when it holds a credential-named entry, an
/// entry that leads to a credential-named path (Issue 2111) or a folder; a tree or a file whole.
/// A tree or a bin folder that holds another tool location is left out: it would undo that
/// location's narrowing.
pub fn places(home: &Path, spelling: &str) -> (Vec<PathBuf>, Vec<(String, String)>) {
    let home = resolve(home);
    let locs = locations(&home, cfg!(target_os = "macos"));
    let mut out = Places::default();
    out.top(&home, spelling, &locs);
    (out.kept, out.left)
}

// Issue 1996: the tool groups and their recognition, in a module of their own that the person's
// `makiba setup` reaches without the daemon.
pub use super::tool_groups::{
    ALWAYS, GROUPS, MAC_PYTHON, READS_KEY, paths_of, paths_on, recognise, spelled,
};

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
/// in `home` and its links resolved, is, lies inside or holds `MOUNT_ROOT`, a home place of
/// `PRIVATE_PLACES`, `~/.gnupg`, `~/.config/gh` or a git credential file; or a part of it (as
/// spelled or resolved) is a credential name (`CREDENTIAL_NAMES`, or one starting `.yarnrc` or
/// `credentials`). Home and `/` hold `~/.ssh`. A spelling that is not absolute nor `~/` crosses.
/// Every route that writes or applies a read list asks this. One of `user_folders` is crossed as
/// `MOUNT_ROOT` is, and every spelling crosses when they cannot be learnt (Issue 2618).
pub fn crossing(spelling: &str, home: &Path) -> Option<String> {
    match user_folders() {
        Ok(users) => crossing_with(spelling, home, &users),
        Err(why) => Some(format!("{spelling}: no read list can be checked: {why}")),
    }
}

/// `crossing`, with the account's folders `users` (resolved).
pub fn crossing_with(spelling: &str, home: &Path, users: &[PathBuf]) -> Option<String> {
    if spelling != "~" && !spelling.starts_with("~/") && !Path::new(spelling).is_absolute() {
        return Some(format!("{spelling} is neither absolute nor under ~/"));
    }
    if let Some(n) = credential_part(spelling, home) {
        return Some(format!("{spelling}: {n} can hold a credential"));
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
    users
        .iter()
        .find(|u| real.starts_with(u) || u.starts_with(&real))
        .map(|u| {
            format!(
                "{spelling} is, holds or lies inside {}, which no read list reaches",
                u.display()
            )
        })
}

/// The part of `spelling` (`~`, `~/x` in `home`, or absolute), as spelled or with its links
/// resolved, that is a credential name (`CREDENTIAL_NAMES`, or one starting `.yarnrc` or
/// `credentials`), or `None`. Below home only the parts after it count: the home folder's own name
/// is the account's. `crossing` refuses by it first; `Places` closes what it refuses (Issue 2100).
fn credential_part(spelling: &str, home: &Path) -> Option<String> {
    if spelling != "~" && !spelling.starts_with("~/") && !Path::new(spelling).is_absolute() {
        return None;
    }
    let home = resolve(home);
    credential_path(&unresolved(spelling, &home, Path::new("/")), &home)
}

/// The part of the absolute path `raw`, as given or with its links resolved, that is a credential
/// name by `credential_part`'s rule, or `None`; below `home` (as given or resolved) only the parts
/// after it count. The hook `worker-boundary` reads a plan back only when this is `None` (Issue
/// 2110).
pub fn credential_path(raw: &Path, home: &Path) -> Option<String> {
    let real_home = resolve(home);
    let real = resolve(raw);
    let named = |p: &Path| {
        p.strip_prefix(&real_home)
            .or_else(|_| p.strip_prefix(home))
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
    named(raw).or_else(|| named(&real))
}

/// Why the person's named read path `spelling` cannot be granted (Issue 2101), or `None`:
/// `crossing` refuses it, or a part of it (as spelled or resolved; below home only the parts after
/// home) is a name `credential_named` gives, which adds the folders `.ssh`, `.aws` and `.docker`
/// to `crossing`'s names.
pub fn granted_crossing(spelling: &str, home: &Path) -> Option<String> {
    if let Some(why) = crossing(spelling, home) {
        return Some(why);
    }
    let home = resolve(home);
    // `crossing` refused every spelling that is neither absolute nor `~/`.
    let raw = path_of(&home, spelling)?;
    let real = resolve(&raw);
    let part = |p: &Path| {
        p.strip_prefix(&home)
            .unwrap_or(p)
            .components()
            .map(|c| c.as_os_str())
            .find(|n| credential_named(n))
            .map(|n| n.to_string_lossy().into_owned())
    };
    part(&raw)
        .or_else(|| part(&real))
        .map(|n| format!("{spelling}: {n} can hold a credential"))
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
/// `groups`, then the spellings of `listed` (the project's `read_paths`), each reopened as `places`
/// gives it. One that `places` leaves out, or an unknown group, is left out with why.
pub fn reads(
    home: &Path,
    groups: &[&str],
    listed: &[String],
) -> (Vec<PathBuf>, Vec<(String, String)>) {
    let reach = worker_reach(home, groups, listed);
    (reach.kept, reach.left)
}

/// A worker launch's reach (Issue 2100): what `reads` reopens and leaves out, and what it closes.
pub fn worker_reach(home: &Path, groups: &[&str], listed: &[String]) -> Reach {
    worker_reach_on(home, groups, listed, cfg!(target_os = "macos"))
}

/// `worker_reach`, with the places of macOS (`macos`) or of another system (Issue 2744).
pub fn worker_reach_on(home: &Path, groups: &[&str], listed: &[String], macos: bool) -> Reach {
    let home = resolve(home);
    let mut spellings: Vec<String> = ALWAYS.iter().map(|e| spelled(e)).collect();
    let mut left = Vec::new();
    for g in groups {
        match paths_on(g, macos) {
            Some(entries) => spellings.extend(entries.iter().map(|e| spelled(e))),
            None => left.push((g.to_string(), "no tool group has this name".to_string())),
        }
    }
    spellings.extend(listed.iter().cloned());
    let locs = locations(&home, macos);
    let mut out = Places {
        left,
        ..Places::default()
    };
    for s in spellings {
        out.top(&home, &s, &locs);
    }
    out.reach()
}

/// The `RUSTUP_HOME` a launch whose temporary folder is `tmp` and whose `allowRead` is `kept` needs
/// for rustup's shims to run, made there, or `None` when it needs none (Issue 2651). The one place
/// that knows which system needs it: on macOS the shim lists `~/.rustup/toolchains` itself, which
/// the sandbox refuses (seen on one Intel Mac, macOS 26.7.5, with Claude Code 2.1.354; not tried on
/// Apple silicon). On Linux the sandbox shows that folder with only the opened parts in it.
pub fn rustup_home(home: &Path, tmp: &Path, kept: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let named = std::env::var_os("RUSTUP_HOME");
    rustup_links(home, tmp, kept, named.as_deref())
}

/// Make `<tmp>/rustup`, a rustup home of links to the parts of `~/.rustup` (`MANAGERS`) that `kept`
/// opens, and return it. It opens nothing: the sandbox and the hook judge a link by where it leads.
/// `None`, with nothing made, when `kept` opens no part of a toolchain, or when `named`, the
/// `RUSTUP_HOME` the launch inherits, leads elsewhere than `~/.rustup`. One left by a launch cut
/// short is replaced.
pub fn rustup_links(
    home: &Path,
    tmp: &Path,
    kept: &[PathBuf],
    named: Option<&std::ffi::OsStr>,
) -> Result<Option<PathBuf>, String> {
    let home = resolve(home);
    let named = named.filter(|n| !n.is_empty());
    if named.is_some_and(|n| resolve(Path::new(n)) != resolve(&home.join(RUSTUP))) {
        return Ok(None);
    }
    let s = spelled(RUSTUP);
    let mut links: Vec<(String, PathBuf)> = Vec::new();
    for (_, parts) in MANAGERS.iter().filter(|(entry, _)| *entry == RUSTUP) {
        for (pattern, kind) in *parts {
            for part in concrete(&home, &s, pattern).0 {
                let Some(real) = present(&home, &part) else {
                    continue;
                };
                // A split bin folder is opened as its files (`Places::bin`).
                let open = kept
                    .iter()
                    .any(|k| real.starts_with(k) || (*kind == Kind::Bin && k.starts_with(&real)));
                if open && let Some(rel) = part.strip_prefix(&format!("{s}/")) {
                    links.push((rel.to_string(), real));
                }
            }
        }
    }
    if !links.iter().any(|(rel, _)| rel.starts_with("toolchains/")) {
        return Ok(None);
    }
    let dir = tmp.join("rustup");
    let shown = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(shown(&dir, e)),
        _ => {}
    }
    for (rel, real) in links {
        let at = dir.join(rel);
        std::fs::create_dir_all(at.parent().unwrap_or(&dir)).map_err(|e| shown(&at, e))?;
        std::os::unix::fs::symlink(real, &at).map_err(|e| shown(&at, e))?;
    }
    Ok(Some(dir))
}

/// Write the read scope of a worker's or the curator's launch into its settings file `file`
/// (Issue 2100): the targets `reach` closes become `denyRead` entries, given to `allowed` with the
/// file's own `denyRead` before it keeps the own places `own` and the tool places of `reach` (an
/// entry that is, holds or lies inside a closed target is left out), then home and `mount_root`
/// are denied and what `allowed` kept becomes `allowRead` (`agents::set_read_scope`).
///
/// A closed target no literal specific deny can close refuses the launch, the file left as it
/// was: one that is not UTF-8 or holds a character the sandbox reads as a pattern; one that is or
/// holds home, `mount_root` or one of `user_folders` (all read as the broad denies, never as
/// specific ones) or `/`; one that is, holds or lies inside an own place.
///
/// Issue 2618: `user_folders` are denied too, for every role; when they cannot be learnt the
/// launch is refused, the file left as it was.
pub fn write(
    file: &Path,
    home: &Path,
    mount_root: &Path,
    own: &[PathBuf],
    reach: &Reach,
) -> Result<Scope, String> {
    write_with(file, home, mount_root, own, reach, &user_folders()?)
}

/// `write`, with the account's folders `users` (resolved).
pub fn write_with(
    file: &Path,
    home: &Path,
    mount_root: &Path,
    own: &[PathBuf],
    reach: &Reach,
    users: &[PathBuf],
) -> Result<Scope, String> {
    let home = resolve(home);
    let mount = resolve(mount_root);
    let own_real: Vec<PathBuf> = own.iter().map(|o| resolve(o)).collect();
    for c in &reach.closed {
        let why = match c.to_str() {
            None => Some("it is not UTF-8"),
            Some(t) if !plain(t) => Some("the sandbox would read it as a pattern"),
            Some(_) if home.starts_with(c) || mount.starts_with(c) => Some(
                "it is or holds the home folder or the mount root, which are denied only whole",
            ),
            Some(_) if users.iter().any(|u| u.starts_with(c)) => Some(
                "it is or holds the account's temporary or cache folder, which is denied only whole",
            ),
            Some(_) => own_real
                .iter()
                .any(|o| o.starts_with(c) || c.starts_with(o))
                .then_some("it is, holds or lies inside one of the launch's own places"),
        };
        if let Some(why) = why {
            return Err(format!(
                "a tool entry refused by a credential name leads to {}, which no read deny can close: {why}; remove that link",
                c.display()
            ));
        }
    }
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let settings: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut deny: Vec<String> = settings["sandbox"]["filesystem"]["denyRead"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let closed: Vec<String> = reach
        .closed
        .iter()
        .map(|c| c.display().to_string())
        .collect();
    deny.extend(closed.iter().cloned());
    let scope = allowed_with(own, &reach.kept, &deny, &home, mount_root, users);
    // The denies first: a write cut short after them leaves the launch reading less, not more.
    let denies: Vec<String> = closed
        .into_iter()
        .chain(users.iter().map(|u| u.display().to_string()))
        .collect();
    super::add_read_denies(file, &denies).map_err(|e| format!("{}: {e}", file.display()))?;
    super::set_read_scope(file, &home, mount_root, &scope.kept)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(scope)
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
/// (the task's own places may: a person may keep workers there). `user_folders` are broad as
/// `mount_root` is (Issue 2618); when they cannot be learnt, no tool is kept.
pub fn allowed(
    own: &[PathBuf],
    tools: &[PathBuf],
    deny: &[String],
    home: &Path,
    mount_root: &Path,
) -> Scope {
    match user_folders() {
        Ok(users) => allowed_with(own, tools, deny, home, mount_root, &users),
        Err(_) => {
            let mut scope = allowed_with(own, &[], deny, home, mount_root, &[]);
            let all = tools.iter().map(|t| (resolve(t), PathBuf::from("/")));
            scope.left.extend(all);
            scope
        }
    }
}

/// `allowed`, with the account's folders `users` (resolved).
pub fn allowed_with(
    own: &[PathBuf],
    tools: &[PathBuf],
    deny: &[String],
    home: &Path,
    mount_root: &Path,
    users: &[PathBuf],
) -> Scope {
    let home = resolve(home);
    let mount = resolve(mount_root);
    let specific: Vec<PathBuf> = deny
        .iter()
        .map(|d| expand(d, &home, Path::new("/")))
        .filter(|d| *d != home && *d != mount && !users.contains(d))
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
        } else if let Some(u) = users
            .iter()
            .find(|u| u.starts_with(&entry) || (!is_own && entry.starts_with(u)))
        {
            Some(u.clone())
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
    /// `denyRead` entries other than the broad ones.
    specific: Vec<PathBuf>,
    /// Every `denyRead` entry, and the folders that show the disk again.
    deny: Vec<PathBuf>,
}

impl Lists {
    /// The `allowRead` and `denyRead` lists of `settings`, with `home` for `~`, and this system's
    /// `SEEN_AGAIN` closed. A `denyRead` entry that is one of `user_folders` is broad (Issue 2618);
    /// when they cannot be learnt it counts as a specific one, which refuses more.
    pub fn of(settings: &Value, home: &Path) -> Lists {
        let seen_again: Vec<&Path> = SEEN_AGAIN.iter().map(Path::new).collect();
        let users = user_folders().unwrap_or_default();
        Lists::with_user(settings, home, &seen_again, &users)
    }

    /// `of`, with the folders `seen_again` closed as the home is: broadly, so that an `allowRead`
    /// entry inside one still opens (Issue 2556). No account folder is known.
    pub fn with(settings: &Value, home: &Path, seen_again: &[&Path]) -> Lists {
        Lists::with_user(settings, home, seen_again, &[])
    }

    /// `with`, with the account's folders `users` (resolved): a `denyRead` entry that is one of
    /// them is broad. One the settings do not deny is not closed by this.
    pub fn with_user(
        settings: &Value,
        home: &Path,
        seen_again: &[&Path],
        users: &[PathBuf],
    ) -> Lists {
        let home = resolve(home);
        let seen_again: Vec<PathBuf> = seen_again.iter().map(|p| resolve(p)).collect();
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
        // Issue 2663: a short root in `denyRead` is broad, as the home is.
        let named = settings
            .pointer(&format!("/env/{SHORT_TMP_VAR}"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let short: Vec<PathBuf> = std::iter::once(default_short_root())
            .chain(named)
            .map(|r| resolve(&r))
            .collect();
        let mut deny = list("denyRead");
        let specific = deny
            .iter()
            .filter(|d| {
                **d != home
                    && **d != mount
                    && !seen_again.contains(d)
                    && !users.contains(d)
                    && !short.contains(d)
            })
            .cloned()
            .collect();
        deny.extend(seen_again);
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

    /// Whether `path` (expanded) lies under a `denyRead` entry other than the broad ones.
    pub fn denies_specifically(&self, path: &Path) -> bool {
        self.specific.iter().any(|d| path.starts_with(d))
    }

    /// Whether a search of the tree at `root` (expanded) may run: `root` may be read and no
    /// `denyRead` entry lies at or below it.
    pub fn may_search(&self, root: &Path) -> bool {
        !self.deny.iter().any(|d| d.starts_with(root)) && self.may_read(root)
    }
}
