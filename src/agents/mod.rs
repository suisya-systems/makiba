//! Claude Code and the agents makiba launches. Everything that differs between agent programs
//! lives in one module per program behind the trait `Agent` (spec section 9). `fake` is the test
//! agent; `claude_code` is the interactive `claude` program.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

pub mod agent_shell;
pub mod claude_code;
pub mod codex;
pub mod fake;
pub mod person_grants;
pub mod read_scope;
pub mod tool_groups;
pub mod turn;
pub mod turn_state;
pub mod version;

/// Who an agent is for (spec section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Secretary,
    Worker,
    Curator,
    Person,
}

/// How an agent reaches the door (spec section 3): the address and the agent's token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorAccess {
    pub address: String,
    pub token: String,
}

pub struct AgentLaunch<'a> {
    pub role: Role,
    pub brief: Option<&'a str>,
    pub rules_file: &'a Path,
    pub settings_file: &'a Path,
    pub model: Option<&'a str>,
    pub resume: Option<&'a str>,
    pub door: &'a DoorAccess,
}

/// A startup dialog the agent is allowed to answer (spec section 7): it is recognized by all of
/// its option lines, each matched whole, and `choose` is the one of them to choose. `status` is
/// the message of the blocked permission status the base reports while it is shown (`None`: it
/// is shown with no status).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogPolicy {
    pub name: &'static str,
    pub options: &'static [&'static str],
    pub choose: &'static str,
    pub status: Option<&'static str>,
}

/// A permission prompt as `makiba answer` shows it: its text, and the keys that answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptView {
    pub text: String,
    pub yes_key: &'static str,
    pub no_key: &'static str,
}

/// What a task's settings file carries (spec section 9). M4 grows it for `claude_code`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskSettings {
    pub write_dirs: Vec<PathBuf>,
    /// Folders and files denied for read and write (M4-2): the base's socket and state folders,
    /// the person key file and `state.db`, resolved when the settings are written.
    pub deny_dirs: Vec<PathBuf>,
    pub deny_files: Vec<PathBuf>,
    /// Folders denied for write only: the share folder as resolved, whose entry point the role
    /// hooks run (the role's settings name only its default place).
    pub deny_write_dirs: Vec<PathBuf>,
    /// Files denied for write only: the worktree's `.mcp.json`, inside the write surface (Issue
    /// 137).
    pub deny_write_files: Vec<PathBuf>,
    /// The role whose `roles/<role>/settings.json` the file is written on top of (Issue 134).
    pub role: Option<Role>,
    /// `Some`: the strict network allow-list with exactly these hosts (Issue 244), and GitHub's
    /// hosts denied; `None`: the role's network as it is.
    pub allowed_hosts: Option<Vec<String>>,
}

/// The role files of `roles/`, carried in the binary: the rules and the settings (Issue 134).
fn role_files(role: Role) -> Option<(&'static str, &'static str)> {
    match role {
        Role::Worker => Some((
            include_str!("../../roles/worker/rules.md"),
            include_str!("../../roles/worker/settings.json"),
        )),
        Role::Secretary => Some((
            include_str!("../../roles/secretary/rules.md"),
            include_str!("../../roles/secretary/settings.json"),
        )),
        Role::Curator => Some((
            include_str!("../../roles/curator/rules.md"),
            include_str!("../../roles/curator/settings.json"),
        )),
        Role::Person => None,
    }
}

/// What a worker on macOS reads besides `roles/worker/rules.md` (Issue 2652). Measured on one Intel
/// Mac (macOS 26.7.5, Claude Code 2.1.354, git 2.50.1): in the worktree `git init` fails; under the
/// sandbox's `TMPDIR` (`/tmp/claude-501` there) `git init`, `git clone` and commits pass. That
/// `git clone` fails in the worktree is what the Issue saw with `--template=`.
///
/// Issue 2775: nor can a command use a local port there (`close_local_ports`), so the line says what
/// to do with a declared test that needs one.
const NEW_REPOSITORY_ON_MACOS: &str = "- On macOS: A new repository is made under `$TMPDIR`, \
    not in your worktree: in the worktree `git init` and `git clone` fail, because the sandbox \
    keeps a repository's hooks and config read-only, on purpose. `git init` and `git clone` under \
    `$TMPDIR` work. Your commands have no connection to launchd: `ssh`, git over ssh and programs \
    that ask the system for the account (Python's `pwd`) fail there. Report what you needed them \
    for; do not look for another way. Use no local port and no Unix socket in a command, and do \
    not try whether one works: makiba's settings close both, so take it that a test can neither listen \
    on 127.0.0.1 or any other address nor connect to another program there. Write a declared test \
    that needs one all the same, never one that skips itself or takes another branch because of \
    the sandbox, and let the system's own error show in its output. Run its cases that need none. \
    For each other case your \"test commit\" report names it and says that you saw it neither fail \
    nor pass, and why; that takes the place of the two runs of **Test first**, step 1. Before you \
    commit the change, ask the secretary for what CI's log says of those cases at the test commit: \
    a word that CI failed, makibad's too, is not enough, since that commit always fails there. Go \
    on only when they failed at the test's own assertion; with another cause, or no such log, \
    `report` `blocked`. Your done report names them again as not run here, so that the secretary \
    looks for them in CI's run at your head, which starts only after that report. `report` \
    `blocked` as well, naming the cases, before the test commit where no CI judges it, and when a \
    push is refused for a case that only wants a port.\n";

/// The rules of `role` as they are placed on macOS (`macos`) or elsewhere.
pub fn rules_for(role: Role, macos: bool) -> Option<Cow<'static, str>> {
    const AT: &str = "## Your worktree\n\n";
    let (rules, _) = role_files(role)?;
    Some(match role {
        Role::Worker if macos => rules
            .replacen(AT, &format!("{AT}{NEW_REPOSITORY_ON_MACOS}"), 1)
            .into(),
        _ => rules.into(),
    })
}

/// The rules of `role` as this system's agents read them.
fn rules_here(role: Role) -> Option<Cow<'static, str>> {
    rules_for(role, cfg!(target_os = "macos"))
}

/// Where a role's rules file is read by its agent: `<share>/roles/<role>/rules.md` (spec
/// section 2), outside every workplace.
pub fn rules_path(role: Role) -> PathBuf {
    let name = match role {
        Role::Secretary => "secretary",
        Role::Worker => "worker",
        Role::Curator => "curator",
        Role::Person => "person",
    };
    crate::cli::share_dir()
        .join("roles")
        .join(name)
        .join("rules.md")
}

/// Write the role's rules file from the binary unless it already holds them.
pub fn write_rules(role: Role) -> io::Result<()> {
    write_rules_for(role, cfg!(target_os = "macos"))
}

/// `write_rules` with the rules as they are on macOS (`macos`) or elsewhere (Issue 2775: the launch
/// step writes macOS's again, for a launch an older `makibad` prepared).
pub fn write_rules_for(role: Role, macos: bool) -> io::Result<()> {
    let Some(rules) = rules_for(role, macos) else {
        return Ok(());
    };
    let path = rules_path(role);
    if std::fs::read_to_string(&path).is_ok_and(|s| s == rules) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
    std::fs::write(path, rules.as_bytes())
}

// The files of the repository's `skills/`, carried in the binary (Issue 182; `build.rs`).
include!(concat!(env!("OUT_DIR"), "/skills.rs"));

/// The secretary's plugin folder, `<share>/plugins/makiba` (spec section 2): passed as
/// `--plugin-dir`, its skills under `skills/<name>/` are `makiba:<name>` in the session.
pub fn plugin_dir() -> PathBuf {
    crate::cli::share_dir().join("plugins").join("makiba")
}

/// Write each skill file of the binary into the plugin folder unless it already holds it, and take
/// out the file of a skill makiba no longer has. Nothing else there is touched: a file the person
/// added stays.
// ponytail: a retired skill is named here by hand; record what was placed if more are retired.
pub fn place_skills() -> io::Result<()> {
    let skills = plugin_dir().join("skills");
    // The retro skill (Issue 1617). Its folder goes only when nothing else is in it.
    match std::fs::remove_file(skills.join("retro/SKILL.md")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {
            let _ = std::fs::remove_dir(skills.join("retro"));
        }
    }
    for (rel, body) in SKILLS {
        let path = skills.join(rel);
        if std::fs::read(&path).is_ok_and(|b| b == *body) {
            continue;
        }
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        std::fs::write(path, body)?;
    }
    Ok(())
}

/// Every file below `dir` into `files`, keyed by `prefix` and its path below it, links followed. A
/// folder that is not there holds none; a link back to a folder of `above` is an error.
fn read_tree(
    dir: &Path,
    prefix: &str,
    above: &mut Vec<PathBuf>,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> io::Result<()> {
    let real = match std::fs::canonicalize(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        real => real?,
    };
    if above.contains(&real) {
        return Err(io::Error::other(format!(
            "{} links back on itself",
            dir.display()
        )));
    }
    above.push(real);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        let path = entry.path();
        match std::fs::metadata(&path) {
            Ok(m) if m.is_dir() => read_tree(&path, &name, above, files)?,
            Ok(m) if m.is_file() => {
                files.insert(name, std::fs::read(&path)?);
            }
            // A link to nothing gives an agent nothing.
            _ => {}
        }
    }
    above.pop();
    Ok(())
}

/// What the file beside a launch's settings (`.prepared`, Issue 1634) says of `text`, their
/// content: the SHA-256 of the role's `settings.json` they were written on. `None` when it says
/// nothing of this content, as after another binary wrote the settings again.
fn written_on(path: &Path, text: &str) -> Option<String> {
    let kept = std::fs::read_to_string(path.with_extension("prepared")).ok()?;
    let (template, of) = kept.split_once(' ')?;
    (of == crate::daemon::door::sha256_hex(text)).then(|| template.to_string())
}

/// Write `text` to `path` so that a reader sees the old file or the whole new one, never an empty
/// or cut-short file (Issue 2233): written beside it, then renamed into place.
fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{}.new",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let temp = path.with_file_name(name);
    if let Err(e) = std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, path)) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

/// Write the settings file `path`, and with `template` (the SHA-256 of the role's `settings.json`
/// under it) what `written_on` reads. That file failing holds no preparation.
fn write_settings(
    path: &Path,
    settings: &serde_json::Value,
    template: Option<String>,
) -> io::Result<()> {
    let text = format!("{settings}\n");
    write_whole(path, &text)?;
    if let Some(template) = template {
        let kept = format!("{template} {}", crate::daemon::door::sha256_hex(&text));
        if let Err(e) = write_whole(&path.with_extension("prepared"), &kept) {
            eprintln!(
                "makibad: {}: {e}",
                path.with_extension("prepared").display()
            );
        }
    }
    Ok(())
}

/// A launch's settings while they are prepared (Issue 2548). A run's settings file is the one the
/// hooks of its earlier worker read at every call, and that worker's terminal may still run while a
/// relaunch is prepared: so the steps write a file of their own, which no agent is told of, and
/// `place` puts the finished one at its path once, whole. Dropped without `place`, as when a step
/// refuses the launch, it leaves the file at that path as it was.
pub struct SettingsDraft {
    file: PathBuf,
    to: PathBuf,
}

impl SettingsDraft {
    /// The draft of the settings file `to`: `drafts/<its name>` beside it. makibad alone prepares
    /// launches, one at a time, so a draft a crash left is written over.
    pub fn of(to: &Path) -> io::Result<SettingsDraft> {
        let name = to
            .file_name()
            .ok_or_else(|| io::Error::other("a settings file needs a name"))?;
        let dir = to.with_file_name("drafts");
        std::fs::create_dir_all(&dir)?;
        Ok(SettingsDraft {
            file: dir.join(name),
            to: to.to_path_buf(),
        })
    }

    /// The file the steps write.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Put the draft in place, its read scope naming the file it becomes. Refused without a read
    /// scope (`set_read_scope`): such a file would open the home to the hooks that read it.
    pub fn place(self) -> io::Result<()> {
        let text = std::fs::read_to_string(&self.file)?;
        let mut settings: serde_json::Value =
            serde_json::from_str(&text).map_err(io::Error::other)?;
        if !settings["env"][read_scope::VAR].is_string() {
            return Err(io::Error::other("the settings hold no read scope"));
        }
        settings["env"][read_scope::VAR] = self.to.display().to_string().into();
        write_settings(&self.to, &settings, written_on(&self.file, &text))
    }
}

impl Drop for SettingsDraft {
    fn drop(&mut self) {
        for f in [&self.file, &self.file.with_extension("prepared")] {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// That the settings file `path` of a launch of `role` was written on this binary's
/// `settings.json`, or does not exist. Asked before anything outside this module adds to it.
pub fn prepared_here(path: &Path, role: Role) -> io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        text => text?,
    };
    let ours = role_files(role).map(|(_, t)| crate::daemon::door::sha256_hex(t));
    if written_on(path, &text) != ours {
        return Err(io::Error::other(
            "the settings were not prepared on this binary's settings.json",
        ));
    }
    Ok(())
}

/// The version of the rules as placed (Issue 1634): the hex SHA-256 over, in byte order of the
/// path, `path NUL length NUL bytes` of each role's `rules.md` as placed, every file under the
/// placed skills folder (a skill removed from `skills/` that stays placed included) and each
/// role's `settings.json`, which is placed only merged into a launch's settings. A file not placed
/// yet counts as the binary would place it.
pub fn rules_version() -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut files: BTreeMap<String, Vec<u8>> = SKILLS
        .iter()
        .map(|(rel, body)| (format!("skills/{rel}"), body.to_vec()))
        .collect();
    for (name, role) in [
        ("curator", Role::Curator),
        ("secretary", Role::Secretary),
        ("worker", Role::Worker),
    ] {
        let (Some((_, template)), Some(rules)) = (role_files(role), rules_here(role)) else {
            continue;
        };
        let rules = match std::fs::read(rules_path(role)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => rules.into_owned().into_bytes(),
            read => read?,
        };
        files.insert(format!("roles/{name}/rules.md"), rules);
        files.insert(format!("roles/{name}/settings.json"), template.into());
    }
    read_tree(
        &plugin_dir().join("skills"),
        "skills",
        &mut Vec::new(),
        &mut files,
    )?;
    let mut hash = Sha256::new();
    for (path, bytes) in &files {
        hash.update(format!("{path}\0{}\0", bytes.len()));
        hash.update(bytes);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A path as a permission rule names it: `~/` as is, an absolute path in the `//` form.
fn rule_path(p: &Path) -> String {
    let s = p.display().to_string();
    if s.starts_with('/') {
        format!("/{s}")
    } else {
        s
    }
}

/// One line of a conversation's main chain, as `Agent::turn_lines` reads it (Issue 1774): when it
/// was written (`at`, as the program wrote it) and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLine {
    pub at: String,
    pub what: Said,
}

/// What a line of the main chain is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// Something given to the agent to answer: what starts a turn.
    Prompt,
    /// The agent's own words, and nothing else.
    Text(String),
    /// A tool call, a tool's result, or anything else.
    Other,
}

/// What the prompt line of an agent's screen shows (spec section 7, the wake line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composer {
    /// The prompt line is there and nothing is typed on it.
    Empty,
    /// Something is typed on it, possibly over several lines.
    Input,
    /// The screen is not understood: nothing is typed into it.
    Unknown,
}

/// The test seam that gives the test agent's command line: a JSON array of its program, its
/// record file and its steps (spec section 2).
pub const FAKE_AGENT_ENV: &str = "MAKIBA_FAKE_AGENT";

/// The test agent of `MAKIBA_FAKE_AGENT`; `None` when it is unset or not such an array.
fn fake_from_env() -> Option<fake::Fake> {
    let v: Vec<String> = serde_json::from_str(&std::env::var(FAKE_AGENT_ENV).ok()?).ok()?;
    let (program, rest) = v.split_first()?;
    let (record, steps) = rest.split_first()?;
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    Some(fake::Fake::new(
        Path::new(program),
        Path::new(record),
        &steps,
    ))
}

/// `<share>/makiba`, the entry point the role hooks run (spec section 2): a link to this binary.
/// A link to another file is pointed here; a file that is not a link is the person's and is kept.
///
/// The hooks of agents launched before run it meanwhile, and a tool call whose hook's program is
/// missing is refused (`onFailure` in the role settings, Issue 2585) or, by an agent launched with
/// settings from before that, let go on. So a link is never removed first (Issue 2581): the new one
/// is made beside it and renamed over it. rename(2) replaces the name in one step and acts on the
/// link, not on the file it leads to (on macOS by its manual page, not measured). A failure leaves
/// the old link.
///
/// On macOS a lookup through a link while it is renamed over may fail with `EINVAL` (Issue 2594; a
/// third party's report, not measured by us). So the replaced link is first given a second name,
/// which stays (`keep_replaced`; on every system), and on macOS the repoint also holds a lock
/// (`hold_for_repoint`), so that no writer replaces a link another did not keep.
pub fn link_entry_point() -> io::Result<()> {
    let exe = crate::daemon::exe::started_path()
        .ok_or_else(|| io::Error::other("cannot tell the path of its own executable"))?;
    link_program(exe, &entry_point())
}

/// The path of the entry point the role hooks run, `<share>/makiba`.
pub fn entry_point() -> PathBuf {
    crate::cli::share_dir().join("makiba")
}

/// Make `link` lead to `exe`, as `link_entry_point` says. `Ok` does not say that what is there can
/// run: a file that is not a link is kept, and so is a link that leads to `exe` already.
pub fn link_program(exe: &Path, link: &Path) -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let share = link.parent().unwrap_or(Path::new("."));
    let _held = hold_for_repoint(share)?;
    match std::fs::symlink_metadata(link) {
        Ok(m) if !m.file_type().is_symlink() => return Ok(()),
        Ok(_) if std::fs::read_link(link).is_ok_and(|t| t == exe) => return Ok(()),
        Ok(_) => {}
        Err(_) => {
            std::fs::create_dir_all(share)?;
            return symlink(exe, link);
        }
    }
    // A name no earlier process left behind: `symlink` refuses one that is there.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let fresh = share.join(format!("makiba.{}.{nanos}.new", std::process::id()));
    let spare = share.join(format!("makiba.{}.{nanos}.old", std::process::id()));
    keep_replaced(link, &spare)?;
    // Where the link is not replaced, its second name protects nothing and is removed.
    if let Err(e) = symlink(exe, &fresh) {
        let _ = std::fs::remove_file(&spare);
        return Err(e);
    }
    std::fs::rename(&fresh, link).inspect_err(|_| {
        let _ = std::fs::remove_file(&fresh);
        let _ = std::fs::remove_file(&spare);
    })
}

/// Give the link itself (not the file it leads to) the second name `spare`. The spare of a repoint
/// that succeeded is never removed: a lookup may still hold that link.
fn keep_replaced(link: &Path, spare: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(link.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(spare.as_os_str().as_bytes())?;
    // SAFETY: both are strings that end with NUL and live across the call. No flag: not followed.
    let done = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            0,
        )
    };
    if done != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// macOS: the lock a repoint holds, on the share folder itself, so that no file is added.
#[cfg(target_os = "macos")]
fn hold_for_repoint(share: &Path) -> io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(share)?;
    let folder = std::fs::File::open(share)?;
    folder.lock()?;
    Ok(Some(folder))
}

/// Elsewhere a repoint takes no lock.
#[cfg(not(target_os = "macos"))]
fn hold_for_repoint(_share: &Path) -> io::Result<Option<std::fs::File>> {
    Ok(None)
}

/// Whether the file at `path`, through its links, is a regular file this user may execute: asked of
/// the system, since the mode bits alone do not say which of them is this user's. The agents run as
/// the same user.
pub(crate) fn can_run(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
        && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

/// `name` as `PATH` finds it, as `makiba up` runs it, made absolute: the agent starts in its
/// workplace, where a relative entry of `PATH` would name another file.
pub fn on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|d| d.join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .and_then(|p| std::path::absolute(p).ok())
}

/// The line that names the programs Claude Code's sandbox needs on Linux and this process's `PATH`
/// does not hold (Issue 1459): without them an agent's `failIfUnavailable` ends it at its start.
/// `None` when both are found, and on another system, whose sandbox needs neither.
pub fn sandbox_missing() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let missing: Vec<String> = [("bwrap", "bubblewrap"), ("socat", "socat")]
        .into_iter()
        .filter(|(program, _)| on_path(program).is_none())
        .map(|(program, package)| format!("{program} (package {package})"))
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "sandbox: not found on this shell's PATH: {}. An agent's sandbox needs both bwrap and \
             socat: the secretary and workers cannot start where one is missing. Install what is \
             missing, then run makiba up",
            missing.join(", ")
        )
    })
}

/// Whether a sandbox starts on this machine, asked by starting one that allows everything and runs
/// nothing (Issue 2616). macOS only: there an agent whose sandbox cannot start goes on
/// (`failed_start` of `lines::MAC_GAPS`), so makiba itself starts none. On Linux Claude Code ends
/// such an agent. It does not ask whether Claude Code's own profile starts, or holds.
#[derive(Clone, Debug)]
pub struct SandboxTrial {
    program: PathBuf,
}

impl SandboxTrial {
    const ARGS: [&str; 3] = ["-p", "(version 1)(allow default)", "/usr/bin/true"];
    /// It takes milliseconds; the bound is for a program that hangs.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    /// This system's; `None` where makiba does not ask.
    pub fn here() -> Option<SandboxTrial> {
        cfg!(target_os = "macos").then(|| SandboxTrial::of(Path::new("/usr/bin/sandbox-exec")))
    }

    /// The one that `program` starts.
    pub fn of(program: &Path) -> SandboxTrial {
        SandboxTrial {
            program: program.to_path_buf(),
        }
    }

    /// The shell line that does the same.
    pub fn line(&self) -> String {
        let [flag, profile, inside] = SandboxTrial::ARGS;
        format!("{} {flag} '{profile}' {inside}", self.program.display())
    }

    /// Why no sandbox starts; `None` when one did.
    pub fn refused(&self) -> Option<String> {
        use crate::daemon::gh::{GhError, error_text, run_bounded};
        let program = self.program.to_string_lossy();
        let never = std::sync::atomic::AtomicBool::new(false);
        let args = &SandboxTrial::ARGS;
        let why = match run_bounded(&program, args, None, &never, SandboxTrial::WAIT, &program) {
            Ok(_) => return None,
            Err(GhError::Missing) => format!("{program} is not there"),
            Err(e) => error_text(e),
        };
        Some(format!(
            "no sandbox starts on this machine, and an agent would go on without one ({why}). \
             This must succeed: {}",
            self.line()
        ))
    }
}

/// The conversation id makiba names for the launch `spawn` (Issue 41): a version 4 UUID made from
/// the SHA-256 of the spawn id, so it needs no store until the launch is verified.
pub fn session_id(spawn: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut b: [u8; 16] = Sha256::digest(spawn.as_bytes())[..16]
        .try_into()
        .expect("16 bytes");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The setting `secretary.remote_control` (spec section 2): `1` is on, anything else off. Read
/// only here, for the secretary only (plan.md section 2, probe P6).
pub const REMOTE_CONTROL_ENV: &str = "MAKIBA_SECRETARY_REMOTE_CONTROL";

/// The module named `name` (a `run_launch.agent`).
pub fn by_name(name: &str) -> Option<Box<dyn Agent>> {
    match name {
        // Without the seam the test agent has no program: it can write settings, not be launched.
        "fake" => {
            Some(Box::new(fake_from_env().unwrap_or_else(|| {
                fake::Fake::new(Path::new(""), Path::new(""), &[])
            })))
        }
        "claude_code" => Some(Box::new(claude_code::ClaudeCode::new(
            &on_path("claude").unwrap_or_else(|| PathBuf::from("claude")),
            crate::daemon::exe::started_path().unwrap_or(Path::new("makiba")),
            std::env::var(REMOTE_CONTROL_ENV).as_deref() == Ok("1"),
        ))),
        _ => None,
    }
}

/// Whether a launch of `name` can be started: the test agent only when `MAKIBA_FAKE_AGENT` gives
/// it a program, so the binary on the stand-in stops at `settings_ready` (M3-2's tests).
pub fn launchable(name: &str) -> bool {
    name != "fake" || fake_from_env().is_some()
}

/// The MCP configuration an agent is launched with (spec section 4): the door's tools at
/// `address`, with the token as the bearer the door reads.
pub fn mcp_config(door: &DoorAccess) -> String {
    serde_json::json!({"mcpServers": {"makiba": {
        "type": "http",
        "url": format!("http://{}{}", door.address, crate::daemon::door::MCP_PATH),
        "headers": {"Authorization": format!("Bearer {}", door.token)},
        // A review waits for its reader up to its bound (Issue 135): the call's limit is above it.
        "timeout": crate::daemon::review::BOUND.as_millis() as u64 + 5 * 60 * 1000,
    }}})
    .to_string()
}

/// The token in the door file at `path` (Issue 2604): the bearer `mcp_config` wrote. An error says
/// nothing of the file's content.
pub fn door_token(path: &Path) -> io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| {
            let bearer = v["mcpServers"]["makiba"]["headers"]["Authorization"].as_str()?;
            bearer.strip_prefix("Bearer ").map(String::from)
        })
        .filter(|t| !t.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "it holds no door token"))
}

/// The folder of the launches' MCP configurations (Issue 2509): `doors` beside the settings
/// folder that holds `settings_file`.
pub fn doors_dir(settings_file: &Path) -> PathBuf {
    let settings = settings_file.parent().unwrap_or(Path::new(""));
    settings.parent().unwrap_or(settings).join("doors")
}

/// The MCP configuration file of the launch whose settings file is `settings_file` (Issue 2509):
/// `<doors>/<stem>.mcp.json`. It holds the launch's token, so no token is ever an argument.
pub fn door_config_path(settings_file: &Path) -> PathBuf {
    let stem = settings_file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    doors_dir(settings_file).join(format!("{stem}.mcp.json"))
}

/// Write `text` to the door file `path`, readable by its owner alone (Issue 2509): its folder is
/// made 0700 (and set so when it exists), the text goes to a new file of mode 0600 beside it,
/// which is renamed over `path`, so no other user can read it at any moment and no reader sees
/// half a file. std alone: `tempfile` is a dev-dependency only.
pub fn write_door_config(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("a door file needs a folder"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("a door file needs a name"))?
        .to_string_lossy();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let fresh = dir.join(format!(".{name}.{}.{nanos}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&fresh, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    written
}

/// Deny every agent the doors folder `doors` in the settings file at `path` (Issue 2509): `Read`
/// and `Edit` rules for the tools and the sandbox's `denyRead` and `denyWrite`, so no agent reads
/// a launch's token through its tools; only the agent program reads its own file at its start. An
/// entry already there is not repeated; with no file at `path` there is nothing to do. Called at
/// every launch, so a launch prepared before it was added gets it too.
pub fn deny_door_files(path: &Path, doors: &Path) -> io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let t = format!("{}/**", rule_path(doors));
    add_missing(
        &mut settings["permissions"]["deny"],
        &[format!("Read({t})"), format!("Edit({t})")],
    );
    let place = [doors.display().to_string()];
    let fs = &mut settings["sandbox"]["filesystem"];
    add_missing(&mut fs["denyRead"], &place);
    add_missing(&mut fs["denyWrite"], &place);
    write_settings(path, &settings, written_on(path, &text))
}

/// GitHub's hosts, denied to a strict launch even when another settings source lists them: a
/// worker writes to GitHub only through `makibad` (Issue 244, line L-K2).
pub const GITHUB_HOSTS: [&str; 2] = ["github.com", "*.github.com"];

/// The folders every agent is denied, read and write (Issue 1999): the root of the other disks
/// (`/mnt`: on WSL, the Windows drives, a Windows home with its own keys among them; on macOS
/// `/Volumes`) and the home's ssh keys, cloud and registry logins. A launch whose write surface
/// lies under one of them is not supported.
pub const PRIVATE_PLACES: [&str; 4] = [read_scope::MOUNT_ROOT, "~/.ssh", "~/.aws", "~/.docker"];

/// Deny `PRIVATE_PLACES` in the settings file at `path` (Issue 1999): each in the sandbox's
/// `denyRead` and `denyWrite`, and by `Read` and `Edit` rules for the tools that run outside it.
/// An entry already there is not repeated; with no file at `path` there is nothing to do. Called
/// at every launch, so a launch prepared before it was added gets them too.
pub fn deny_private_places(path: &Path) -> io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let places: Vec<String> = PRIVATE_PLACES.iter().map(|p| p.to_string()).collect();
    let rules: Vec<String> = PRIVATE_PLACES
        .iter()
        .flat_map(|p| {
            let t = format!("{}/**", rule_path(Path::new(p)));
            [format!("Read({t})"), format!("Edit({t})")]
        })
        .collect();
    add_missing(&mut settings["permissions"]["deny"], &rules);
    let fs = &mut settings["sandbox"]["filesystem"];
    add_missing(&mut fs["denyRead"], &places);
    add_missing(&mut fs["denyWrite"], &places);
    write_settings(path, &settings, written_on(path, &text))
}

/// Have the settings file at `path` say that the shell commands may use no local port (Issue 2775):
/// `sandbox.network.allowLocalBinding` is `false`, whatever the file said. On macOS `true` opens
/// every local port, to listen on and to connect to, those of the person's own programs among them.
/// The sandbox refuses both when nothing names the key; the explicit value is a guard against
/// another settings file that a launch reads, such as the repository's. Whether such a file opens
/// the ports, and whether this value holds over it, was not measured.
pub fn close_local_ports(path: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let mut at = &mut settings;
    for key in ["sandbox", "network"] {
        at = at
            .as_object_mut()
            .map(|o| o.entry(key).or_insert_with(|| serde_json::json!({})))
            .filter(|v| v.is_object())
            .ok_or_else(|| {
                io::Error::other(format!("{}: {key} is not an object", path.display()))
            })?;
    }
    at["allowLocalBinding"] = false.into();
    write_settings(path, &settings, written_on(path, &text))
}

/// Add each of `more` to the settings list `list`, made if it is not one, when it is not there yet.
fn add_missing(list: &mut serde_json::Value, more: &[String]) {
    if !list.is_array() {
        *list = serde_json::json!([]);
    }
    let list = list.as_array_mut().expect("an array");
    for m in more {
        if !list.iter().any(|v| v.as_str() == Some(m)) {
            list.push(m.as_str().into());
        }
    }
}

/// The settings of `role`'s own template, `{}` for a launch without one.
fn role_template(role: Option<Role>) -> io::Result<serde_json::Value> {
    match role.and_then(role_files) {
        Some((_, text)) => serde_json::from_str(text).map_err(io::Error::other),
        None => Ok(serde_json::json!({})),
    }
}

/// The `denyRead` entries of a secretary launch whose task denies the folders `dirs` and the files
/// `files`, as `write_sandbox_settings` and then `deny_private_places` write them (Issue 2096:
/// `config set secretary_read_paths` answers by it before there is such a launch).
pub(crate) fn secretary_deny_read(dirs: &[PathBuf], files: &[PathBuf]) -> io::Result<Vec<String>> {
    let mut settings = role_template(Some(Role::Secretary))?;
    let list = &mut settings["sandbox"]["filesystem"]["denyRead"];
    let task: Vec<String> = dirs
        .iter()
        .chain(files)
        .map(|p| p.display().to_string())
        .collect();
    add_missing(list, &task);
    add_missing(list, &PRIVATE_PLACES.map(String::from));
    Ok(list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect())
}

/// The per-task settings file both modules write: the role's settings when `task` names a role,
/// with sandbox on and no way around it, the write surface of `task`, and its denies added, for
/// Bash by the sandbox and for the Read and Edit tools (which run outside it) by permission
/// rules. One file, passed as `--settings`: the form probe P7 measured under
/// `--setting-sources project,local`. No Unix socket path is allowed: it does nothing on Linux
/// (P1); agents reach `makibad` by the MCP configuration (M3-4).
fn write_sandbox_settings(path: &Path, task: &TaskSettings) -> io::Result<()> {
    let shown =
        |ps: &[PathBuf]| -> Vec<String> { ps.iter().map(|p| p.display().to_string()).collect() };
    let denied: Vec<String> = shown(&task.deny_dirs)
        .into_iter()
        .chain(shown(&task.deny_files))
        .collect();
    let targets = task
        .deny_dirs
        .iter()
        .map(|d| format!("{}/**", rule_path(d)))
        .chain(task.deny_files.iter().map(|f| rule_path(f)));
    let rules: Vec<String> = targets
        .flat_map(|t| [format!("Read({t})"), format!("Edit({t})")])
        .chain(
            task.deny_write_dirs
                .iter()
                .map(|d| format!("Edit({}/**)", rule_path(d))),
        )
        .chain(
            task.deny_write_files
                .iter()
                .map(|f| format!("Edit({})", rule_path(f))),
        )
        .collect();
    let mut settings = role_template(task.role)?;
    // Each list keeps the role's entries and gains the task's that it does not hold yet.
    add_missing(&mut settings["permissions"]["deny"], &rules);
    // The role's own door tools, by full name and nothing wider (Issue 292): a call of one is not
    // put to the auto mode classifier. Generated from the verb table, so a new verb is not missed.
    if let Some(role) = task.role {
        use crate::spec::Role as R;
        let spec_role = match role {
            Role::Secretary => R::Secretary,
            Role::Worker => R::Worker,
            Role::Curator => R::Curator,
            Role::Person => R::Person,
        };
        add_missing(
            &mut settings["permissions"]["allow"],
            &crate::daemon::door::tools_of(spec_role)
                .into_iter()
                .map(|v| format!("mcp__makiba__{}", v.as_str()))
                .collect::<Vec<_>>(),
        );
    }
    let sandbox = &mut settings["sandbox"];
    sandbox["enabled"] = true.into();
    sandbox["failIfUnavailable"] = true.into();
    sandbox["allowUnsandboxedCommands"] = false.into();
    let fs = &mut sandbox["filesystem"];
    fs["allowWrite"] = shown(&task.write_dirs).into();
    add_missing(&mut fs["denyRead"], &denied);
    add_missing(&mut fs["denyWrite"], &denied);
    add_missing(&mut fs["denyWrite"], &shown(&task.deny_write_dirs));
    add_missing(&mut fs["denyWrite"], &shown(&task.deny_write_files));
    if let Some(hosts) = &task.allowed_hosts {
        // A host outside the list is refused in every permission mode, with no prompt; a
        // project's own settings cannot add one under it.
        let net = &mut settings["sandbox"]["network"];
        net["strictAllowlist"] = true.into();
        net["allowedDomains"] = hosts.clone().into();
        add_missing(&mut net["deniedDomains"], &GITHUB_HOSTS.map(String::from));
    }
    let template = task.role.and_then(role_files);
    write_settings(
        path,
        &settings,
        template.map(|(_, t)| crate::daemon::door::sha256_hex(t)),
    )
}

/// The variables naming a launch's own temporary folder (Issue 243): the commands' and Claude
/// Code's own.
pub const TMP_VARS: [&str; 2] = ["TMPDIR", "CLAUDE_CODE_TMPDIR"];

/// Claude Code's own folder in the shared temporary folder (Issue 243). Its sandbox adds these to
/// every write surface itself, beside what the settings name (measured 2026-11-26, Claude Code
/// 2.1.332, probes.md run-tmp-dir), so a folder anyone keeps there would be writable by every
/// launch; each launch's settings deny writing them (`claude_shared_tmp`).
pub const CLAUDE_SHARED_TMP: [&str; 2] = ["/tmp/claude", "/private/tmp/claude"];

/// Every shared temporary folder a launch's settings deny writing: `CLAUDE_SHARED_TMP` and the
/// per-user `claude-<uid>` beside each (Issue 2663). `CLAUDE_CODE_TMPDIR` moves the per-user one
/// into the launch's own folder only while that folder's path is short (`TmpLimit`). Measured
/// 2026-12-22 on one Intel Mac (claude 2.1.354), over the limit: the commands of every launch got
/// `/tmp/claude-<uid>` as `TMPDIR`, and one wrote in another's folder there. On Linux (2.1.355) no
/// launch got it. The deny does not make a long path work: a command's `TMPDIR` is then refused.
pub fn claude_shared_tmp() -> Vec<PathBuf> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    CLAUDE_SHARED_TMP
        .iter()
        .flat_map(|p| [PathBuf::from(p), PathBuf::from(format!("{p}-{uid}"))])
        .collect()
}

/// How long the path of a launch's temporary folder may be for the commands of an agent program
/// to use it (Issue 2663): the bytes of the path and the `added` bytes the program appends come to
/// at most `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmpLimit {
    pub max: usize,
    pub added: usize,
}

impl TmpLimit {
    pub fn fits(&self, path: &Path) -> bool {
        path.as_os_str().len() + self.added <= self.max
    }

    /// The bytes the path itself may have.
    pub fn longest(&self) -> usize {
        self.max.saturating_sub(self.added)
    }
}

/// Close the short roots `roots` to the commands of the launch whose settings file is `path`
/// (Issue 2663): each joins `denyRead`, where `read_scope::Lists` reads it as a broad deny, so
/// that the launch's own folder in `allowRead` opens inside it. `named` is the root the person
/// named, which the settings carry in their `env` for the hooks that read the lists.
pub fn deny_short_tmp(path: &Path, roots: &[PathBuf], named: Option<&Path>) -> io::Result<()> {
    let denies: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
    add_read_denies(path, &denies)?;
    match named {
        Some(n) => set_env(path, read_scope::SHORT_TMP_VAR, &n.display().to_string()),
        None => Ok(()),
    }
}

/// Name `tmp` as `TMP_VARS` in the `env` of the settings file at `path`, written by
/// `write_task_settings`: given with `--settings`, it is applied over what the person's own
/// settings say.
pub fn set_tmp_dir(path: &Path, tmp: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    if !settings["env"].is_object() {
        settings["env"] = serde_json::json!({});
    }
    for var in TMP_VARS {
        settings["env"][var] = tmp.display().to_string().into();
    }
    write_settings(path, &settings, written_on(path, &text))
}

/// Narrow what the commands of the launch whose settings file is `path` may read (Issue 1995):
/// `home` and `mount_root` are added to `denyRead` (every entry there stays), `allow` becomes
/// `allowRead`, and `read_scope::VAR` names the file for the hook that holds the file tools to the
/// same lists. `allow` is what `read_scope::allowed` kept.
pub fn set_read_scope(
    path: &Path,
    home: &Path,
    mount_root: &Path,
    allow: &[PathBuf],
) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let fs = &mut settings["sandbox"]["filesystem"];
    if !fs["denyRead"].is_array() {
        fs["denyRead"] = serde_json::json!([]);
    }
    let deny = fs["denyRead"].as_array_mut().expect("an array");
    for broad in [home, mount_root] {
        let broad = broad.display().to_string();
        if !deny.iter().any(|v| v.as_str() == Some(&broad)) {
            deny.push(broad.into());
        }
    }
    fs["allowRead"] = allow
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .into();
    if !settings["env"].is_object() {
        settings["env"] = serde_json::json!({});
    }
    settings["env"][read_scope::VAR] = path.display().to_string().into();
    write_settings(path, &settings, written_on(path, &text))
}

/// Add each of `denies` to the `denyRead` list of the settings file at `path`, written by
/// `write_task_settings`, when it is not there yet (Issue 2100: the targets of tool entries
/// refused by a credential name, `read_scope::write`).
pub fn add_read_denies(path: &Path, denies: &[String]) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let fs = &mut settings["sandbox"]["filesystem"];
    if !fs["denyRead"].is_array() {
        fs["denyRead"] = serde_json::json!([]);
    }
    let deny = fs["denyRead"].as_array_mut().expect("an array");
    for d in denies {
        if !deny.iter().any(|v| v.as_str() == Some(d)) {
            deny.push(d.as_str().into());
        }
    }
    write_settings(path, &settings, written_on(path, &text))
}

/// Set the variable `var` to `value` in the `env` of the settings file at `path`, written by
/// `write_task_settings` (Issue 1440).
pub fn set_env(path: &Path, var: &str, value: &str) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    if !settings["env"].is_object() {
        settings["env"] = serde_json::json!({});
    }
    settings["env"][var] = value.into();
    write_settings(path, &settings, written_on(path, &text))
}

/// Take `onFailure` off every hook of the settings file at `path`, written by
/// `write_task_settings`: a hook that cannot run there lets the call go on (Issue 2585). Only for
/// a session whose hooks cannot start and whose calls something else holds.
pub fn let_failed_hooks_pass(path: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    for groups in settings["hooks"]
        .as_object_mut()
        .into_iter()
        .flat_map(|events| events.values_mut())
    {
        for group in groups.as_array_mut().into_iter().flatten() {
            for hook in group["hooks"].as_array_mut().into_iter().flatten() {
                if let Some(h) = hook.as_object_mut() {
                    h.remove("onFailure");
                }
            }
        }
    }
    write_settings(path, &settings, written_on(path, &text))
}

/// Set `autoMemoryDirectory` in the settings file at `path` to `dir` (Issue 930): the secretary's
/// memory is the folder its sandbox lets it write, whatever Claude Code would derive. The
/// command of the hook `secretary-boundary` is given the same folder (Issue 1057), in its own
/// text, so the hook lets the file tools write the folder makibad chose whatever environment the
/// base gives the secretary.
pub fn set_memory_dir(path: &Path, dir: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    settings["autoMemoryDirectory"] = dir.display().to_string().into();
    let quoted = format!("'{}'", dir.display().to_string().replace('\'', r"'\''"));
    let var = crate::hooks::secretary_boundary::MEMORY_VAR;
    for group in settings["hooks"]["PreToolUse"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        for hook in group["hooks"].as_array_mut().into_iter().flatten() {
            let Some(command) = hook["command"].as_str() else {
                continue;
            };
            if command.ends_with(" hook secretary-boundary") && !command.starts_with(var) {
                hook["command"] = format!("{var}={quoted} {command}").into();
            }
        }
    }
    write_settings(path, &settings, written_on(path, &text))
}

/// Issue 2050: name the folder of the list of known private strings to the `worker-boundary`
/// hook of the settings file at `path`, in the command's own text (as `set_memory_dir` does), so
/// the hook holds the curator's writes under `curated/` and of `skill-candidates.md` to it.
pub fn set_private_strings_dir(path: &Path, dir: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let quoted = format!("'{}'", dir.display().to_string().replace('\'', r"'\''"));
    let var = crate::hooks::private_writes::VAR;
    for group in settings["hooks"]["PreToolUse"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        for hook in group["hooks"].as_array_mut().into_iter().flatten() {
            let Some(command) = hook["command"].as_str() else {
                continue;
            };
            if command.ends_with(" hook worker-boundary") && !command.starts_with(var) {
                hook["command"] = format!("{var}={quoted} {command}").into();
            }
        }
    }
    write_settings(path, &settings, written_on(path, &text))
}

/// Issue 2050: add `places` to the sandbox's `denyWrite` of the settings file at `path`, and
/// nothing else: unlike `TaskSettings::deny_write_dirs`, no `Edit(...)` rule is added, so the
/// file tools (outside the sandbox) still write there, under their hooks.
pub fn deny_sandbox_write(path: &Path, places: &[PathBuf]) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    let list = &mut settings["sandbox"]["filesystem"]["denyWrite"];
    if !list.is_array() {
        *list = serde_json::json!([]);
    }
    let list = list.as_array_mut().expect("an array");
    for p in places {
        let p = p.display().to_string();
        if !list.iter().any(|v| v.as_str() == Some(&p)) {
            list.push(p.into());
        }
    }
    write_settings(path, &settings, written_on(path, &text))
}

pub trait Agent: Send + Sync {
    /// `"claude_code"` or `"fake"`.
    fn name(&self) -> &'static str;
    /// Full argv for the agent program, with the door's address and the agent's token. Unsetting
    /// variables is the base's job.
    fn argv(&self, launch: &AgentLaunch) -> Vec<String>;
    /// The MCP configuration of the launch, with its token: makibad writes it to
    /// `door_config_path(launch.settings_file)` before the launch (Issue 2509).
    fn mcp_config(&self, launch: &AgentLaunch) -> String {
        mcp_config(launch.door)
    }
    /// As `argv`, naming the conversation `session` of a first launch (Issue 41) when the program
    /// takes one; a resume (`launch.resume`) is never given one.
    fn argv_with_session(&self, launch: &AgentLaunch, _session: Option<&str>) -> Vec<String> {
        self.argv(launch)
    }
    /// How long the path of a launch's temporary folder may be (Issue 2663); `None`: any length.
    fn tmp_limit(&self) -> Option<TmpLimit> {
        None
    }
    /// The policy list of spec section 7.
    fn startup_dialogs(&self) -> &[DialogPolicy];
    /// For a blocked terminal: the prompt's text, normalized, and its two keys.
    fn recognize_prompt(&self, screen: &[String]) -> Option<PromptView>;
    /// The prompt line of `screen` (the last lines of the terminal). Anything not understood is
    /// `Unknown`, and nothing is typed into it.
    fn composer(&self, _screen: &[String]) -> Composer {
        Composer::Unknown
    }
    /// The per-task settings file: sandbox write surface, the door, denies.
    fn write_task_settings(&self, path: &Path, task: &TaskSettings) -> io::Result<()>;
    /// The id to pass back as `resume`, read after the first turn; `session` is the one makiba
    /// named at launch (`session_id`).
    fn conversation_id(&self, worktree: &Path, session: &str) -> Option<String>;
    /// True when spec section 8's wrapper is safe to type as is.
    fn wraps_delivery(&self) -> bool;
    /// True when this program can take a channel push; when false a delivery goes by the wake
    /// line and the box.
    fn has_channel(&self) -> bool;
    /// The size in tokens of the conversation `session` that runs in `folder`, as the program
    /// last reported it (Issue 275); `None` when it cannot be read.
    fn context_tokens(&self, _folder: &Path, _session: &str) -> Option<u64> {
        None
    }
    /// The newest lines of the main chain of the conversation `session` that runs in `folder`,
    /// oldest first (Issue 1774); `None` when they cannot be read.
    fn turn_lines(&self, _folder: &Path, _session: &str) -> Option<Vec<TurnLine>> {
        None
    }
    /// What the conversation `session` that runs in `folder` shows of the person's last typed
    /// prompt (Issue 1978).
    fn person_input(&self, _folder: &Path, _session: &str) -> PersonInput {
        PersonInput::Unreadable
    }
    /// The message ids that the channel notices in the newest lines of the conversation `session`
    /// that runs in `folder` open, each with its notice's time (Issue 2298): the evidence that a
    /// pushed message reached that conversation. `None` when it cannot be read: no evidence.
    fn message_ids_seen(&self, _folder: &Path, _session: &str) -> Option<Vec<Seen>> {
        None
    }
    /// The files in which the program keeps the model calls of every conversation run in
    /// `folder`, side chains and subagents included (Issue 2407); `None` when this agent has no
    /// usage reader, so nothing of it is recorded. Each file is read as lines that only grow. A
    /// folder that does not exist yet has none; one that cannot be listed is an error, not an
    /// empty list, so that nothing is taken as read for good while it is unreadable.
    fn usage_files(&self, _folder: &Path) -> Option<io::Result<Vec<PathBuf>>> {
        None
    }
    /// The model calls that the whole lines `text` of one of `usage_files` show, in order. One
    /// call may be shown more than once (on several lines, or in several files); its `id` is the
    /// same each time.
    fn usage_calls(&self, _text: &str) -> Vec<UsageCall> {
        Vec::new()
    }
    /// The secretary's own memory folder for the working folder `folder`, under makibad's state
    /// folder `state` (Issues 930, 1056). An agent with no memory folder refuses it.
    fn memory_dir(&self, _state: &Path, _folder: &Path) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this agent keeps no memory folder",
        ))
    }
    /// The folder the program itself keeps a project's memory in, for the working folder
    /// `folder`: where the secretary's memory was before Issue 1056.
    fn default_memory_dir(&self, _folder: &Path) -> Option<PathBuf> {
        None
    }
    /// The program's shell snapshots under the home folder `home`, which every command it runs
    /// sources first: a place a launch reads.
    fn shell_snapshots(&self, _home: &Path) -> Option<PathBuf> {
        None
    }
    /// The shell snapshots under the program's configuration folder as makibad sees it (which
    /// may differ from the one under home).
    fn config_shell_snapshots(&self) -> Option<PathBuf> {
        None
    }
    /// The folder under the program's configuration folder that holds the conversation records
    /// of the working folder `folder`.
    fn project_dir(&self, _folder: &Path) -> Option<PathBuf> {
        None
    }
}

/// One model call as an agent's own record of a conversation shows it (Issue 2407). A count is
/// `None` when the record does not give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageCall {
    /// The call's id, the same on every line that shows it.
    pub id: String,
    /// The model, or `unknown`.
    pub model: String,
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cache_write: Option<i64>,
    pub cache_read: Option<i64>,
    /// When the record says it was made, as written.
    pub at: String,
}

/// A message id a channel notice of a conversation opened, and when the notice was written, as the
/// program wrote it (Issue 2298).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub id: i64,
    pub at: String,
}

/// The person's last typed prompt in a conversation (Issue 1978): the newest line, in the order
/// the program wrote them, that the person typed (not a tool's result, not a message makiba
/// wrapped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonInput {
    /// The prompt was written at this time, as the program wrote it.
    Typed(String),
    /// The whole conversation holds none.
    Quiet,
    /// The part read holds none, and an earlier part was not read: the person may have typed
    /// before it.
    Unknown,
    /// The conversation cannot be read.
    Unreadable,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The configuration names the door's MCP path and carries the token as the bearer the door
    /// reads (M3-3).
    #[test]
    fn the_mcp_configuration_names_the_door_and_carries_the_token() {
        let door = DoorAccess {
            address: "127.0.0.1:47317".into(),
            token: "abc".into(),
        };
        let v: serde_json::Value = serde_json::from_str(&mcp_config(&door)).unwrap();
        let s = &v["mcpServers"]["makiba"];
        assert_eq!(s["type"], "http");
        assert_eq!(s["url"], "http://127.0.0.1:47317/mcp");
        assert_eq!(s["headers"]["Authorization"], "Bearer abc");
    }
}
