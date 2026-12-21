//! What `makiba up` lists as missing on this machine, each with the line that installs or mends
//! it on this system (Issue 1865). The checks are `makiba doctor`'s (`doctor::problems`); this
//! module only says them, in English as `up` speaks. The list reads only: nothing is installed or
//! written by it. When XDG_RUNTIME_DIR is not set, `offer_runtime` asks once whether to add the
//! list's two lines to the login profile (Issue 1870); no variable of this process is ever set.
//! A missing git author identity is `up`'s own item (`add_identity`, not `doctor`'s), and
//! `offer_identity` writes it to git's global configuration only after a yes (Issue 1894).

use crate::daemon::gh;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// What a check of section 1 of the start page found wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// No `claude` on `PATH`.
    ClaudeMissing,
    /// `claude --version` failed or names a version makiba does not support: what it said.
    ClaudeVersion(String),
    /// git is missing or older than `run_repo::GIT_LOWEST`: what `git --version` said.
    Git(String),
    /// No `gh` on `PATH`.
    GhMissing,
    /// `gh auth status` failed.
    GhLogin,
    /// gh is older than `GH_LOWEST` (Issue 1910): what `gh --version` said. `GhLogin` stands
    /// beside it when it is not logged in.
    GhOld(String),
    /// Programs not found on `PATH`, by the name checked (`sha256sum` stands for either it or
    /// `shasum`).
    Programs(Vec<String>),
    /// On Linux, the programs of Claude Code's sandbox (`bwrap`, `socat`) not found on `PATH`.
    Sandbox(Vec<String>),
    /// bubblewrap is found but cannot make namespaces: the line that must succeed.
    Bwrap(String),
    /// macOS (Issue 2531): Homebrew is on no `PATH` folder and at neither prefix of
    /// `BREW_PREFIXES`; what the install lines say needs it.
    BrewMissing,
    /// macOS: Homebrew is at this prefix but its `bin` is not on `PATH`.
    BrewOffPath(PathBuf),
    /// macOS: these of git and python3 are the stubs in `/usr/bin` that only start the installer
    /// of Apple's Command Line Tools, which are not installed. Unmeasured on a Mac.
    CommandLineTools(Vec<String>),
    /// macOS: the sandbox (Seatbelt, `/usr/bin/sandbox-exec`) cannot start: the line that must
    /// succeed. Whether it holds anything is not asked.
    Seatbelt(String),
    /// Neither XDG_RUNTIME_DIR nor MAKIBA_DOOR is set.
    Runtime,
    /// XDG_RUNTIME_DIR is not a folder only this user can read; true when it is a directory of
    /// this user, which `chmod 700` mends.
    RuntimeOpen(PathBuf, bool),
    /// git has no author identity (Issue 1894): the value for each of `user.name` and
    /// `user.email` that is missing; `proposed` when the values come from the `gh` login, not
    /// placeholders.
    Identity {
        name: Option<String>,
        email: Option<String>,
        proposed: bool,
    },
    /// git cannot make a commit identity and setting a missing value would not mend it: what
    /// git said.
    IdentityRefused(String),
}

/// The family of this system's package manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// apt; `ubuntu` when git comes from the git team's PPA: the system is Ubuntu or says it is
    /// like Ubuntu, of a release whose own git is below `run_repo::GIT_LOWEST` or of none named.
    Debian { ubuntu: bool },
    /// dnf.
    Fedora,
    /// pacman.
    Arch,
    /// Homebrew.
    Mac,
    /// Anything else: the package names only.
    Other,
}

/// The Ubuntu releases the binary or a build of it may run on whose own git is below the floor.
const UBUNTU_OLD_GIT: [&str; 2] = ["focal", "jammy"];

/// The family an `/etc/os-release` text names, by its `ID` and `ID_LIKE`, and for Ubuntu by the
/// release's codename: `UBUNTU_CODENAME`, which a system built on Ubuntu names too, else
/// `VERSION_CODENAME`.
pub fn family_of(os_release: &str) -> Family {
    let mut ids: Vec<String> = Vec::new();
    let (mut ubuntu_codename, mut version_codename) = (None, None);
    for line in os_release.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        match key.trim() {
            "ID" | "ID_LIKE" => {
                ids.extend(value.split_whitespace().map(str::to_ascii_lowercase));
            }
            "UBUNTU_CODENAME" if !value.is_empty() => ubuntu_codename = Some(value),
            "VERSION_CODENAME" if !value.is_empty() => version_codename = Some(value),
            _ => {}
        }
    }
    let has = |names: &[&str]| ids.iter().any(|i| names.contains(&i.as_str()));
    if has(&["ubuntu"]) {
        let old_git = ubuntu_codename
            .or(version_codename)
            .is_none_or(|c| UBUNTU_OLD_GIT.contains(&c));
        Family::Debian { ubuntu: old_git }
    } else if has(&["debian"]) {
        Family::Debian { ubuntu: false }
    } else if has(&["fedora", "rhel", "centos"]) {
        Family::Fedora
    } else if has(&["arch"]) {
        Family::Arch
    } else {
        Family::Other
    }
}

/// This system's family: macOS by the build, else `/etc/os-release`.
pub fn this_family() -> Family {
    if cfg!(target_os = "macos") {
        return Family::Mac;
    }
    match std::fs::read_to_string("/etc/os-release") {
        Ok(text) => family_of(&text),
        Err(_) => Family::Other,
    }
}

/// Homebrew's prefixes: Apple silicon's, then Intel's (Homebrew's documentation; not measured
/// here). The build's architecture is not asked: an x86_64 build may run under Rosetta.
pub const BREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// Where Homebrew is, said: nothing when `brew` is on `PATH`; else the prefix whose `bin/brew`
/// was found (`BrewOffPath`); else `BrewMissing`.
pub fn brew_problem(on_path: bool, at_prefix: Option<PathBuf>) -> Option<Problem> {
    if on_path {
        return None;
    }
    Some(match at_prefix {
        Some(prefix) => Problem::BrewOffPath(prefix),
        None => Problem::BrewMissing,
    })
}

/// The first of `BREW_PREFIXES` whose `bin/brew` is an executable file.
pub fn brew_prefix() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    BREW_PREFIXES.iter().map(PathBuf::from).find(|p| {
        std::fs::metadata(p.join("bin/brew"))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// The names of git and python3 among `found` (name, path) whose path is exactly `/usr/bin/<name>`
/// while the Command Line Tools are not installed: on macOS those are stubs that open the
/// installer (documentation; unmeasured). `None` when no name is such a stub.
pub fn command_line_tools_problem(
    found: &[(&str, PathBuf)],
    tools_installed: bool,
) -> Option<Problem> {
    if tools_installed {
        return None;
    }
    let names: Vec<String> = found
        .iter()
        .filter(|(name, path)| {
            ["git", "python3"].contains(name) && *path == Path::new("/usr/bin").join(name)
        })
        .map(|(name, _)| name.to_string())
        .collect();
    (!names.is_empty()).then_some(Problem::CommandLineTools(names))
}

/// Whether the Command Line Tools (or Xcode) are installed, as `xcode-select -p` says.
pub fn tools_installed() -> bool {
    Command::new("xcode-select")
        .arg("-p")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

/// macOS only: git on `PATH` is `/usr/bin/git` and the Command Line Tools are not installed, so
/// running it would open Apple's installer (unmeasured). False on every other system.
pub fn git_shim_without_tools() -> bool {
    cfg!(target_os = "macos")
        && crate::agents::on_path("git").is_some_and(|p| p == Path::new("/usr/bin/git"))
        && !tools_installed()
}

/// The programs makiba needs that `has` does not find, by the name checked: `sha256sum` stands for
/// it and `shasum` (macOS brings the latter), named only when both are absent.
pub fn programs_missing(has: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut missing: Vec<String> = ["curl", "tar", "bash", "python3", "ssh-keygen"]
        .into_iter()
        .filter(|p| !has(p))
        .map(String::from)
        .collect();
    if !has("sha256sum") && !has("shasum") {
        missing.push("sha256sum".into());
    }
    missing
}

/// The package that holds `program` in `family`.
pub fn package(family: Family, program: &str) -> &'static str {
    use Family::*;
    match (program, family) {
        ("bwrap", _) => "bubblewrap",
        ("ssh-keygen", Debian { .. } | Other) => "openssh-client",
        ("ssh-keygen", Fedora) => "openssh-clients",
        ("ssh-keygen", Arch | Mac) => "openssh",
        ("sha256sum", _) => "coreutils",
        ("python3", Arch | Mac) => "python",
        ("python3", _) => "python3",
        ("gh", Arch) => "github-cli",
        ("gh", _) => "gh",
        ("socat", _) => "socat",
        ("curl", _) => "curl",
        ("tar", _) => "tar",
        ("bash", _) => "bash",
        ("git", _) => "git",
        _ => "",
    }
}

/// The line that installs `programs` in `family`, one package each, in their order.
pub fn install_line(family: Family, programs: &[&str]) -> String {
    let mut pkgs: Vec<&str> = Vec::new();
    for p in programs {
        let name = match package(family, p) {
            "" => *p,
            name => name,
        };
        if !pkgs.contains(&name) {
            pkgs.push(name);
        }
    }
    let pkgs = pkgs.join(" ");
    match family {
        Family::Debian { .. } => {
            format!("sudo apt-get update && sudo apt-get install -y {pkgs}")
        }
        Family::Fedora => format!("sudo dnf install -y {pkgs}"),
        Family::Arch => format!("sudo pacman -S --needed {pkgs}"),
        Family::Mac => format!("brew install {pkgs}"),
        Family::Other => format!("install {pkgs} with your system's package manager"),
    }
}

/// The line that installs git when it is missing or too old: on an Ubuntu whose release's git is
/// not new enough from the git team's PPA, after what `add-apt-repository` comes in, which a
/// minimal install lacks.
pub fn git_line(family: Family) -> String {
    match family {
        Family::Debian { ubuntu: true } => "sudo apt-get update && sudo apt-get install -y software-properties-common && sudo add-apt-repository -y ppa:git-core/ppa && sudo apt-get update && sudo apt-get install -y git".into(),
        _ => install_line(family, &["git"]),
    }
}

/// The lowest gh whose login by web browser works (Issue 1910): the first built on a login
/// library that waits on when GitHub answers `slow_down`, also where the clock runs fast.
pub const GH_LOWEST: (u64, u64) = (2, 87);

/// Whether a `gh --version` text names a version of at least `GH_LOWEST`; `None` when it names
/// none that can be read.
pub fn gh_new_enough(text: &str) -> Option<bool> {
    let v = text
        .strip_prefix("gh version ")?
        .split_whitespace()
        .next()?;
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let (major, minor) = (parts.next()??, parts.next()??);
    Some((major, minor) >= GH_LOWEST)
}

/// Debian's and Ubuntu's own gh is older than `GH_LOWEST`, so the line takes GitHub's apt
/// repository: its key, and one source that only that key signs.
const GH_APT_LINE: &str = "sudo apt-get update && sudo apt-get install -y ca-certificates wget && sudo mkdir -p -m 755 /etc/apt/keyrings /etc/apt/sources.list.d && k=$(mktemp) && wget -nv -O \"$k\" https://cli.github.com/packages/githubcli-archive-keyring.gpg && sudo install -m 644 \"$k\" /etc/apt/keyrings/githubcli-archive-keyring.gpg && rm -f \"$k\" && echo \"deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main\" | sudo tee /etc/apt/sources.list.d/github-cli.list >/dev/null && sudo chmod 644 /etc/apt/sources.list.d/github-cli.list && sudo apt-get update && sudo apt-get install -y gh";

/// The line that installs gh when it is missing or too old. dnf's `install` leaves an installed
/// gh as it is, and pacman supports no upgrade of one package alone.
pub fn gh_line(family: Family) -> String {
    match family {
        Family::Debian { .. } => GH_APT_LINE.into(),
        Family::Fedora => "sudo dnf install -y gh && sudo dnf upgrade -y --refresh gh".into(),
        Family::Arch => "sudo pacman -Syu --needed github-cli".into(),
        _ => install_line(family, &["gh"]),
    }
}

pub use crate::shell::quote;

/// One line, whatever a value holds: control characters become spaces.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The lines `up` prints for `problems` in `family`: none when nothing is wrong, else a heading
/// and one item per problem, each with its line, a profile's lines indented under it.
pub fn lines(family: Family, problems: &[Problem]) -> Vec<String> {
    if problems.is_empty() {
        return Vec::new();
    }
    let mut out = vec!["makiba up: missing on this machine:".to_string()];
    let gh_missing = problems.contains(&Problem::GhMissing);
    let gh_old = problems.iter().any(|p| matches!(p, Problem::GhOld(_)));
    let gh_login = problems.contains(&Problem::GhLogin);
    // Every program not found, on one line.
    let names: Vec<&str> = problems
        .iter()
        .flat_map(|p| match p {
            Problem::Programs(n) | Problem::Sandbox(n) => n.as_slice(),
            _ => &[],
        })
        .map(String::as_str)
        .collect();
    let mut programs_said = false;
    for p in problems {
        match p {
            Problem::ClaudeMissing => out.push(
                "- Claude Code (the command claude) is not installed: curl -fsSL https://claude.ai/install.sh | bash".into(),
            ),
            Problem::ClaudeVersion(found) => out.push(format!(
                "- Claude Code cannot be used ({}; makiba needs {}): claude update",
                one_line(found),
                crate::agents::version::SUPPORTED
            )),
            Problem::Git(found) => {
                let (a, b) = crate::daemon::run_repo::GIT_LOWEST;
                out.push(format!(
                    "- git {a}.{b} or newer is needed (found: {}): {}",
                    one_line(found),
                    git_line(family)
                ));
            }
            Problem::GhMissing => out.push(format!(
                "- the GitHub CLI (the command gh) is not installed: {}, then gh auth login",
                gh_line(family)
            )),
            Problem::GhOld(found) => {
                let (a, b) = GH_LOWEST;
                out.push(format!(
                    "- the GitHub CLI {a}.{b} or newer is needed to log in (found: {}): {}{}",
                    one_line(found),
                    gh_line(family),
                    if gh_login { ", then gh auth login" } else { "" }
                ));
            }
            Problem::GhLogin if !gh_missing && !gh_old => {
                out.push("- the GitHub CLI is not logged in: gh auth login".into())
            }
            Problem::GhLogin => {}
            Problem::Programs(_) | Problem::Sandbox(_) if !programs_said => {
                programs_said = true;
                out.push(format!(
                    "- programs not found: {}: {}",
                    names.join(", "),
                    install_line(family, &names)
                ));
            }
            Problem::Programs(_) | Problem::Sandbox(_) => {}
            Problem::Bwrap(line) => out.push(format!(
                "- bubblewrap cannot make a sandbox here, so the secretary and the workers cannot start. Let it make namespaces; this must succeed: {}",
                one_line(line)
            )),
            Problem::BrewMissing => out.push(
                "- Homebrew (the command brew) is not installed, and the lines below need it: install it as https://brew.sh says (it installs to /opt/homebrew on Apple silicon and to /usr/local on Intel), open a new terminal and run makiba up again".into(),
            ),
            Problem::BrewOffPath(prefix) => {
                let prefix = one_line(&prefix.display().to_string());
                out.push(format!(
                    "- Homebrew is installed at {prefix} but is not on your PATH, so the lines below do not find brew: add this line to your login profile (~/.zprofile for macOS's zsh), open a new terminal and run makiba up again:"
                ));
                out.push(format!(
                    "    eval \"$({} shellenv)\"",
                    quote(&format!("{prefix}/bin/brew"))
                ));
            }
            Problem::CommandLineTools(names) => out.push(format!(
                "- {} in /usr/bin only start the installer of Apple's Command Line Tools until those are installed: xcode-select --install, then run makiba up again",
                names.join(" and ")
            )),
            Problem::Seatbelt(line) => out.push(format!(
                "- the sandbox cannot start here (Seatbelt, /usr/bin/sandbox-exec), so the secretary and the workers cannot start. This must succeed: {}",
                one_line(line)
            )),
            Problem::Runtime => {
                out.push("- XDG_RUNTIME_DIR is not set: add these two lines to your shell's login profile, then open a new shell and run makiba up again from there:".into());
                out.push("    export XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"".into());
                out.push("    mkdir -p -m 700 \"$XDG_RUNTIME_DIR\"".into());
            }
            Problem::Identity { name, email, .. } => {
                out.push("- git has no author identity, so a worker's commit would stop; set it with these lines:".into());
                for (key, value) in keys(name, email) {
                    out.push(format!("    git config --global {key} {}", quote(value)));
                }
            }
            Problem::IdentityRefused(line) => out.push(format!(
                "- git cannot make a commit identity: {}",
                one_line(line)
            )),
            Problem::RuntimeOpen(dir, mine) => {
                let dir = quote(&one_line(&dir.display().to_string()));
                out.push(if *mine {
                    format!("- XDG_RUNTIME_DIR is not a folder only you can read: chmod 700 {dir}")
                } else {
                    format!("- XDG_RUNTIME_DIR is not a folder only you can read: {dir}")
                });
            }
        }
    }
    out
}

/// Print what `problems` says is missing to `out`, output errors ignored: nothing is acted on
/// from it.
pub fn list(problems: &[Problem], out: &mut dyn Write) {
    let text: String = lines(this_family(), problems)
        .iter()
        .map(|l| format!("{l}\n"))
        .collect();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// The line that makes `XDG_RUNTIME_DIR` set in a login shell, as the list says it.
pub(crate) const EXPORT_LINE: &str = "export XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"";
/// The line that makes its folder, as the list says it.
pub(crate) const MKDIR_LINE: &str = "mkdir -p -m 700 \"$XDG_RUNTIME_DIR\"";

/// What `up` does after `offer_runtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Go on as before: nothing was changed.
    Continue,
    /// Stop with exit 1, recording no failure: the profile was changed, or changing it (or git's
    /// identity) failed.
    Stop,
}

/// The login profile `shell` reads in `home`: bash's first of `.bash_profile`, `.bash_login`,
/// `.profile` that exists (else `.profile`), zsh's `${ZDOTDIR:-$HOME}/.zprofile`; none for
/// another shell.
fn login_profile(shell: &Path, home: &Path, zdotdir: Option<&Path>) -> Option<PathBuf> {
    match shell.file_name()?.to_str()? {
        "bash" => {
            let names = [".bash_profile", ".bash_login", ".profile"];
            let first = names
                .iter()
                .map(|n| home.join(n))
                .find(|p| std::fs::symlink_metadata(p).is_ok());
            Some(first.unwrap_or_else(|| home.join(".profile")))
        }
        "zsh" => Some(zdotdir.unwrap_or(home).join(".zprofile")),
        _ => None,
    }
}

/// A file by its device and inode, as `fstat` gives them.
type FileId = (u64, u64);

/// The profile's bytes and the file they were read from, read through one descriptor opened
/// without blocking and checked as a regular file; `Ok(None)` when it does not exist.
fn read_profile(path: &Path) -> Result<Option<(Vec<u8>, FileId)>, ProfileError> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ProfileError::Io(e)),
    };
    let m = f.metadata().map_err(ProfileError::Io)?;
    if !m.is_file() {
        return Err(ProfileError::NotRegular);
    }
    let mut body = Vec::new();
    f.read_to_end(&mut body).map_err(ProfileError::Io)?;
    Ok(Some((body, (m.dev(), m.ino()))))
}

enum ProfileError {
    NotRegular,
    Io(std::io::Error),
}

/// This user's id.
fn me() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// `dir` made if missing with mode 0o700, then opened without following a link, checked as a
/// folder of this user, and set to 0o700 through that descriptor.
fn make_runtime(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)?;
    let m = f.metadata()?;
    if !m.is_dir() || m.uid() != me() {
        return Err(std::io::Error::other("not a folder of yours"));
    }
    f.set_permissions(std::fs::Permissions::from_mode(0o700))
}

/// The two lines added at the end of `profile` in one write, after a newline when its last byte
/// is not one. The file must be the one read before the question (`read`): when there was none,
/// it is created and nothing at the path is followed (`O_EXCL`); when there was one, the file
/// opened must be that same regular file, so a path changed while the question waited is refused.
/// It is opened without blocking.
fn append_lines(profile: &Path, read: Option<FileId>) -> std::io::Result<()> {
    use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
    let mut open = std::fs::OpenOptions::new();
    open.read(true)
        .append(true)
        .mode(0o644)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    if read.is_none() {
        open.create_new(true);
    }
    let f = open.open(profile)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    if read.is_some_and(|id| id != (m.dev(), m.ino())) {
        return Err(std::io::Error::other(
            "it changed while the question waited",
        ));
    }
    let mut buf = String::new();
    if m.len() > 0 {
        let mut last = [0u8; 1];
        f.read_exact_at(&mut last, m.len() - 1)?;
        if last[0] != b'\n' {
            buf.push('\n');
        }
    }
    buf.push_str(&format!("{EXPORT_LINE}\n{MKDIR_LINE}\n"));
    (&f).write_all(buf.as_bytes())?;
    f.sync_all()
}

/// The variable `name` from this process's environment, when set and not empty.
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Issue 1870: when `problems` says XDG_RUNTIME_DIR (and MAKIBA_DOOR) is not set, offer once to
/// make `~/.makiba-run` and add the list's two lines to the login profile of `$SHELL`. Lines go to
/// `out`, a failure after a yes to `err`; the answer is one line of `input`.
pub fn offer_runtime(
    problems: &[Problem],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Offer {
    use std::os::unix::fs::MetadataExt;
    if !problems.contains(&Problem::Runtime) {
        return Offer::Continue;
    }
    let (Some(shell), Some(home)) = (env_path("SHELL"), env_path("HOME")) else {
        return Offer::Continue;
    };
    let zdotdir = env_path("ZDOTDIR");
    let Some(profile) = login_profile(&shell, &home, zdotdir.as_deref()) else {
        return Offer::Continue;
    };
    let p = one_line(&profile.display().to_string());
    let q = quote(&p);
    let say = |out: &mut dyn Write, line: String| {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    };
    let body = match read_profile(&profile) {
        Ok(body) => body,
        Err(ProfileError::NotRegular) => {
            say(
                out,
                format!("makiba up: {p} is not a regular file: add the two lines above yourself"),
            );
            return Offer::Continue;
        }
        Err(ProfileError::Io(e)) => {
            say(
                out,
                format!(
                    "makiba up: cannot read {p}: {}: add the two lines above yourself",
                    one_line(&e.to_string())
                ),
            );
            return Offer::Continue;
        }
    };
    let runtime = home.join(".makiba-run");
    let runtime_there = match std::fs::symlink_metadata(&runtime) {
        Ok(m) if m.is_dir() && m.uid() == me() => true,
        Ok(_) => {
            say(
                out,
                "makiba up: ~/.makiba-run is there and is not a folder of yours: remove or rename \
                 it, then run makiba up again"
                    .into(),
            );
            return Offer::Continue;
        }
        Err(_) => false,
    };
    let holds = body.as_ref().is_some_and(|(b, _)| {
        String::from_utf8_lossy(b)
            .lines()
            .any(|l| l.trim() == EXPORT_LINE)
    });
    if holds {
        let mkdir = if runtime_there {
            ""
        } else {
            "run mkdir -p -m 700 ~/.makiba-run, then "
        };
        say(
            out,
            format!(
                "makiba up: {p} already holds the line {EXPORT_LINE}, but this shell does not \
                 have the variable: {mkdir}open a new login shell, or run . {q} in this one. If \
                 it is still unset there, something in {p} skips or undoes that line: edit it by \
                 hand."
            ),
        );
        return Offer::Continue;
    }
    let _ = write!(
        out,
        "makiba up: make ~/.makiba-run (mode 700) and add the two lines above to {p}? [y/N] "
    );
    let _ = out.flush();
    let mut answer = String::new();
    match input.read_line(&mut answer) {
        Ok(0) => {
            say(out, String::new());
            return Offer::Continue;
        }
        Ok(_) if answer.trim().eq_ignore_ascii_case("y") => {}
        _ => return Offer::Continue,
    }
    if let Err(e) = make_runtime(&runtime) {
        say(
            err,
            format!(
                "makiba up: cannot make ~/.makiba-run: {}",
                one_line(&e.to_string())
            ),
        );
        return Offer::Stop;
    }
    if let Err(e) = append_lines(&profile, body.map(|(_, id)| id)) {
        say(
            err,
            format!(
                "makiba up: cannot add the lines to {p}: {}",
                one_line(&e.to_string())
            ),
        );
        return Offer::Stop;
    }
    say(
        out,
        format!(
            "makiba up: {p} now sets XDG_RUNTIME_DIR. Open a new login shell, or run . {q} in \
             this one, then makiba up again."
        ),
    );
    Offer::Stop
}

/// The longest `gh` is waited for.
const GH_WAIT: Duration = Duration::from_secs(15);

/// The missing keys of an identity with their values.
fn keys<'a>(
    name: &'a Option<String>,
    email: &'a Option<String>,
) -> impl Iterator<Item = (&'static str, &'a str)> {
    [("user.name", name), ("user.email", email)]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value.as_deref()?)))
}

/// `git args` in `/`, so no repository's configuration counts, and without the variables of this
/// shell that name an identity or a configuration: a worker's base may not have them.
fn git(args: &[&str]) -> std::io::Result<Output> {
    let mut c = Command::new("git");
    c.current_dir("/").args(args).stdin(Stdio::null());
    for (name, _) in std::env::vars_os() {
        let n = name.to_string_lossy();
        if ["GIT_AUTHOR_", "GIT_COMMITTER_", "GIT_CONFIG"]
            .iter()
            .any(|p| n.starts_with(p))
            || n == "GIT_DIR"
            || n == "EMAIL"
        {
            c.env_remove(&name);
        }
    }
    c.output()
}

/// The last line `git` wrote to stderr.
fn said(out: std::io::Result<Output>) -> String {
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stderr)
            .trim()
            .lines()
            .last()
            .map_or_else(|| o.status.to_string(), str::to_string),
        Err(e) => e.to_string(),
    }
}

/// Whether git makes both identities of a commit from its configuration and `set` (`key=value`),
/// never from a guess; else what it said.
fn accepts(set: &[String]) -> Result<(), String> {
    for ident in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        let mut args = vec!["-c", "user.useConfigOnly=true"];
        for s in set {
            args.extend(["-c", s.as_str()]);
        }
        args.extend(["var", ident]);
        let out = git(&args);
        if !out.as_ref().is_ok_and(|o| o.status.success()) {
            return Err(said(out));
        }
    }
    Ok(())
}

/// Whether `key` has a value that is not blank.
fn has(key: &str) -> Result<bool, String> {
    let out = git(&["config", "--get", key]);
    match &out {
        Ok(o) if o.status.success() => Ok(!String::from_utf8_lossy(&o.stdout).trim().is_empty()),
        Ok(o) if o.status.code() == Some(1) => Ok(false),
        _ => Err(said(out)),
    }
}

/// The name and GitHub noreply address of the `gh` login, when they can be read.
fn gh_identity() -> Option<(String, String)> {
    let out = gh::run_gh_for(
        &gh::program(),
        &["api", "user", "--hostname", "github.com"],
        &AtomicBool::new(false),
        GH_WAIT,
    )
    .ok()?;
    let user: serde_json::Value = serde_json::from_str(&out).ok()?;
    let id = user["id"].as_u64()?;
    let login = one_line(user["login"].as_str().filter(|l| !l.is_empty())?);
    let name = user["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .map_or_else(|| login.clone(), one_line);
    Some((name, format!("{id}+{login}@users.noreply.github.com")))
}

/// What is wrong with git's author identity: none when git makes one as configured.
fn identity() -> Option<Problem> {
    let refused = accepts(&[]).err()?;
    let (name, email) = match (has("user.name"), has("user.email")) {
        (Ok(name), Ok(email)) => (name, email),
        (Err(line), _) | (_, Err(line)) => return Some(Problem::IdentityRefused(line)),
    };
    if name && email {
        return Some(Problem::IdentityRefused(refused));
    }
    let proposal = gh_identity();
    let proposed = proposal.is_some();
    let (n, e) = proposal.unwrap_or_else(|| ("Your Name".into(), "you@example.com".into()));
    let (name, email) = ((!name).then_some(n), (!email).then_some(e));
    let set: Vec<String> = keys(&name, &email)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    Some(match accepts(&set) {
        Ok(()) => Problem::Identity {
            name,
            email,
            proposed,
        },
        Err(line) => Problem::IdentityRefused(line),
    })
}

/// Issue 1894: put what is wrong with git's author identity into `problems`, before the items of
/// XDG_RUNTIME_DIR, whose question speaks of the lines above it. Nothing is looked at when git
/// itself is already listed.
pub fn add_identity(problems: &mut Vec<Problem>) {
    if problems.iter().any(|p| match p {
        Problem::Git(_) => true,
        // git is a stub that opens Apple's installer: it is not run (Issue 2531).
        Problem::CommandLineTools(names) => names.iter().any(|n| n == "git"),
        _ => false,
    }) {
        return;
    }
    let Some(found) = identity() else {
        return;
    };
    let at = problems
        .iter()
        .position(|p| matches!(p, Problem::Runtime | Problem::RuntimeOpen(..)))
        .unwrap_or(problems.len());
    problems.insert(at, found);
}

/// Issue 1894: when `problems` proposes the missing identity, ask once and, after a yes only, set
/// each missing key in git's global configuration. Not asked where an `includeIf` is configured:
/// a global value could win over a folder's own identity.
pub fn offer_identity(
    problems: &[Problem],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Offer {
    let Some((name, email)) = problems.iter().find_map(|p| match p {
        Problem::Identity {
            name,
            email,
            proposed: true,
        } => Some((name, email)),
        _ => None,
    }) else {
        return Offer::Continue;
    };
    let conditional = git(&["config", "--includes", "--get-regexp", "^includeif\\."]);
    if !conditional.is_ok_and(|o| o.status.code() == Some(1)) {
        return Offer::Continue;
    }
    let what: Vec<String> = keys(name, email)
        .map(|(k, v)| format!("{k} to {}", quote(v)))
        .collect();
    let _ = write!(
        out,
        "makiba up: set git's global {}? [y/N] ",
        what.join(" and ")
    );
    let _ = out.flush();
    let mut answer = String::new();
    match input.read_line(&mut answer) {
        Ok(0) => {
            let _ = writeln!(out);
            return Offer::Continue;
        }
        Ok(_) if answer.trim().eq_ignore_ascii_case("y") => {}
        _ => return Offer::Continue,
    }
    for (key, value) in keys(name, email) {
        let set = git(&["config", "--global", key, value]);
        if !set.as_ref().is_ok_and(|o| o.status.success()) {
            let _ = writeln!(
                err,
                "makiba up: cannot set git's identity: {}",
                one_line(&said(set))
            );
            return Offer::Stop;
        }
    }
    if let Err(line) = accepts(&[]) {
        let _ = writeln!(
            err,
            "makiba up: git still cannot make a commit identity: {}",
            one_line(&line)
        );
        return Offer::Stop;
    }
    let _ = writeln!(out, "makiba up: git's global configuration now has them.");
    let _ = out.flush();
    Offer::Continue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_family_comes_from_id_and_id_like() {
        assert_eq!(
            family_of("NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n"),
            Family::Debian { ubuntu: true }
        );
        assert_eq!(
            family_of("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n"),
            Family::Debian { ubuntu: true }
        );
        assert_eq!(family_of("ID=debian\n"), Family::Debian { ubuntu: false });
        assert_eq!(
            family_of("ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n"),
            Family::Fedora
        );
        assert_eq!(family_of("ID=fedora\n"), Family::Fedora);
        assert_eq!(family_of("ID=endeavouros\nID_LIKE=arch\n"), Family::Arch);
        assert_eq!(family_of("ID=alpine\n"), Family::Other);
        assert_eq!(family_of(""), Family::Other);
    }

    #[test]
    fn each_family_has_its_install_line() {
        let all = ["gh", "ssh-keygen", "python3", "bwrap", "socat", "sha256sum"];
        let deb = Family::Debian { ubuntu: false };
        assert_eq!(
            install_line(deb, &all),
            "sudo apt-get update && sudo apt-get install -y gh openssh-client python3 bubblewrap socat coreutils"
        );
        assert_eq!(
            install_line(Family::Fedora, &all),
            "sudo dnf install -y gh openssh-clients python3 bubblewrap socat coreutils"
        );
        assert_eq!(
            install_line(Family::Arch, &all),
            "sudo pacman -S --needed github-cli openssh python bubblewrap socat coreutils"
        );
        assert_eq!(
            install_line(Family::Mac, &["gh", "python3", "sha256sum"]),
            "brew install gh python coreutils"
        );
        assert_eq!(
            install_line(Family::Other, &["curl", "bwrap"]),
            "install curl bubblewrap with your system's package manager"
        );
        assert_eq!(
            git_line(deb),
            "sudo apt-get update && sudo apt-get install -y git"
        );
        assert!(git_line(Family::Debian { ubuntu: true }).contains("ppa:git-core/ppa"));
    }

    #[test]
    fn a_path_in_a_command_is_one_shell_word() {
        assert_eq!(quote("/run/a b"), "'/run/a b'");
        assert_eq!(quote("/x/it's $HOME"), r"'/x/it'\''s $HOME'");
        let open = Problem::RuntimeOpen(PathBuf::from("/r/a 'b' $c"), true);
        assert_eq!(
            lines(Family::Other, &[open])[1],
            r"- XDG_RUNTIME_DIR is not a folder only you can read: chmod 700 '/r/a '\''b'\'' $c'"
        );
    }

    #[test]
    fn nothing_wrong_prints_nothing() {
        assert!(lines(Family::Other, &[]).is_empty());
    }
}
