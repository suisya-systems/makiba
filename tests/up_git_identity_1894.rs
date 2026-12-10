//! Issue 1894: `makiba up` finds a missing git author identity before any work starts, lists it
//! with the lines that set it (the GitHub noreply address of the `gh` login where that can be
//! read), and writes git's global configuration only after the person's yes.
//!
//! `up` runs as a child with a cleared environment, the host's git, a stand-in `gh` and a home of
//! the test's own. There is no `claude`, so `up` itself ends with a failure after the questions.

mod common;

use common::makibad;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Output, Stdio};

const ITEM: &str =
    "- git has no author identity, so a worker's commit would stop; set it with these lines:";
const REFUSED: &str = "- git cannot make a commit identity: ";
const QUESTION: &str = "[y/N] ";
const NAME_LINE: &str = "    git config --global user.name 'Octo Cat'";
const EMAIL_LINE: &str = "    git config --global user.email '123+octo@users.noreply.github.com'";
const WRITTEN: &str = "makiba up: git's global configuration now has them.";
const USER: &str = r#"{"id":123,"login":"octo","name":"Octo Cat"}"#;

struct Host {
    root: PathBuf,
}

impl Host {
    /// A host whose `gh api user` prints `user`, or fails when there is none.
    fn new(user: Option<&str>) -> Host {
        let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let h = Host { root };
        for d in ["bin", "home", "config", "state", "run"] {
            fs::create_dir_all(h.path(d)).unwrap();
        }
        fs::set_permissions(h.path("run"), fs::Permissions::from_mode(0o700)).unwrap(); // not an executable: a folder
        let api = match user {
            Some(json) => format!("echo '{json}'"),
            None => "exit 1".into(),
        };
        common::exe::write(
            &h.path("bin/gh"),
            format!("#!/bin/sh\ncase \"$1 $2\" in 'api user') {api};; esac\n"),
        );
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|d| d.join("git"))
            .find(|p| p.is_file())
            .expect("no git on PATH");
        std::os::unix::fs::symlink(git, h.path("bin/git")).unwrap();
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    fn write(&self, file: &str, body: &str) {
        fs::write(self.path("home").join(file), body).unwrap();
    }

    fn gitconfig(&self) -> Option<String> {
        fs::read_to_string(self.path("home/.gitconfig")).ok()
    }

    /// `up` with `input` on stdin, then end of input.
    fn up(&self, input: &str, extra: &[(&str, &str)]) -> Output {
        let mut c = makibad::up(&self.root);
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_RUNTIME_DIR", self.path("run"));
        for (k, v) in extra {
            c.env(k, v);
        }
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        // `up` may end before it reads (no question): a closed pipe is not an error here.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn has_line(o: &Output, line: &str) -> bool {
    stdout(o).lines().any(|l| l == line)
}

#[test]
fn a_yes_sets_the_listed_identity_and_the_next_up_says_nothing() {
    let h = Host::new(Some(USER));
    let out = h.up("y\n", &[]);
    let said = stdout(&out);
    assert!(
        said.contains(&format!("{ITEM}\n{NAME_LINE}\n{EMAIL_LINE}\n")),
        "{said}"
    );
    assert!(
        said.contains(
            "makiba up: set git's global user.name to 'Octo Cat' and user.email to \
             '123+octo@users.noreply.github.com'? [y/N] "
        ),
        "{said}"
    );
    assert!(said.contains(WRITTEN), "{said}");
    let config = h.gitconfig().expect("no .gitconfig was written");
    assert!(config.contains("name = Octo Cat"), "{config}");
    assert!(
        config.contains("email = 123+octo@users.noreply.github.com"),
        "{config}"
    );

    let again = stdout(&h.up("", &[]));
    assert!(!again.contains(ITEM), "{again}");
    assert!(!again.contains(QUESTION), "{again}");
}

#[test]
fn without_a_yes_nothing_is_written() {
    for input in ["n\n", "\n", ""] {
        let h = Host::new(Some(USER));
        let out = h.up(input, &[]);
        let said = stdout(&out);
        assert!(has_line(&out, ITEM), "{said}");
        assert!(said.contains(QUESTION), "{said}");
        assert!(!said.contains(WRITTEN), "{said}");
        assert_eq!(h.gitconfig(), None, "{input:?}: {said}");
    }
}

#[test]
fn a_configured_identity_gets_no_item_and_no_question() {
    let h = Host::new(Some(USER));
    let config = "[user]\n\tname = Kept\n\temail = kept@example.com\n";
    h.write(".gitconfig", config);
    let said = stdout(&h.up("y\n", &[]));
    assert!(!said.contains("identity"), "{said}");
    assert!(!said.contains(QUESTION), "{said}");
    assert_eq!(h.gitconfig().as_deref(), Some(config));
}

#[test]
fn only_the_missing_key_is_listed_and_set() {
    let h = Host::new(Some(USER));
    h.write(".gitconfig", "[user]\n\tname = Kept\n");
    let out = h.up("y\n", &[]);
    let said = stdout(&out);
    assert!(has_line(&out, EMAIL_LINE), "{said}");
    assert!(!said.contains("config --global user.name"), "{said}");
    assert!(
        said.contains(
            "makiba up: set git's global user.email to \
             '123+octo@users.noreply.github.com'? [y/N] "
        ),
        "{said}"
    );
    let config = h.gitconfig().unwrap();
    assert!(config.contains("name = Kept"), "{config}");
    assert!(!config.contains("Octo Cat"), "{config}");
    assert!(config.contains("123+octo@"), "{config}");
}

#[test]
fn variables_of_this_shell_alone_are_not_an_identity() {
    let h = Host::new(Some(USER));
    let out = h.up(
        "",
        &[
            ("GIT_AUTHOR_NAME", "a"),
            ("GIT_AUTHOR_EMAIL", "a@example.com"),
            ("GIT_COMMITTER_NAME", "a"),
            ("GIT_COMMITTER_EMAIL", "a@example.com"),
        ],
    );
    assert!(has_line(&out, ITEM), "{}", stdout(&out));
}

#[test]
fn a_gh_that_cannot_be_read_gives_placeholders_and_no_question() {
    let h = Host::new(None);
    let out = h.up("y\n", &[]);
    let said = stdout(&out);
    assert!(
        has_line(&out, "    git config --global user.name 'Your Name'"),
        "{said}"
    );
    assert!(
        has_line(&out, "    git config --global user.email 'you@example.com'"),
        "{said}"
    );
    assert!(!said.contains(QUESTION), "{said}");
    assert_eq!(h.gitconfig(), None);
}

#[test]
fn a_conditional_include_gives_the_lines_and_no_question() {
    let h = Host::new(Some(USER));
    let config = "[include]\n\tpath = more\n";
    h.write(".gitconfig", config);
    h.write("more", "[includeIf \"gitdir:/nowhere/\"]\n\tpath = work\n");
    let out = h.up("y\n", &[]);
    let said = stdout(&out);
    assert!(has_line(&out, NAME_LINE), "{said}");
    assert!(!said.contains(QUESTION), "{said}");
    assert_eq!(h.gitconfig().as_deref(), Some(config));
}

#[test]
fn an_identity_git_refuses_is_said_and_left_as_it_is() {
    // A refused name alone, and beside a missing email.
    for config in [
        "[user]\n\tname = <>\n\temail = kept@example.com\n",
        "[user]\n\tname = <>\n",
    ] {
        let h = Host::new(Some(USER));
        h.write(".gitconfig", config);
        let said = stdout(&h.up("y\n", &[]));
        assert!(said.contains(REFUSED), "{said}");
        assert!(!said.contains("git config --global"), "{said}");
        assert!(!said.contains(QUESTION), "{said}");
        assert_eq!(h.gitconfig().as_deref(), Some(config));
    }
    // A proposed name git refuses.
    let h = Host::new(Some(r#"{"id":123,"login":"octo","name":"<>"}"#));
    let said = stdout(&h.up("y\n", &[]));
    assert!(said.contains(REFUSED), "{said}");
    assert!(!said.contains(QUESTION), "{said}");
    assert_eq!(h.gitconfig(), None);
}

#[test]
fn a_write_that_does_not_mend_the_identity_stops_up() {
    // An include after the section the value is written into supplies a blank name, which wins.
    let h = Host::new(Some(USER));
    h.write(
        ".gitconfig",
        "[user]\n\temail = kept@example.com\n[include]\n\tpath = blank\n",
    );
    h.write("blank", "[user]\n\tname = \"\"\n");
    let out = h.up("y\n", &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("makiba up: git still cannot make a commit identity: "),
        "{}",
        stderr(&out)
    );
    assert!(!stdout(&out).contains(WRITTEN), "{}", stdout(&out));
}

#[test]
fn a_failed_write_is_said_and_stops_up() {
    let h = Host::new(Some(USER));
    h.write(".gitconfig.lock", "");
    let out = h.up("y\n", &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("makiba up: cannot set git's identity: "),
        "{}",
        stderr(&out)
    );
    assert_eq!(h.gitconfig(), None);
}
