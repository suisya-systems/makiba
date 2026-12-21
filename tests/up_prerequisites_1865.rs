//! Issue 1865: `makiba up` checks what section 1 of the start page needs and prints one list of
//! what is missing on this machine, each item with the line that installs or mends it on this
//! system. It only reads: nothing is installed, offered or written, and what `up` refuses stays
//! as before. A machine where nothing is missing gets no list.
//!
//! `up` runs as a child with a cleared environment and a `PATH` of the test's own, so the host
//! decides only which package manager the lines name (read here from `/etc/os-release`, as the
//! start page's systems name it).

mod common;

use common::makibad;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn text(o: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// This host's package manager, as the test reads it: (the install line's start, the family).
fn family() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        return ("brew install", "mac");
    }
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let mut ids = Vec::new();
    for line in release.lines() {
        if let Some((k, v)) = line.split_once('=')
            && (k == "ID" || k == "ID_LIKE")
        {
            let v = v.trim_matches(|c| c == '"' || c == '\'');
            ids.extend(v.split_whitespace().map(str::to_ascii_lowercase));
        }
    }
    let has = |n: &[&str]| ids.iter().any(|i| n.contains(&i.as_str()));
    if has(&["ubuntu"]) {
        ("sudo apt-get update && sudo apt-get install -y", "ubuntu")
    } else if has(&["debian"]) {
        ("sudo apt-get update && sudo apt-get install -y", "debian")
    } else if has(&["fedora", "rhel", "centos"]) {
        ("sudo dnf install -y", "fedora")
    } else if has(&["arch"]) {
        ("sudo pacman -S --needed", "arch")
    } else {
        ("install", "other")
    }
}

/// The package of `program` in `family`.
fn package(family: &str, program: &str) -> &'static str {
    match (program, family) {
        ("bwrap", _) => "bubblewrap",
        ("ssh-keygen", "fedora") => "openssh-clients",
        ("ssh-keygen", "arch" | "mac") => "openssh",
        ("ssh-keygen", _) => "openssh-client",
        ("sha256sum", _) => "coreutils",
        ("python3", "arch" | "mac") => "python",
        ("gh", "arch") => "github-cli",
        ("python3", _) => "python3",
        ("gh", _) => "gh",
        ("curl", _) => "curl",
        ("tar", _) => "tar",
        ("bash", _) => "bash",
        ("socat", _) => "socat",
        ("git", _) => "git",
        _ => panic!("no package for {program}"),
    }
}

/// The line that installs `programs` on this host.
fn install(programs: &[&str]) -> String {
    let (start, fam) = family();
    let pkgs: Vec<&str> = programs.iter().map(|p| package(fam, p)).collect();
    if fam == "other" {
        format!(
            "install {} with your system's package manager",
            pkgs.join(" ")
        )
    } else {
        format!("{start} {}", pkgs.join(" "))
    }
}

/// The line that installs gh on this host (Issue 1910): its own, not the distribution's package
/// everywhere.
fn gh_install() -> &'static str {
    match family().1 {
        "ubuntu" | "debian" => {
            "sudo apt-get update && sudo apt-get install -y ca-certificates wget && sudo mkdir -p -m 755 /etc/apt/keyrings /etc/apt/sources.list.d && k=$(mktemp) && wget -nv -O \"$k\" https://cli.github.com/packages/githubcli-archive-keyring.gpg && sudo install -m 644 \"$k\" /etc/apt/keyrings/githubcli-archive-keyring.gpg && rm -f \"$k\" && echo \"deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main\" | sudo tee /etc/apt/sources.list.d/github-cli.list >/dev/null && sudo chmod 644 /etc/apt/sources.list.d/github-cli.list && sudo apt-get update && sudo apt-get install -y gh"
        }
        "fedora" => "sudo dnf install -y gh && sudo dnf upgrade -y --refresh gh",
        "arch" => "sudo pacman -Syu --needed github-cli",
        "mac" => "brew install gh",
        _ => "install gh with your system's package manager",
    }
}

/// What `up` lists of Homebrew where `PATH` has no `brew` (Issue 2573): nothing off macOS; on
/// macOS what the machine's own `/opt/homebrew` and `/usr/local` decide, as the first with an
/// executable `bin/brew` is where it is installed. It comes first, before the other items.
fn brew_lines() -> Vec<String> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let found = ["/opt/homebrew", "/usr/local"].into_iter().find(|p| {
        fs::metadata(format!("{p}/bin/brew"))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    });
    match found {
        Some(p) => vec![
            format!("- Homebrew is installed at {p} but is not on your PATH, so the lines below do not find brew: add this line to your login profile (~/.zprofile for macOS's zsh), open a new terminal and run makiba up again:"),
            format!("    eval \"$('{p}/bin/brew' shellenv)\""),
        ],
        None => vec![
            "- Homebrew (the command brew) is not installed, and the lines below need it: install it as https://brew.sh says (it installs to /opt/homebrew on Apple silicon and to /usr/local on Intel), open a new terminal and run makiba up again".to_string(),
        ],
    }
}

/// A host of the test's own: `bin` (the whole `PATH`), `home`, and the config and state folders.
struct Host {
    root: PathBuf,
}

impl Host {
    fn new() -> Host {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let h = Host { root };
        for d in ["bin", "home", "config", "state"] {
            fs::create_dir_all(h.path(d)).unwrap();
        }
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn program(&self, name: &str, script: &str) {
        common::exe::write(
            &self.path(&format!("bin/{name}")),
            format!("#!/bin/sh\n{script}\n"),
        );
    }

    /// `makiba up` with only this host's folders and `extra` in its environment, stdin closed.
    fn up(&self, extra: &[(&str, &Path)]) -> Output {
        let mut c = makibad::up(&self.root);
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SHELL", "/bin/bash");
        for (k, v) in extra {
            c.env(k, v);
        }
        c.stdin(Stdio::null());
        c.output().unwrap()
    }

    /// Every file and folder under `home`, by path.
    fn home_files(&self) -> Vec<PathBuf> {
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                out.push(p.clone());
                if p.is_dir() {
                    walk(&p, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.path("home"), &mut out);
        out
    }
}

/// The lines of the list `up` printed: its heading and every line after it up to the first line
/// that is not an item or under one.
fn listed(o: &Output) -> Vec<String> {
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines = out.lines();
    let mut got = Vec::new();
    for l in lines.by_ref() {
        if l == "makiba up: missing on this machine:" {
            got.push(l.to_string());
            break;
        }
    }
    for l in lines {
        if l.starts_with("- ") || l.starts_with("    ") {
            got.push(l.to_string());
        } else {
            break;
        }
    }
    got
}

#[test]
fn every_missing_program_is_listed_once_with_its_install_line_and_nothing_is_written() {
    let h = Host::new();
    h.program("git", "echo 'git version 2.38.0'");

    let out = h.up(&[]);
    assert!(!out.status.success(), "{}", text(&out));
    // `up` still refuses where it refused before: claude is missing.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("cannot run `claude --version`"),
        "{}",
        text(&out)
    );

    let mut programs = vec!["curl", "tar", "bash", "python3", "ssh-keygen", "sha256sum"];
    if cfg!(target_os = "linux") {
        programs.extend(["bwrap", "socat"]);
    }
    let mut want = vec!["makiba up: missing on this machine:".to_string()];
    want.extend(brew_lines());
    want.extend([
        "- Claude Code (the command claude) is not installed: curl -fsSL https://claude.ai/install.sh | bash".to_string(),
        format!(
            "- the GitHub CLI (the command gh) is not installed: {}, then gh auth login",
            gh_install()
        ),
        format!(
            "- programs not found: {}: {}",
            programs.join(", "),
            install(&programs)
        ),
        "- XDG_RUNTIME_DIR is not set: add these two lines to your shell's login profile, then open a new shell and run makiba up again from there:".to_string(),
        "    export XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"".to_string(),
        "    mkdir -p -m 700 \"$XDG_RUNTIME_DIR\"".to_string(),
    ]);
    assert_eq!(listed(&out), want, "{}", text(&out));
    // Said once, before anything else of `up`.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.matches("missing on this machine").count(),
        1,
        "{stdout}"
    );
    assert!(
        stdout.starts_with("makiba up: missing on this machine:\n"),
        "{stdout}"
    );
    // Nothing was written in the home folder: no profile line, no runtime folder.
    assert_eq!(h.home_files(), Vec::<PathBuf>::new());
}

#[test]
fn each_found_problem_is_listed_with_its_own_remedy() {
    let h = Host::new();
    let (_, fam) = family();
    h.program("claude", "echo '0.0.1 (Claude Code)'");
    h.program("git", "echo 'git version 2.30.1'");
    h.program("gh", "exit 1");
    for p in [
        "curl",
        "tar",
        "bash",
        "python3",
        "ssh-keygen",
        "sha256sum",
        "socat",
    ] {
        h.program(p, "exit 0");
    }
    h.program("bwrap", "exit 1");
    // XDG_RUNTIME_DIR a folder of this user that others may read, named so that a shell would
    // split or expand it if it were not quoted.
    let runtime = h.path("run a 'b' $c");
    fs::create_dir_all(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap(); // not an executable: a folder

    let out = h.up(&[("XDG_RUNTIME_DIR", &runtime)]);
    assert!(!out.status.success(), "{}", text(&out));
    // The refusal is the one `up` gave before: claude is too old.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("below the lowest supported version"),
        "{}",
        text(&out)
    );

    let (a, b) = makiba::daemon::run_repo::GIT_LOWEST;
    // An Ubuntu takes the PPA only where its release's own git is below the floor (Issue 1893).
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let value = |key: &str| {
        release
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim_matches(|c| c == '"' || c == '\''))
    };
    let codename = value("UBUNTU_CODENAME").or_else(|| value("VERSION_CODENAME"));
    let git = if fam == "ubuntu" && matches!(codename, None | Some("focal" | "jammy")) {
        "sudo apt-get update && sudo apt-get install -y software-properties-common && sudo add-apt-repository -y ppa:git-core/ppa && sudo apt-get update && sudo apt-get install -y git".to_string()
    } else {
        install(&["git"])
    };
    let mut want = vec!["makiba up: missing on this machine:".to_string()];
    want.extend(brew_lines());
    want.extend([
        format!(
            "- Claude Code cannot be used (0.0.1 (Claude Code); makiba needs {}): claude update",
            makiba::agents::version::SUPPORTED
        ),
        format!("- git {a}.{b} or newer is needed (found: git version 2.30.1): {git}"),
        "- the GitHub CLI is not logged in: gh auth login".to_string(),
    ]);
    if cfg!(target_os = "linux") {
        want.push(
            "- bubblewrap cannot make a sandbox here, so the secretary and the workers cannot start. Let it make namespaces; this must succeed: bwrap --ro-bind / / --proc /proc --dev /dev --unshare-pid -- true".to_string(),
        );
    }
    let quoted = runtime.display().to_string().replace('\'', r"'\''");
    want.push(format!(
        "- XDG_RUNTIME_DIR is not a folder only you can read: chmod 700 '{quoted}'"
    ));
    assert_eq!(listed(&out), want, "{}", text(&out));
    // Nothing was mended: the folder keeps its mode.
    let mode = fs::metadata(&runtime).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
}

/// An ed25519 key made by the system's `ssh-keygen` at `path`, with no `.pub` left beside it.
fn make_key(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen: {}", text(&out));
    let _ = fs::remove_file(format!("{}.pub", path.display()));
}

#[test]
fn a_machine_with_nothing_missing_gets_no_list_and_up_runs_to_its_end() {
    // As tests/up_failure_stops.rs runs a clean `up`: a stand-in base and claude, an approval key
    // already made, and makibad's lock held so that `up` writes the ledger itself.
    let h = Host::new();
    h.program("claude", &format!("echo '{}'", in_range()));
    h.program("hc", "exit 0");
    h.program("gh", "exit 0");
    h.program("bwrap", "exit 0");
    h.program("socat", "exit 0");
    make_key(&h.path("config/makiba/approval.key"));
    // Issue 1894: a git author identity is one of the things not missing.
    fs::write(
        h.path("home/.gitconfig"),
        "[user]\n\tname = Test\n\temail = test@example.com\n",
    )
    .unwrap();
    let state = h.path("state/makiba");
    fs::create_dir_all(&state).unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(state.join("makibad.lock"))
        .unwrap();
    File::try_lock(&lock).unwrap();
    let runtime = h.path("run");
    fs::create_dir_all(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap(); // not an executable: a folder

    let mut c = makibad::up(&h.root);
    c.arg("--no-secretary");
    c.env_clear()
        .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&h.root))
        .env("PATH", format!("{}:/usr/bin:/bin", h.path("bin").display()))
        .env("HOME", h.path("home"))
        .env("XDG_CONFIG_HOME", h.path("config"))
        .env("XDG_STATE_HOME", h.path("state"))
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("HC_BIN", h.path("bin/hc"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0");
    c.stdin(Stdio::null());
    // The host's own programs stand where it lacks one, so the host decides nothing.
    for p in ["curl", "tar", "bash", "python3", "ssh-keygen", "sha256sum"] {
        let there = ["/usr/bin", "/bin"]
            .iter()
            .any(|d| Path::new(d).join(p).exists());
        if !there {
            h.program(p, "exit 0");
        }
    }
    let out = c.output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("missing on this machine"),
        "{}",
        text(&out)
    );
}
