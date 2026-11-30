//! Issue 700 (follow-up of Issue 673): a `makiba up` whose own hard link did not put the approval
//! key in place, because another call's link came first, says that another call made the key; it
//! says "created" only when its own link went in.
//!
//! The race is made certain with a stand-in `ssh-keygen` first on `PATH`: asked to make a key, it
//! first makes one with the system's `ssh-keygen` beside the test and links it to the key's place
//! (the other call's link), then runs the system's `ssh-keygen` as asked. Any other call goes
//! straight to the system's. `claude` and the base's client are stand-in scripts; the base is the
//! stand-in (`MAKIBA_BASE=stub`). Only the key step's lines and the key file are asserted.

mod common;

use common::makibad;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The allowed-signers line's head (docs/design/acceptance-approval.md section 3).
const SIGNER: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ";

fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

fn script(path: &Path, body: &str) {
    common::exe::write(path, format!("#!/bin/sh\n{body}\n"));
}

/// The system's `ssh-keygen`, by absolute path.
fn system_keygen() -> PathBuf {
    for d in ["/usr/bin", "/bin", "/usr/local/bin"] {
        let p = Path::new(d).join("ssh-keygen");
        if p.exists() {
            return p;
        }
    }
    panic!("no ssh-keygen in /usr/bin, /bin or /usr/local/bin");
}

/// The public half of the private key at `path`: its type and base64, without the comment.
fn public_of(path: &Path) -> String {
    let out = Command::new(system_keygen())
        .arg("-y")
        .arg("-f")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "ssh-keygen -y: {}", said(&out));
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let root = common::exe::private_folder("up-lost-race-");
        let s = Setup { root };
        let bin = s.path("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("claude"), &format!("echo '{}'", in_range()));
        script(&bin.join("hc"), "exit 0");
        let real = system_keygen();
        let key = s.key();
        let other = s.path("other.key");
        // Asked to make a key (`-t`), the other call's key is linked in first.
        script(
            &bin.join("ssh-keygen"),
            &format!(
                "case \" $* \" in\n\
                 *\" -t \"*)\n\
                 if [ ! -e '{key}' ]; then\n\
                 '{real}' -q -t ed25519 -N '' -C other -f '{other}' </dev/null || exit 9\n\
                 rm -f '{other}.pub'\n\
                 ln '{other}' '{key}' || exit 9\n\
                 fi\n\
                 ;;\n\
                 esac\n\
                 exec '{real}' \"$@\"",
                key = key.display(),
                real = real.display(),
                other = other.display(),
            ),
        );
        s
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn key(&self) -> PathBuf {
        self.path("config/makiba/approval.key")
    }

    /// `makiba up --no-secretary` from a login shell of this root, on the stand-in base.
    fn up(&self) -> Output {
        let mut c = makibad::up(self.root.path());
        c.arg("--no-secretary");
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .stdin(Stdio::null());
        c.output().unwrap()
    }
}

impl Drop for Setup {
    /// A `makibad` that an `up` started is ended here.
    fn drop(&mut self) {
        let pid: Option<i32> = fs::read_to_string(self.path("state/makiba/makibad.lock"))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        if let Some(pid) = pid {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn an_up_whose_link_came_second_says_another_call_made_the_key() {
    let s = Setup::new();
    let out = s.up();
    let said = said(&out);
    assert!(out.status.success(), "{said}");
    let key = s.key();
    // The key in place is the other call's: the stand-in's side file is the same file.
    let other = s.path("other.key");
    assert!(other.exists(), "the stand-in made no key: {said}");
    assert_eq!(
        fs::read(&key).unwrap(),
        fs::read(&other).unwrap(),
        "the key in place is not the other call's: {said}"
    );
    let lines: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    let made_by_another = format!(
        "approval key: {} (made by another call); its line for .github/acceptance-approvers: \
         {SIGNER}{}",
        key.display(),
        public_of(&key)
    );
    assert!(
        lines.contains(&made_by_another.as_str()),
        "no line {made_by_another:?}: {said}"
    );
    assert!(
        !said.contains("(created)"),
        "the up whose link came second says it created the key: {said}"
    );
    let staging = s.path("config/makiba/approval.key.new");
    assert!(
        !staging.exists() || fs::read_dir(&staging).unwrap().count() == 0,
        "a copy of the key is left in {}",
        staging.display()
    );
}
