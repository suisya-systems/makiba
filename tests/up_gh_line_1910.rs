//! Issue 1910: the gh the distribution packages on Debian and Ubuntu cannot log in by web browser.
//! The line `makiba up` prints for gh installs one that can, there from GitHub's own apt
//! repository, and a gh older than 2.87 is listed with that line by `up` and said by `doctor`,
//! logged in or not. A version that cannot be read is not called old.

mod common;

use common::makibad;
use common::stand_in;
use makiba::prereq::{Family, gh_line};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APT: &str = "sudo apt-get update && sudo apt-get install -y ca-certificates wget && sudo mkdir -p -m 755 /etc/apt/keyrings /etc/apt/sources.list.d && k=$(mktemp) && wget -nv -O \"$k\" https://cli.github.com/packages/githubcli-archive-keyring.gpg && sudo install -m 644 \"$k\" /etc/apt/keyrings/githubcli-archive-keyring.gpg && rm -f \"$k\" && echo \"deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main\" | sudo tee /etc/apt/sources.list.d/github-cli.list >/dev/null && sudo chmod 644 /etc/apt/sources.list.d/github-cli.list && sudo apt-get update && sudo apt-get install -y gh";
const DNF: &str = "sudo dnf install -y gh && sudo dnf upgrade -y --refresh gh";
const PACMAN: &str = "sudo pacman -Syu --needed github-cli";
const BREW: &str = "brew install gh";
const OTHER: &str = "install gh with your system's package manager";

const ITEM: &str = "- the GitHub CLI 2.87 or newer is needed to log in (found: ";
const NOBLE: &str = "gh version 2.45.0 (2025-07-18 Ubuntu 2.45.0-1ubuntu0.3)";

/// The gh line of this host, by `/etc/os-release` as the test reads it.
fn host_line() -> &'static str {
    if cfg!(target_os = "macos") {
        return BREW;
    }
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let ids: Vec<String> = release
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| *k == "ID" || *k == "ID_LIKE")
        .flat_map(|(_, v)| {
            v.trim_matches(|c| c == '"' || c == '\'')
                .split_whitespace()
                .map(str::to_ascii_lowercase)
        })
        .collect();
    let has = |n: &[&str]| ids.iter().any(|i| n.contains(&i.as_str()));
    if has(&["ubuntu", "debian"]) {
        APT
    } else if has(&["fedora", "rhel", "centos"]) {
        DNF
    } else if has(&["arch"]) {
        PACMAN
    } else {
        OTHER
    }
}

/// A host of the test's own: `bin` (the whole `PATH`), `home`, and the config and state folders.
struct Host {
    root: PathBuf,
}

impl Host {
    /// One whose gh says `version` and whose login holds when `logged_in`.
    fn with_gh(version: &str, logged_in: bool) -> Host {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let h = Host { root };
        for d in ["bin", "home", "config", "state"] {
            fs::create_dir_all(h.path(d)).unwrap();
        }
        let status = if logged_in { 0 } else { 1 };
        common::exe::write(
            &h.path("bin/gh"),
            format!(
                "#!/bin/sh\ncase \"$1\" in\n--version) echo '{version}'; echo 'https://github.com/cli/cli/releases' ;;\n*) exit {status} ;;\nesac\n"
            ),
        );
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    /// This host's folders, and nothing else, as the environment of `c`.
    fn sealed(&self, c: &mut Command) {
        c.env_clear()
            .env(stand_in::ENV.0, stand_in::ENV.1)
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SHELL", "/bin/bash")
            .current_dir(&self.root)
            .stdin(Stdio::null());
    }

    /// What `makiba up` printed. It stops later for what this host lacks.
    fn up(&self) -> String {
        let mut c = makibad::up(&self.root);
        c.with(|c| self.sealed(c));
        String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
    }

    /// What `makiba doctor` printed in `lang`.
    fn doctor(&self, lang: &str) -> String {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.arg("doctor");
        self.sealed(&mut c);
        let out = c.env("LANG", lang).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

/// The lines of `said` that speak of the GitHub CLI.
fn of_gh(said: &str) -> Vec<&str> {
    said.lines()
        .filter(|l| l.starts_with("- ") && l.contains("GitHub CLI"))
        .collect()
}

#[test]
fn each_family_has_its_gh_line() {
    for ubuntu in [false, true] {
        assert_eq!(gh_line(Family::Debian { ubuntu }), APT);
    }
    assert_eq!(gh_line(Family::Fedora), DNF);
    assert_eq!(gh_line(Family::Arch), PACMAN);
    assert_eq!(gh_line(Family::Mac), BREW);
    assert_eq!(gh_line(Family::Other), OTHER);
}

#[test]
fn up_lists_a_gh_too_old_to_log_in_once_with_the_line() {
    for (version, logged_in, then) in [
        (NOBLE, false, ", then gh auth login"),
        (NOBLE, true, ""),
        (
            "gh version 2.86.0 (2026-01-21)",
            false,
            ", then gh auth login",
        ),
    ] {
        let said = Host::with_gh(version, logged_in).up();
        let want = format!("{ITEM}{version}): {}{then}", host_line());
        assert_eq!(of_gh(&said), [want.as_str()], "{said}");
    }
}

#[test]
fn up_leaves_a_new_gh_and_an_unreadable_version_as_before() {
    for version in ["gh version 2.87.0 (2026-02-18)", "gh version DEV", ""] {
        let said = Host::with_gh(version, true).up();
        assert!(said.contains("missing on this machine"), "{said}");
        assert!(of_gh(&said).is_empty(), "{version}: {said}");
        let said = Host::with_gh(version, false).up();
        assert_eq!(
            of_gh(&said),
            ["- the GitHub CLI is not logged in: gh auth login"],
            "{version}: {said}"
        );
    }
}

/// The words of `makiba doctor` in `lang`.
fn word(lang: &str, key: &str) -> String {
    let file = format!("roles/locale/doctor/{lang}.tsv");
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(k, _)| *k == key)
        .unwrap_or_else(|| panic!("{lang}: no row {key}"))
        .1
        .to_string()
}

/// How many problems `said` counts, each with its mending.
fn problems(said: &str) -> usize {
    said.lines().filter(|l| l.starts_with("  -> ")).count()
}

#[test]
fn doctor_says_a_gh_too_old_to_log_in_as_one_problem() {
    let new = "gh version 2.87.0 (2026-02-18)";
    for (lang, locale) in [("en", "en_US.UTF-8"), ("ja", "ja_JP.UTF-8")] {
        let old_words = word(lang, "gh_old")
            .replace("{want}", "2.87")
            .replace("{found}", NOBLE);
        let item = format!("- {old_words}\n  -> {}\n", word(lang, "gh_old.fix"));
        let login = word(lang, "gh_login");
        for logged_in in [true, false] {
            let said = Host::with_gh(NOBLE, logged_in).doctor(locale);
            assert!(said.contains(&item), "{lang} {logged_in}: {said}");
            assert!(!said.contains(&login), "{lang} {logged_in}: {said}");
            assert!(!said.contains(['{', '}']), "{lang} {logged_in}: {said}");
            // The old gh is one problem: not logged in, it takes the login item's place.
            let before = Host::with_gh(new, logged_in).doctor(locale);
            let more = usize::from(logged_in);
            assert_eq!(
                problems(&said),
                problems(&before) + more,
                "{lang} {logged_in}: {said}\n{before}"
            );
        }
    }
}
