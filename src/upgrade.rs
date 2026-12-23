//! `makiba upgrade [--version X.Y.Z]` (Issue 1431, spec section 12): one command takes a release of
//! makiba. It runs locally from the person's login shell, with the refusals of `up` and `down`.
//!
//! The steps, by the names its messages use: `install` (the carried `scripts/install.sh`, with all
//! its checks, into a staging folder beside the installed file), `down`, `replace` (one rename),
//! `check` (`--version`), `up` (by the new file), and the running `makibad`'s build commit. The
//! download comes before `down`, so a refused release leaves the organization running.
//!
//! From a program the base starts (the screen's exec, a base terminal: only the base's variables,
//! Issue 1583) nothing is done here: the door verb `upgrade`, which takes the person key, has
//! `makibad` start the run (`--request`) with its own environment, that of the login shell that
//! ran `up`, so every refusal above holds for the run as it is. The command waits for the run's
//! result in `<state>/upgrade/<id>.json`. That run refuses before `down` what it could not
//! finish: a release not newer than both the running and the installed makiba, and one whose own
//! `--preflight` fails (the programs `up` needs, the ledger, the base's release). After `down` it
//! starts the old makiba again when that is what is at the path.

use crate::spec::ErrorKind;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const INSTALLER: &str = include_str!("../scripts/install.sh");

type Failure = (ErrorKind, String);

/// The folder of the results of the runs `makibad` starts, in the state folder.
pub(crate) const RESULTS: &str = "upgrade";
/// What those runs write, in the state folder.
pub(crate) const LOG: &str = "upgrade.log";
/// How long the install step of such a run may take.
const INSTALL: Duration = Duration::from_secs(300);
/// How long the staged file's `--preflight` may take.
const PREFLIGHT: Duration = Duration::from_secs(60);
/// How long the command waits for the run's result.
const WAIT: Duration = Duration::from_secs(600);
/// How long the command waits for the run to write that it started before it says that it still
/// waits.
const QUIET: Duration = Duration::from_secs(30);
/// How old a result is before a later run removes it: far past `WAIT`.
const KEPT: Duration = Duration::from_secs(3600);

/// What `makibad` gives the run it starts (Issue 1583).
#[derive(Debug, Default)]
struct Request {
    /// The id of the request.
    id: String,
    /// The digest of the executable that `makibad` runs.
    running: Option<String>,
    /// The version of that `makibad`.
    running_version: Option<String>,
}

/// Whether `v` is a release's version: `X.Y.Z` of ASCII digits.
pub(crate) fn is_version(v: &str) -> bool {
    parse(v).is_some()
}

/// Whether the release `release` is no newer than `than`, both versions: false when either is
/// not one (Issue 1588).
pub(crate) fn not_newer(release: &str, than: &str) -> bool {
    matches!((parse(release), parse(than)), (Some(new), Some(old)) if new <= old)
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.split('.').map(|p| {
        (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<u64>().ok())
            .flatten()
    });
    let out = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(out)
}

/// The `bin` folder of `file` when upgrade may replace it: a makiba installed as `DIR/bin/makiba`.
/// The lock on that folder is held by every upgrade of the file.
pub(crate) fn installed_bin(file: &Path) -> Option<&Path> {
    file.parent()
        .filter(|d| d.ends_with("bin") && file.ends_with("makiba"))
}

/// The first line of `text` that says something.
fn first_line(text: &[u8]) -> String {
    String::from_utf8_lossy(text)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it said nothing")
        .to_string()
}

/// Run `cmd` with its output in `dir` for at most `limit`, ending its process group at the limit:
/// its status (`None` when it was ended), standard output and standard error.
fn bounded(
    cmd: &mut Command,
    dir: &Path,
    limit: Duration,
) -> std::io::Result<(Option<ExitStatus>, Vec<u8>, Vec<u8>)> {
    let (out, err) = (dir.join("stdout"), dir.join("stderr"));
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(File::create(&out)?)
        .stderr(File::create(&err)?)
        .process_group(0)
        .spawn()?;
    let until = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if Instant::now() >= until {
            // SAFETY: kill(2) of the process group this function made for its own child, which
            // is not reaped yet, so its id is not reused.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            child.wait()?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok((
        status,
        fs::read(&out).unwrap_or_default(),
        fs::read(&err).unwrap_or_default(),
    ))
}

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

/// Run `<file> <verb>` and pass on what it wrote once it ended: that text when it succeeded, its
/// first line when it did not. It writes to a file in staging:
/// `down` and `up` panic on a closed standard output, and a program `up` leaves running would keep
/// a pipe open.
fn verb(file: &Path, verb: &str, staging: &Path) -> Result<String, String> {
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
            Ok(String::from_utf8_lossy(&text).into_owned())
        }
        Ok(_) => {
            let _ = std::io::stderr().write_all(&text);
            // `up` says where it stands before the line that refuses.
            let text = String::from_utf8_lossy(&text);
            let said = text.lines().find(|l| l.starts_with("makiba: "));
            Err(said.map_or_else(|| first_line(text.as_bytes()), str::to_string))
        }
        Err(e) => {
            let cause = format!("cannot run {}: {e}", file.display());
            let _ = writeln!(std::io::stderr(), "{cause}");
            Err(cause)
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

/// The lock on `bin`: the one `makibad` took and handed over as the standard input of the run it
/// started, else taken here. Held until the verb ends, on the folder itself so that no lock file is
/// left in it. Every program the verb starts gets a null standard input, so none of them (a
/// `makibad` above all) keeps it.
fn lock(bin: &Path, handed: bool) -> std::io::Result<Result<Option<File>, TryLockError>> {
    if handed {
        let folder = fs::metadata(bin)?;
        if let Ok(input) = std::io::stdin().as_fd().try_clone_to_owned() {
            let input = File::from(input);
            if input
                .metadata()
                .is_ok_and(|i| (i.dev(), i.ino()) == (folder.dev(), folder.ino()))
            {
                // The folder on stdin proves nothing by itself: locking through it succeeds only
                // where its own open file holds the lock, or nobody does. The lock stays with
                // stdin when this duplicate closes.
                return Ok(input.try_lock().map(|()| None));
            }
        }
    }
    let file = File::open(bin)?;
    Ok(file.try_lock().map(|()| Some(file)))
}

/// What every upgrade needs before it changes anything, a result included: no agent's variable, a
/// file it may replace, and the lock of that file.
struct Held {
    file: PathBuf,
    _lock: Option<File>,
}

fn hold(handed: bool) -> Result<Held, Failure> {
    let unavailable = |m: String| (ErrorKind::Unavailable, m);
    if let Some(v) = crate::up::agent_variable() {
        return Err((
            ErrorKind::Denied,
            crate::up::agent_refusal(
                "makiba upgrade",
                format!("{v} is set: run `makiba upgrade` from the person's login shell"),
            ),
        ));
    }
    let file = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| unavailable(format!("cannot find makiba: {e}; nothing changed")))?;
    let at = file.display();
    let bin = installed_bin(&file).ok_or_else(|| {
        unavailable(format!(
            "upgrade replaces only a makiba installed as DIR/bin/makiba, and this one is \
             {at}; nothing changed"
        ))
    })?;
    let held = match lock(bin, handed)
        .map_err(|e| unavailable(not_installed(&file, &format!(": cannot open bin: {e}"))))?
    {
        Ok(held) => held,
        Err(TryLockError::WouldBlock) => {
            return Err((
                ErrorKind::Conflict,
                format!("another makiba upgrade of {at} runs; wait for it to end; nothing changed"),
            ));
        }
        Err(TryLockError::Error(e)) => {
            return Err(unavailable(not_installed(
                &file,
                &format!(": cannot lock: {e}"),
            )));
        }
    };
    Ok(Held { file, _lock: held })
}

/// The message of a failure before `down`.
fn not_installed(file: &Path, cause: &str) -> String {
    let at = file.display();
    let run = crate::shell::word(&at.to_string());
    format!(
        "upgrade stopped at the install step{cause}; makiba was not stopped and {at} is \
         unchanged; run {run} upgrade again"
    )
}

/// What the run `makibad` started refuses before it stops anything: `Ok(false)` when the release
/// is what runs already.
fn may_replace(
    file: &Path,
    staged: &Path,
    version: &str,
    request: &Request,
    staging: &Path,
) -> Result<bool, Failure> {
    let refused = |m: String| {
        (
            ErrorKind::Unavailable,
            format!("{m}; makiba was not stopped"),
        )
    };
    let same = fs::read(staged).ok() == fs::read(file).ok();
    let digest = File::open(file)
        .ok()
        .and_then(|mut f| crate::build::hash(&mut f).ok());
    if same && request.running.is_some() && request.running == digest {
        return Ok(false);
    }
    let installed = Command::new(file)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    for (what, has) in [
        ("running", request.running_version.as_deref()),
        ("installed", installed.strip_prefix("makiba ")),
    ] {
        let Some((has, then)) = has.and_then(|h| Some((h, parse(h)?))) else {
            return Err(refused(format!(
                "the version of the {what} makiba is not known"
            )));
        };
        if parse(version).is_none_or(|new| new <= then) {
            return Err(refused(format!(
                "release {version} is not newer than the {what} makiba {has}"
            )));
        }
    }
    let (status, _, err) = bounded(
        Command::new(staged).args(["upgrade", "--preflight"]),
        staging,
        PREFLIGHT,
    )
    .map_err(|e| refused(format!("release {version} could not be checked: {e}")))?;
    match status.map(|s| s.code()) {
        Some(Some(0)) => Ok(true),
        // An unknown argument: a release made before the check.
        Some(Some(2)) => Err(refused(format!(
            "release {version} cannot be checked from here; run makiba upgrade from a login shell"
        ))),
        Some(_) => {
            let said = first_line(&err);
            Err(refused(format!(
                "release {version} cannot be started: {}",
                said.strip_prefix("makiba: ").unwrap_or(&said)
            )))
        }
        None => Err(refused(format!(
            "the check of release {version} did not end in {} s",
            PREFLIGHT.as_secs()
        ))),
    }
}

/// `up` with the old file after a failed step, so that the work `down` stopped comes back.
fn back_up(file: &Path, staging: &Path, why: String) -> Failure {
    let said = match verb(file, "up", staging) {
        Ok(_) => "the old makiba runs again".to_string(),
        Err(e) => format!("then the old makiba did not start either ({e}): makiba is down"),
    };
    (ErrorKind::Unavailable, format!("{why}; {said}"))
}

/// The upgrade itself, from the person's login shell, or (with `request`) from `makibad`.
fn run(release: Option<&str>, request: Option<&Request>, held: &Held) -> Result<String, Failure> {
    let unavailable = |m: String| (ErrorKind::Unavailable, m);
    let requested = request.is_some();
    let file = held.file.clone();
    let at = file.display();
    // The same file as one shell word, for the commands the person copies.
    let run = crate::shell::word(&at.to_string());
    let bin = installed_bin(&file).ok_or_else(|| unavailable(format!("{at} is not in bin")))?;
    let not_installed = |cause: String| not_installed(&file, &cause);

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
    fs::write(&script, INSTALLER).map_err(|e| unavailable(not_installed(format!(": {e}"))))?;
    // `makibad`'s run keeps the installer's cause for its one line, and ends it at a limit.
    let (status, stdout, cause) = if requested {
        let (status, stdout, stderr) = bounded(&mut cmd, &staging.dir, INSTALL)
            .map_err(|e| unavailable(not_installed(format!(": {e}"))))?;
        let _ = std::io::stderr().write_all(&stderr);
        let cause = match status {
            Some(_) => first_line(&stderr),
            None => format!("it did not end in {} s", INSTALL.as_secs()),
        };
        (status, stdout, format!(": {cause}"))
    } else {
        let out = cmd
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| unavailable(not_installed(format!(": {e}"))))?;
        (Some(out.status), out.stdout, String::new())
    };
    if !status.is_some_and(|s| s.success()) {
        let kind = if status.and_then(|s| s.code()) == Some(2) {
            ErrorKind::Usage
        } else {
            ErrorKind::Unavailable
        };
        return Err((kind, not_installed(cause)));
    }
    // install.sh prints it only after it compared it with the manifest's version.
    let said = String::from_utf8_lossy(&stdout);
    let want = said.lines().next().unwrap_or_default();
    let version = want.strip_prefix("makiba ").unwrap_or(want);
    let staged = staging.dir.join("bin/makiba");
    if let Some(request) = request
        && !may_replace(&file, &staged, version, request, &staging.dir)?
    {
        return Ok(format!(
            "makiba: {version} is what runs already; nothing was stopped"
        ));
    }
    let old_version = if requested {
        Command::new(&file)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };

    // down
    if let Err(cause) = verb(&file, "down", &staging.dir) {
        if requested {
            let why = format!("upgrade stopped at the down step: {cause}; {at} is unchanged");
            return Err(back_up(&file, &staging.dir, why));
        }
        return Err(unavailable(format!(
            "upgrade stopped at the down step; {at} is unchanged; run {run} up"
        )));
    }

    // replace
    let old = staging.dir.join("makiba");
    let kept = |step: &str, cause: String| {
        format!("upgrade stopped at the {step} step: {cause}; the old makiba is kept at {at}")
    };
    // The old file is at the path: `makibad`'s run starts it, the person is told to.
    let stays = |staging: &Path, why: String| {
        if requested {
            back_up(&file, staging, why)
        } else {
            unavailable(format!("{why}; run {run} up"))
        }
    };
    if let Err(e) = fs::hard_link(&file, &old).and_then(|()| fs::rename(&staged, &file)) {
        return Err(stays(&staging.dir, kept("replace", e.to_string())));
    }

    // check
    if let Err(cause) = check(&file, want) {
        if fs::rename(&old, &file).is_ok() {
            // Started by `makibad`'s run only once it answers as it did before.
            if requested && let Err(back) = check(&file, &old_version) {
                return Err(unavailable(format!(
                    "{}, but {back}: nothing was started and makiba is down",
                    kept("check", cause)
                )));
            }
            return Err(stays(&staging.dir, kept("check", cause)));
        }
        staging.keep = true;
        return Err(unavailable(format!(
            "upgrade stopped at the check step: {cause}; the old makiba could not be put back at \
             {at} and is kept at {}; move it there, then run {run} up",
            old.display()
        )));
    }
    say(&format!("makiba: {version} installed at {at}"));

    // up: not beside a makibad started meanwhile, which may run the old file. `up` accepts one,
    // healthy or stalled, so after it only the line that it started makibad itself is a success.
    let meanwhile = || {
        unavailable(format!(
            "makiba {version} is installed at {at}, but a makibad was started meanwhile; run {run} \
             down, then {run} up"
        ))
    };
    if crate::up::daemon_running(&crate::daemon::state_dir()).unwrap_or(false) {
        return Err(meanwhile());
    }
    let said = match verb(&file, "up", &staging.dir) {
        Ok(said) => said,
        Err(cause) if requested => {
            return Err(unavailable(format!(
                "makiba {version} is installed at {at}, but upgrade stopped at the up step: \
                 {cause}; makiba is down; run {run} up from a login shell"
            )));
        }
        Err(_) => {
            return Err(unavailable(format!(
                "makiba {version} is installed at {at}, but upgrade stopped at the up step; do \
                 what the line above says, then run {run} up"
            )));
        }
    };
    if !said.lines().any(|l| l == crate::up::STARTED) {
        return Err(meanwhile());
    }
    match build_line(&file) {
        Some(line) => {
            say(&line);
            Ok(format!("makiba: {version} installed at {at} and started"))
        }
        None => Err(unavailable(format!(
            "makiba {version} is installed and started, but its build could not be read; run {run} \
             status"
        ))),
    }
}

/// `--preflight`, run by the staged file with its own pins: what its `up` needs is there.
fn preflight() -> Result<(), Failure> {
    let unavailable = |m: String| (ErrorKind::Unavailable, m);
    if let Some(v) = crate::up::agent_variable() {
        let words = crate::up::agent_refusal("makiba upgrade", format!("{v} is set"));
        return Err((ErrorKind::Denied, words));
    }
    crate::up::check_claude()?;
    crate::up::check_git()?;
    crate::up::check_sandbox()?;
    let db = crate::daemon::state_dir().join("state.db");
    let ledger: i64 = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| {
            c.busy_timeout(Duration::from_secs(5))?;
            c.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
        })
        .map_err(|e| unavailable(format!("cannot read the ledger {}: {e}", db.display())))?;
    if ledger > crate::db::SCHEMA_VERSION {
        return Err(unavailable(format!(
            "the ledger is at version {ledger}, newer than version {}, which it knows",
            crate::db::SCHEMA_VERSION
        )));
    }
    // With the stand-in there is no core to read, as in `up`.
    if std::env::var("MAKIBA_BASE").as_deref() == Ok("stub") {
        return Ok(());
    }
    let session = crate::daemon::base_session();
    let pinned = crate::base::version::PINNED;
    let found =
        match crate::base::connect_session_for_start(&session, Duration::from_secs(10)).hello() {
            Ok(info) => info.version,
            Err(crate::base::BaseError::UnsupportedVersion { found, .. }) => found,
            Err(e) => {
                return Err(unavailable(format!(
                    "cannot read the version of the base of session {session}: {e}"
                )));
            }
        };
    if found != pinned {
        return Err(unavailable(format!(
            "it needs the base {pinned} and session {session} runs {found}: it needs `makiba base \
             upgrade`, which asks at a terminal"
        )));
    }
    Ok(())
}

/// One result of a run `makibad` started: `state` is `running`, `done` or `failed`. Written
/// beside and renamed over, so a reader sees a whole one.
pub(crate) fn write_result(
    results: &Path,
    id: &str,
    state: &str,
    kind: Option<ErrorKind>,
    line: &str,
) -> std::io::Result<()> {
    fs::create_dir_all(results)?;
    let record = json!({"state": state, "kind": kind.map(ErrorKind::as_str), "line": line});
    let beside = results.join(format!(".{id}.new"));
    let _ = fs::remove_file(&beside);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&beside)?
        .write_all(format!("{record}\n").as_bytes())?;
    fs::rename(&beside, results.join(format!("{id}.json")))
}

/// Remove the results older than `KEPT`: no command waits for them any more.
fn forget_old(results: &Path) {
    for entry in fs::read_dir(results).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > KEPT);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// One line, as the command prints and the result keeps it.
fn one_line(text: &str) -> String {
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `id` may name a result's file: letters, digits and `-` alone.
pub(crate) fn is_request_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The run `makibad` started: `run`, with its start and end written for the waiting command. A
/// call that may not run writes nothing: the result of its id may be another run's.
fn requested(release: Option<&str>, request: &Request) -> Result<(), Failure> {
    let id = &request.id;
    if !is_request_id(id) {
        return Err((
            ErrorKind::Usage,
            "the id of an upgrade is letters, digits and -".into(),
        ));
    }
    let held = hold(true)?;
    crate::daemon::crash::arm(&crate::daemon::state_dir());
    let results = crate::daemon::state_dir().join(RESULTS);
    forget_old(&results);
    write_result(&results, id, "running", None, "").map_err(|e| {
        (
            ErrorKind::Unavailable,
            format!("cannot write the result: {e}; nothing changed"),
        )
    })?;
    let ended = run(release, Some(request), &held);
    let written = match &ended {
        Ok(said) => write_result(&results, id, "done", None, said),
        Err((kind, message)) => {
            write_result(&results, id, "failed", Some(*kind), &one_line(message))
        }
    };
    if let Err(e) = written {
        let _ = writeln!(std::io::stderr(), "cannot write the result: {e}");
    }
    // The waiting command returns on the result, while this run still holds the lock.
    crate::daemon::crash::hold("upgrade_result");
    ended.map(|said| say(&said))
}

/// The answer the door kept with the request `idem`, if it kept one.
fn kept_answer(idem: &str) -> Option<Value> {
    let db = crate::daemon::state_dir().join("state.db");
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    c.busy_timeout(Duration::from_secs(5)).ok()?;
    let kept: Option<Option<String>> = c
        .query_row(
            "SELECT result_json FROM commands WHERE verb = 'upgrade' AND idem = ?1",
            [idem],
            |r| r.get(0),
        )
        .optional()
        .ok()?;
    serde_json::from_str(&kept??).ok()
}

/// Whether no one holds the lock of `bin`: the run has ended.
fn ended(bin: &Path) -> bool {
    File::open(bin).is_ok_and(|f| f.try_lock_shared().is_ok())
}

/// Wait for the result of the accepted run `answer` names.
fn wait(answer: &Value) -> Result<(), Failure> {
    let unavailable = |m: String| (ErrorKind::Unavailable, m);
    let path = |key: &str| {
        answer[key]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| unavailable(format!("the door's answer names no {key}: {answer}")))
    };
    let (record, bin, log) = (path("record")?, path("bin")?, path("log")?);
    let read = || -> Option<Value> { serde_json::from_slice(&fs::read(&record).ok()?).ok() };
    let started = Instant::now();
    let mut told = false;
    loop {
        let mut result = read();
        // The run holds the lock from before it starts until it ends (`makibad` hands it over), and
        // writes its first result before it changes anything. So only a free lock says that a run
        // without an end will write no more, however long it has been (Issue 2716). Read again
        // after the lock was seen free: the run may have written between.
        if result.as_ref().is_none_or(|r| r["state"] == "running") && ended(&bin) {
            result = read();
            let why = match &result {
                None => Some("did not start"),
                Some(r) if r["state"] == "running" => Some("ended without a result"),
                Some(_) => None,
            };
            if let Some(why) = why {
                return Err(unavailable(format!(
                    "the upgrade {why}; see {}",
                    log.display()
                )));
            }
        }
        match &result {
            Some(r) if r["state"] == "done" => {
                say(r["line"].as_str().unwrap_or_default());
                return Ok(());
            }
            Some(r) if r["state"] == "failed" => {
                let kind = ErrorKind::ALL
                    .iter()
                    .copied()
                    .find(|k| Some(k.as_str()) == r["kind"].as_str())
                    .unwrap_or(ErrorKind::Unavailable);
                return Err((kind, r["line"].as_str().unwrap_or_default().to_string()));
            }
            // On standard output: a failure's line stays the first on standard error.
            None if !told && started.elapsed() >= QUIET => {
                told = true;
                say(&format!(
                    "makiba: the upgrade has not started yet and is still waited for; see {}",
                    log.display()
                ));
            }
            _ => {}
        }
        if started.elapsed() >= WAIT {
            let s = WAIT.as_secs();
            let so_far = match result {
                Some(_) => format!("did not end in {s} s and may still run"),
                None => format!("has not started in {s} s and may still start"),
            };
            return Err(unavailable(format!(
                "the upgrade {so_far}; see {}",
                log.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// From a program the base starts, `variable` being the base's: ask `makibad` to upgrade, with the
/// person key, and wait.
fn ask(release: Option<&str>, variable: &str) -> Result<(), Failure> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let idem = format!("upgrade-{}-{nanos}", std::process::id());
    let args = release.map_or_else(|| json!({}), |v| json!({"version": v}));
    let answer = match crate::cli::ask_idem("upgrade", args, Some(&idem)) {
        Ok(a) => a,
        // Nothing was written to a door: nothing was asked.
        Err((_, message, false)) => {
            return Err((
                ErrorKind::Denied,
                format!(
                    "{variable} is set, where only the running makibad can upgrade, and {message}; \
                     run `makiba upgrade` from the person's login shell"
                ),
            ));
        }
        Err((kind, message, true)) => match kept_answer(&idem) {
            Some(kept) => kept,
            None => {
                return Err((
                    kind,
                    format!("{message}; it is not known whether an upgrade started"),
                ));
            }
        },
    };
    if answer["ok"] != json!(true) {
        let e = &answer["error"];
        let kind = ErrorKind::ALL
            .iter()
            .copied()
            .find(|k| Some(k.as_str()) == e["kind"].as_str())
            .unwrap_or(ErrorKind::Internal);
        return Err((kind, e["message"].as_str().unwrap_or_default().to_string()));
    }
    wait(&answer["result"])
}

/// How the verb ends: on failure one line on stderr, the first the screen reads.
fn finish(ended: Result<(), Failure>) -> ExitCode {
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err((kind, message)) => {
            let line = one_line(&message);
            let _ = writeln!(std::io::stderr(), "makiba: {}: {line}", kind.as_str());
            crate::cli::exit(kind.exit_code())
        }
    }
}

pub fn main(release: Option<&str>) -> ExitCode {
    // An agent's own variable refuses as before; the base's alone asks `makibad`.
    finish(match crate::up::agent_variable() {
        Some(v) if crate::up::claude_variable().is_none() => ask(release, &v),
        _ => hold(false).and_then(|held| run(release, None, &held).map(|_| ())),
    })
}

/// The two forms of `upgrade` that makiba runs itself (Issue 1583), matched before the person's
/// parser: `--request <id>` with what `makibad` gives its run, and `--preflight`, by which a staged
/// release says whether its `up` would find what it needs. `None` for any other command.
pub fn internal(args: &[String]) -> Option<ExitCode> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (request, mut rest) = match args.as_slice() {
        ["upgrade", "--preflight"] => (None, &[][..]),
        ["upgrade", "--request", id, rest @ ..] => (
            Some(Request {
                id: id.to_string(),
                ..Default::default()
            }),
            rest,
        ),
        _ => return None,
    };
    // The operator may not upgrade, by these forms either.
    if !matches!(crate::cli::acting_operator(), Ok(false)) {
        return Some(finish(Err((
            ErrorKind::Denied,
            "the operator may not upgrade: the person keeps it".into(),
        ))));
    }
    let Some(mut request) = request else {
        return Some(finish(preflight()));
    };
    let mut release = None;
    while let [flag, value, more @ ..] = rest {
        match *flag {
            "--running" => request.running = Some(value.to_string()),
            "--running-version" => request.running_version = Some(value.to_string()),
            "--version" => release = Some(*value),
            _ => break,
        }
        rest = more;
    }
    if !rest.is_empty() {
        return Some(finish(Err((
            ErrorKind::Usage,
            format!("bad arguments for upgrade: {}", rest.join(" ")),
        ))));
    }
    Some(finish(requested(release, &request)))
}
