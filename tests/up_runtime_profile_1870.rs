//! Issue 1870: when neither XDG_RUNTIME_DIR nor MAKIBA_DOOR is set, `makiba up` asks one
//! `[y/N]` before anything changes: make `~/.makiba-run` with mode 700 and add the two lines of
//! the list to the login profile the person's shell reads (bash: the first of `~/.bash_profile`,
//! `~/.bash_login`, `~/.profile` that exists, else `~/.profile`; zsh: `${ZDOTDIR:-$HOME}/.zprofile`;
//! other shells: no offer). After a yes `up` stops before taking anything and exits 1 with no
//! failure recorded; on no or end of input nothing changes. The append is newline-safe and done in
//! one write, a non-regular file is refused, and a profile that already holds the export line is
//! not offered again.
//!
//! `up` runs as a child with a cleared environment, a `PATH` of the test's own (no `claude`), and
//! a home of the test's own.

mod common;

use common::makibad;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const EXPORT: &str = "export XDG_RUNTIME_DIR=\"$HOME/.makiba-run\"";
const MKDIR: &str = "mkdir -p -m 700 \"$XDG_RUNTIME_DIR\"";
const QUESTION: &str = "[y/N] ";
/// A hang watchdog only: every run is expected to end well before it.
const WATCHDOG: Duration = Duration::from_secs(120);

/// What one run of `up` gave.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn text(&self) -> String {
        format!(
            "code: {:?}\nstdout:\n{}\nstderr:\n{}",
            self.code, self.stdout, self.stderr
        )
    }

    fn asked(&self) -> bool {
        self.stdout.contains(QUESTION)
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

    fn home(&self, p: &str) -> PathBuf {
        self.path("home").join(p)
    }

    /// `makiba up` with only this host's folders, `SHELL=shell` and `extra` in its environment.
    fn command(&self, shell: &str, extra: &[(&str, &Path)]) -> makibad::Makibad {
        let mut c = makibad::up(&self.root);
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SHELL", shell);
        for (k, v) in extra {
            c.env(k, v);
        }
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// `up` with `input` on stdin (`None`: stdin closed at once, end of input).
    fn up(&self, shell: &str, extra: &[(&str, &Path)], input: Option<&str>) -> Run {
        let mut child = self.command(shell, extra).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if let Some(text) = input {
            // `up` may end before it reads (no question): a closed pipe is not an error here.
            let _ = stdin.write_all(text.as_bytes());
        }
        drop(stdin);
        let out = reader(child.stdout.take().unwrap());
        let err = reader(child.stderr.take().unwrap());
        let code = wait(&mut child);
        Run {
            code,
            stdout: out.join().unwrap(),
            stderr: err.join().unwrap(),
        }
    }

    /// `up` answered `y`, after `meanwhile` ran while the question waited.
    fn up_changed_while_asked(&self, meanwhile: impl FnOnce()) -> Run {
        let mut child = self.command("/bin/bash", &[]).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let err = reader(child.stderr.take().unwrap());
        let mut seen = Vec::new();
        let start = Instant::now();
        while !String::from_utf8_lossy(&seen).contains(QUESTION) {
            assert!(
                start.elapsed() < WATCHDOG,
                "no question: {}",
                String::from_utf8_lossy(&seen)
            );
            let mut buf = [0u8; 4096];
            let n = stdout.read(&mut buf).unwrap();
            assert!(
                n > 0,
                "stdout ended before the question: {}",
                String::from_utf8_lossy(&seen)
            );
            seen.extend_from_slice(&buf[..n]);
        }
        meanwhile();
        stdin.write_all(b"y\n").unwrap();
        drop(stdin);
        let rest = reader(stdout);
        let code = wait(&mut child);
        Run {
            code,
            stdout: format!("{}{}", String::from_utf8_lossy(&seen), rest.join().unwrap()),
            stderr: err.join().unwrap(),
        }
    }

    /// Every file and folder under `home`, by path.
    fn home_files(&self) -> Vec<PathBuf> {
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                out.push(p.clone());
                if p.is_dir() && !p.is_symlink() {
                    walk(&p, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.path("home"), &mut out);
        out.sort();
        out
    }

    /// Nothing under the state folder: no ledger, no kept failure.
    fn state_is_empty(&self) -> bool {
        fs::read_dir(self.path("state")).unwrap().next().is_none()
    }
}

fn reader(mut r: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut s = Vec::new();
        let _ = r.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    })
}

/// The child's exit code, waited on with a hang watchdog.
fn wait(child: &mut Child) -> Option<i32> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if start.elapsed() > WATCHDOG {
            let _ = child.kill();
            panic!("makiba up did not end");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn lines_added() -> String {
    format!("{EXPORT}\n{MKDIR}\n")
}

fn mkfifo(p: &Path) {
    let out = Command::new("mkfifo").arg(p).output().unwrap();
    assert!(out.status.success(), "mkfifo: {out:?}");
}

/// The line that says the profile now sets the variable, and stops.
fn now_sets(profile: &Path) -> String {
    format!(
        "makiba up: {} now sets XDG_RUNTIME_DIR. Open a new login shell, or run . '{}' in this one, then makiba up again.",
        profile.display(),
        profile.display()
    )
}

#[test]
fn a_yes_makes_the_folder_and_adds_the_two_lines_then_up_stops_unrecorded() {
    let h = Host::new();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    let profile = h.home(".profile");
    assert!(
        out.stdout.contains(&format!(
            "makiba up: make ~/.makiba-run (mode 700) and add the two lines above to {}? [y/N] ",
            profile.display()
        )),
        "{}",
        out.text()
    );
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert!(out.stdout.contains(&now_sets(&profile)), "{}", out.text());
    assert_eq!(fs::read_to_string(&profile).unwrap(), lines_added());
    let run = h.home(".makiba-run");
    assert!(fs::symlink_metadata(&run).unwrap().is_dir());
    assert_eq!(mode(&run), 0o700);
    // Nothing after the stop ran: no claude refusal, no ledger, no kept failure.
    assert!(!out.stderr.contains("claude"), "{}", out.text());
    assert!(
        !out.stderr.contains("makiba: unavailable"),
        "{}",
        out.text()
    );
    assert!(h.state_is_empty(), "{}", out.text());
    assert_eq!(h.home_files(), vec![run, profile]);
}

#[test]
fn bash_takes_the_first_login_profile_that_exists() {
    let h = Host::new();
    fs::write(h.home(".bash_login"), "L=1\n").unwrap();
    fs::write(h.home(".profile"), "P=1\n").unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert_eq!(
        fs::read_to_string(h.home(".bash_login")).unwrap(),
        format!("L=1\n{}", lines_added())
    );
    assert_eq!(fs::read_to_string(h.home(".profile")).unwrap(), "P=1\n");

    let h = Host::new();
    fs::write(h.home(".bash_profile"), "B=1\n").unwrap();
    fs::write(h.home(".bash_login"), "L=1\n").unwrap();
    let out = h.up("/usr/bin/bash", &[], Some("Y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert_eq!(
        fs::read_to_string(h.home(".bash_profile")).unwrap(),
        format!("B=1\n{}", lines_added())
    );
    assert_eq!(fs::read_to_string(h.home(".bash_login")).unwrap(), "L=1\n");
}

#[test]
fn a_profile_without_a_final_newline_gets_one_before_the_lines() {
    let h = Host::new();
    fs::write(h.home(".profile"), "PATH=x").unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert_eq!(
        fs::read_to_string(h.home(".profile")).unwrap(),
        format!("PATH=x\n{}", lines_added())
    );

    let h = Host::new();
    fs::write(h.home(".profile"), "PATH=x\n").unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert_eq!(
        fs::read_to_string(h.home(".profile")).unwrap(),
        format!("PATH=x\n{}", lines_added())
    );
}

/// The variable a real login shell of `shell` has with this home (and `zdotdir`).
fn login_shell_sees(shell: &str, home: &Path, zdotdir: Option<&Path>) -> String {
    let mut c = Command::new(shell);
    c.env_clear().env("HOME", home);
    if let Some(z) = zdotdir {
        c.env("ZDOTDIR", z);
    }
    let out = c
        .args(["-l", "-c", "printf %s \"$XDG_RUNTIME_DIR\""])
        .current_dir(home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{shell} -l: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn found(program: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin", "/usr/local/bin"]
        .iter()
        .map(|d| Path::new(d).join(program))
        .find(|p| p.exists())
}

#[test]
fn the_profile_written_is_the_one_a_login_shell_reads() {
    let bash = found("bash").expect("bash");
    let h = Host::new();
    fs::write(h.home(".bash_login"), "L=1\n").unwrap();
    let out = h.up(bash.to_str().unwrap(), &[], Some("y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    let home = h.path("home");
    assert_eq!(
        login_shell_sees(bash.to_str().unwrap(), &home, None),
        home.join(".makiba-run").display().to_string()
    );

    let Some(zsh) = found("zsh") else {
        println!("skipped: no zsh on this host");
        return;
    };
    let h = Host::new();
    let zdot = h.path("zdot");
    fs::create_dir_all(&zdot).unwrap();
    let out = h.up(zsh.to_str().unwrap(), &[("ZDOTDIR", &zdot)], Some("y\n"));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert_eq!(
        fs::read_to_string(zdot.join(".zprofile")).unwrap(),
        lines_added()
    );
    assert!(!h.home(".zprofile").exists());
    let home = h.path("home");
    assert_eq!(
        login_shell_sees(zsh.to_str().unwrap(), &home, Some(&zdot)),
        home.join(".makiba-run").display().to_string()
    );
}

#[test]
fn no_or_end_of_input_changes_nothing_and_up_goes_on() {
    for input in [Some("n\n"), Some("\n"), None] {
        let h = Host::new();
        let out = h.up("/bin/bash", &[], input);
        assert!(out.asked(), "{input:?}: {}", out.text());
        assert_ne!(out.code, Some(0), "{}", out.text());
        // up went on to the refusal it gives today: claude is missing.
        assert!(
            out.stderr.contains("cannot run `claude --version`"),
            "{input:?}: {}",
            out.text()
        );
        assert!(!out.stdout.contains("now sets"), "{}", out.text());
        assert_eq!(h.home_files(), Vec::<PathBuf>::new(), "{input:?}");
    }
}

#[test]
fn a_profile_that_holds_the_export_line_is_not_offered_again() {
    // The folder is there.
    let h = Host::new();
    let profile = h.home(".profile");
    let body = format!("A=1\n{EXPORT}\n");
    fs::write(&profile, &body).unwrap();
    fs::create_dir(h.home(".makiba-run")).unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert!(!out.asked(), "{}", out.text());
    let p = profile.display();
    assert!(out.stdout.contains(&format!(
        "makiba up: {p} already holds the line {EXPORT}, but this shell does not have the variable: open a new login shell, or run . '{p}' in this one. If it is still unset there, something in {p} skips or undoes that line: edit it by hand."
    )), "{}", out.text());
    assert_eq!(fs::read_to_string(&profile).unwrap(), body);

    // The folder is missing: the line names the mkdir, and makes nothing.
    let h = Host::new();
    let profile = h.home(".profile");
    fs::write(&profile, &body).unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert!(!out.asked(), "{}", out.text());
    let p = profile.display();
    assert!(out.stdout.contains(&format!(
        "makiba up: {p} already holds the line {EXPORT}, but this shell does not have the variable: run mkdir -p -m 700 ~/.makiba-run, then open a new login shell, or run . '{p}' in this one. If it is still unset there, something in {p} skips or undoes that line: edit it by hand."
    )), "{}", out.text());
    assert_eq!(fs::read_to_string(&profile).unwrap(), body);
    assert!(!h.home(".makiba-run").exists());

    // A line that does not run (a false conditional, a later unset) is still found, and the
    // words say what to do if the variable stays unset.
    for body in [
        format!("if false; then\n  {EXPORT}\nfi\n"),
        format!("{EXPORT}\nunset XDG_RUNTIME_DIR\n"),
    ] {
        let h = Host::new();
        let profile = h.home(".profile");
        fs::write(&profile, &body).unwrap();
        let out = h.up("/bin/bash", &[], Some("y\n"));
        assert!(!out.asked(), "{}", out.text());
        assert!(
            out.stdout
                .contains("skips or undoes that line: edit it by hand."),
            "{}",
            out.text()
        );
        assert_eq!(fs::read_to_string(&profile).unwrap(), body);
    }
}

#[test]
fn a_runtime_path_that_is_not_a_folder_of_yours_is_named_before_anything() {
    let words = "makiba up: ~/.makiba-run is there and is not a folder of yours: remove or rename it, then run makiba up again";
    // A regular file, with the export line already in the profile: the folder is said first.
    let h = Host::new();
    let body = format!("{EXPORT}\n");
    fs::write(h.home(".profile"), &body).unwrap();
    fs::write(h.home(".makiba-run"), "x").unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert!(!out.asked(), "{}", out.text());
    assert!(out.stdout.contains(words), "{}", out.text());
    assert!(!out.stdout.contains("already holds"), "{}", out.text());
    assert_eq!(fs::read_to_string(h.home(".profile")).unwrap(), body);

    // A symlink to a folder.
    let h = Host::new();
    let target = h.path("target");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, h.home(".makiba-run")).unwrap();
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert!(!out.asked(), "{}", out.text());
    assert!(out.stdout.contains(words), "{}", out.text());
    assert!(!h.home(".profile").exists());
}

#[test]
fn a_profile_that_is_not_a_regular_file_is_refused_without_a_hang() {
    let h = Host::new();
    let profile = h.home(".profile");
    mkfifo(&profile);
    let out = h.up("/bin/bash", &[], Some("y\n"));
    assert!(!out.asked(), "{}", out.text());
    assert!(
        out.stdout.contains(&format!(
            "makiba up: {} is not a regular file: add the two lines above yourself",
            profile.display()
        )),
        "{}",
        out.text()
    );
    assert!(
        fs::symlink_metadata(&profile)
            .unwrap()
            .file_type()
            .is_fifo()
    );
    assert!(!h.home(".makiba-run").exists());
}

#[test]
fn a_path_changed_while_the_question_waits_is_not_followed() {
    // The folder becomes a symlink to another folder: that folder keeps its mode, and the profile
    // is not written.
    let h = Host::new();
    let target = h.path("target");
    fs::create_dir(&target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap(); // not an executable: a folder
    let link = h.home(".makiba-run");
    let out = h.up_changed_while_asked(|| std::os::unix::fs::symlink(&target, &link).unwrap());
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert!(
        out.stderr
            .contains("makiba up: cannot make ~/.makiba-run: "),
        "{}",
        out.text()
    );
    assert_eq!(mode(&target), 0o755);
    assert!(!h.home(".profile").exists());
    assert!(h.state_is_empty());

    // The profile becomes a FIFO: refused, no hang, still a FIFO.
    let h = Host::new();
    let profile = h.home(".profile");
    let out = h.up_changed_while_asked(|| mkfifo(&profile));
    assert_eq!(out.code, Some(1), "{}", out.text());
    assert!(
        out.stderr.contains(&format!(
            "makiba up: cannot add the lines to {}: ",
            profile.display()
        )),
        "{}",
        out.text()
    );
    assert!(
        fs::symlink_metadata(&profile)
            .unwrap()
            .file_type()
            .is_fifo()
    );
    assert!(h.state_is_empty());
}

#[test]
fn another_shell_gets_no_offer() {
    for shell in ["/usr/bin/fish", ""] {
        let h = Host::new();
        let out = h.up(shell, &[], Some("y\n"));
        assert!(!out.asked(), "{shell}: {}", out.text());
        assert!(
            out.stdout
                .contains("- XDG_RUNTIME_DIR is not set: add these two lines to your shell's login profile, then open a new shell and run makiba up again from there:"),
            "{}",
            out.text()
        );
        assert_eq!(h.home_files(), Vec::<PathBuf>::new(), "{shell}");
    }
}
