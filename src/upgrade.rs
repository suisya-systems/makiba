//! `makiba upgrade [--version X.Y.Z]` (Issue 1431, spec section 12): one command takes a release of
//! makiba. It runs locally from the person's login shell, with the refusals of `up` and `down`.
//!
//! The steps, by the names its messages use: `install` (the carried `scripts/install.sh`, with all
//! its checks, into a staging folder beside the installed file), `down`, `replace` (one rename),
//! `check` (`--version`), `up` (by the new file), and the running `makibad`'s build commit. The
//! download comes before `down`, so a refused release leaves the organization running.

use crate::spec::ErrorKind;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const INSTALLER: &str = include_str!("../scripts/install.sh");

type Failure = (ErrorKind, String);

/// Output errors are ignored: a closed output must not stop the verb between `down` and `up`.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The staging folder, removed when dropped unless it holds the only copy of the old file.
struct Staging {
    dir: PathBuf,
    keep: bool,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Run `<file> <verb>` and pass on what it wrote once it ended: that text when it succeeded. It
/// writes to a file in staging:
/// `down` and `up` panic on a closed standard output, and a program `up` leaves running would keep
/// a pipe open.
fn verb(file: &Path, verb: &str, staging: &Path) -> Option<String> {
    let path = staging.join("output");
    let ended = File::create(&path).and_then(|out| {
        Command::new(file)
            .arg(verb)
            .stdin(Stdio::null())
            .stderr(out.try_clone()?)
            .stdout(out)
            .status()
    });
    let text = fs::read(&path).unwrap_or_default();
    match ended {
        Ok(s) if s.success() => {
            let _ = std::io::stdout().write_all(&text);
            Some(String::from_utf8_lossy(&text).into_owned())
        }
        Ok(_) => {
            let _ = std::io::stderr().write_all(&text);
            None
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "cannot run {}: {e}", file.display());
            None
        }
    }
}

/// `<file> --version` prints `want`.
fn check(file: &Path, want: &str) -> Result<(), String> {
    let out = Command::new(file)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", file.display()))?;
    let found = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && found.trim() == want {
        Ok(())
    } else {
        Err(format!(
            "{} prints '{}', not '{want}'",
            file.display(),
            found.trim()
        ))
    }
}

/// The running `makibad`'s build commit as the new file reads it, in the words of `status`.
fn build_line(file: &Path) -> Option<String> {
    let out = Command::new(file)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    match v.get("makibad")?.get("build_commit")? {
        serde_json::Value::String(c) => Some(format!("build: {c}")),
        _ => Some("build: unknown (makibad has not recorded its commit)".into()),
    }
}

fn run(release: Option<&str>) -> Result<(), Failure> {
    let unavailable = |m: String| (ErrorKind::Unavailable, m);
    if let Some(v) = crate::up::agent_variable() {
        return Err((
            ErrorKind::Denied,
            format!("{v} is set: run `makiba upgrade` from the person's login shell"),
        ));
    }
    let file = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| unavailable(format!("cannot find makiba: {e}; nothing changed")))?;
    let at = file.display();
    let bin = file
        .parent()
        .filter(|d| d.ends_with("bin") && file.ends_with("makiba"))
        .ok_or_else(|| {
            unavailable(format!(
                "upgrade replaces only a makiba installed as DIR/bin/makiba, and this one is \
                 {at}; nothing changed"
            ))
        })?;
    let not_installed = |cause: String| {
        format!(
            "upgrade stopped at the install step{cause}; makiba was not stopped and {at} is \
             unchanged; run {at} upgrade again"
        )
    };
    // Held until the verb ends, on the folder itself so that no lock file is left in it.
    let lock = File::open(bin)
        .map_err(|e| unavailable(not_installed(format!(": cannot open bin: {e}"))))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err((
                ErrorKind::Conflict,
                format!("another makiba upgrade of {at} runs; wait for it to end; nothing changed"),
            ));
        }
        Err(TryLockError::Error(e)) => {
            return Err(unavailable(not_installed(format!(": cannot lock: {e}"))));
        }
    }

    // install
    let dir = bin.join(format!(".makiba-upgrade.{}", std::process::id()));
    fs::create_dir(&dir).map_err(|e| {
        unavailable(not_installed(format!(
            ": cannot make {}: {e}",
            dir.display()
        )))
    })?;
    let mut staging = Staging { dir, keep: false };
    let script = staging.dir.join("install.sh");
    let mut cmd = Command::new("sh");
    cmd.arg(&script).arg("--prefix").arg(&staging.dir);
    if let Some(v) = release {
        cmd.arg("--version").arg(v);
    }
    let out = fs::write(&script, INSTALLER)
        .and_then(|()| cmd.stdin(Stdio::null()).stderr(Stdio::inherit()).output())
        .map_err(|e| unavailable(not_installed(format!(": {e}"))))?;
    if !out.status.success() {
        let kind = if out.status.code() == Some(2) {
            ErrorKind::Usage
        } else {
            ErrorKind::Unavailable
        };
        return Err((kind, not_installed(String::new())));
    }
    // install.sh prints it only after it compared it with the manifest's version.
    let said = String::from_utf8_lossy(&out.stdout);
    let want = said.lines().next().unwrap_or_default();
    let version = want.strip_prefix("makiba ").unwrap_or(want);

    // down
    if verb(&file, "down", &staging.dir).is_none() {
        return Err(unavailable(format!(
            "upgrade stopped at the down step; {at} is unchanged; run {at} up"
        )));
    }

    // replace
    let old = staging.dir.join("makiba");
    let kept = |step: &str, cause: String| {
        unavailable(format!(
            "upgrade stopped at the {step} step: {cause}; the old makiba is kept at {at}; run {at} \
             up"
        ))
    };
    fs::hard_link(&file, &old)
        .and_then(|()| fs::rename(staging.dir.join("bin/makiba"), &file))
        .map_err(|e| kept("replace", e.to_string()))?;

    // check
    if let Err(cause) = check(&file, want) {
        if fs::rename(&old, &file).is_ok() {
            return Err(kept("check", cause));
        }
        staging.keep = true;
        return Err(unavailable(format!(
            "upgrade stopped at the check step: {cause}; the old makiba could not be put back at \
             {at} and is kept at {}; move it there, then run {at} up",
            old.display()
        )));
    }
    say(&format!("makiba: {version} installed at {at}"));

    // up: not beside a makibad started meanwhile, which may run the old file. `up` accepts one,
    // healthy or stalled, so after it only the line that it started makibad itself is a success.
    let meanwhile = || {
        unavailable(format!(
            "makiba {version} is installed at {at}, but a makibad was started meanwhile; run {at} \
             down, then {at} up"
        ))
    };
    if crate::up::daemon_running(&crate::daemon::state_dir()).unwrap_or(false) {
        return Err(meanwhile());
    }
    let Some(said) = verb(&file, "up", &staging.dir) else {
        return Err(unavailable(format!(
            "makiba {version} is installed at {at}, but upgrade stopped at the up step; do what \
             the line above says, then run {at} up"
        )));
    };
    if !said.lines().any(|l| l == crate::up::STARTED) {
        return Err(meanwhile());
    }
    match build_line(&file) {
        Some(line) => {
            say(&line);
            Ok(())
        }
        None => Err(unavailable(format!(
            "makiba {version} is installed and started, but its build could not be read; run {at} \
             status"
        ))),
    }
}

pub fn main(release: Option<&str>) -> ExitCode {
    match run(release) {
        Ok(()) => ExitCode::SUCCESS,
        Err((kind, message)) => {
            let _ = writeln!(std::io::stderr(), "makiba: {}: {message}", kind.as_str());
            crate::cli::exit(kind.exit_code())
        }
    }
}
