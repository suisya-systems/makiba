//! Issue 1919: with neither `XDG_RUNTIME_DIR` nor `MAKIBA_DOOR` set, `makibad` has no place for
//! its door, so `makiba up` and `makiba base upgrade` refuse before the base is started or
//! stopped. Before, `up` started the base first and failed only at `makibad`'s start, which left a
//! core at a place a later shell with the variable set does not look at.
//!
//! `claude` and the base's program (`HC_BIN`) are stand-in scripts; the latter records each call
//! and fails `server start`, so an `up` that reaches the start ends there. Every folder is a
//! temporary one, and every child runs with its root as the current folder.

mod common;

use common::makibad;
use makiba::spec::ErrorKind;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// What `claude --version` prints for the lowest supported version.
fn in_range() -> String {
    let (a, b, c) = makiba::agents::version::LOWEST;
    format!("{a}.{b}.{c} (Claude Code)")
}

/// The start of the refusal's words after `makiba: denied: `.
const REFUSAL: &str = "neither XDG_RUNTIME_DIR nor MAKIBA_DOOR is set, so makibad would have no \
                       place for its door; the base and makibad were not started.";

fn text(o: &Output) -> String {
    format!(
        "code: {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

struct Host {
    root: tempfile::TempDir,
}

impl Host {
    fn new() -> Host {
        let root = tempfile::tempdir().unwrap();
        let h = Host { root };
        for d in ["bin", "home", "config", "state"] {
            fs::create_dir_all(h.path(d)).unwrap();
        }
        common::exe::write(
            &h.path("bin/claude"),
            format!("#!/bin/sh\necho '{}'\n", in_range()),
        );
        common::exe::write(
            &h.path("bin/hc"),
            format!(
                "#!/bin/sh\necho \"CALL $*\" >> '{}'\n\
                 [ \"$1 $2\" = 'server start' ] && {{ echo 'stand-in: no start' >&2; exit 1; }}\n\
                 exit 0\n",
                h.path("hc.rec").display()
            ),
        );
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    /// The environment every run gets: this root's folders, no `SHELL` (nothing is asked), a
    /// session of this test's own.
    fn base_env(&self, c: &mut Command) {
        c.env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("HC_BIN", self.path("bin/hc"))
            .env(
                "MAKIBA_BASE_SESSION",
                format!("t1919-{}", std::process::id()),
            )
            .env("MAKIBA_PORT", "0")
            .current_dir(self.root.path())
            .stdin(Stdio::null());
    }

    /// `makiba up` with `extra` added to the environment.
    fn up(&self, extra: &[(&str, &str)]) -> Output {
        let mut c = makibad::up(self.root.path());
        c.with(|c| self.base_env(c));
        c.env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()));
        for (k, v) in extra {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    /// `makiba base upgrade` with neither variable set: `XDG_RUNTIME_DIR` empty, which counts as
    /// unset, and which puts the verb's session lock (`${XDG_RUNTIME_DIR:-/tmp}/...`, taken before
    /// its checks) in this root, the current folder, rather than in `/tmp`.
    fn base_upgrade(&self) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["base", "upgrade"]);
        self.base_env(&mut c);
        c.env("XDG_RUNTIME_DIR", "");
        c.env(makibad::KNOWLEDGE_ENV, makibad::knowledge(self.root.path()));
        c.output().unwrap()
    }

    /// The base program's recorded calls.
    fn calls(&self) -> String {
        fs::read_to_string(self.path("hc.rec")).unwrap_or_default()
    }
}

fn refused(o: &Output, verb: &str) -> bool {
    let err = String::from_utf8_lossy(&o.stderr);
    err.contains(&format!("makiba: denied: {REFUSAL}"))
        && err.contains(&format!(
            "then open a new login shell and run makiba {verb} again from there: export \
             XDG_RUNTIME_DIR=\"$HOME/.makiba-run\" and mkdir -p -m 700 \"$XDG_RUNTIME_DIR\""
        ))
}

/// A refused `up` started nothing and left no ledger, kept failure record or person key.
fn left_nothing(h: &Host, o: &Output) {
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{}",
        text(o)
    );
    assert!(refused(o, "up"), "{}", text(o));
    assert!(
        !h.calls().contains("server start"),
        "the base was started: {}\n{}",
        h.calls(),
        text(o)
    );
    let state = h.path("state/makiba");
    assert!(!state.exists(), "{} was made\n{}", state.display(), text(o));
    let key = h.path("config/makiba/person.key");
    assert!(!key.exists(), "{} was made\n{}", key.display(), text(o));
}

#[test]
fn up_without_a_door_place_starts_nothing_and_up_with_it_goes_on() {
    // Empty values count as unset, each in a fresh home.
    for extra in [
        &[][..],
        &[("XDG_RUNTIME_DIR", "")][..],
        &[("MAKIBA_DOOR", "")][..],
    ] {
        let h = Host::new();
        let out = h.up(extra);
        left_nothing(&h, &out);
    }

    // The comment's order: first `up` without the variable, then `up` with it, in one home.
    let h = Host::new();
    let first = h.up(&[]);
    left_nothing(&h, &first);
    let run = h.path("run");
    fs::create_dir_all(&run).unwrap();
    let run = run.display().to_string();
    let second = h.up(&[("XDG_RUNTIME_DIR", &run), ("MAKIBA_DOOR", "none")]);
    assert!(!refused(&second, "up"), "{}", text(&second));
    assert!(
        h.calls().contains("CALL server start"),
        "the base was not started: {}\n{}",
        h.calls(),
        text(&second)
    );
}

#[test]
fn base_upgrade_without_a_door_place_refuses_before_anything() {
    let h = Host::new();
    let out = h.base_upgrade();
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{}",
        text(&out)
    );
    assert!(refused(&out, "base upgrade"), "{}", text(&out));
    assert_eq!(h.calls(), "", "{}", text(&out));
    let base = h.path("state/makiba/base");
    assert!(
        !base.exists(),
        "{} was made\n{}",
        base.display(),
        text(&out)
    );
}
