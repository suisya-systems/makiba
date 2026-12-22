//! The repository of a code run (Issue 241). A code run does not share the project clone's `.git`:
//! its workplace `<workers>/<project>/<task_id>` holds a `.git` file naming a git folder of its
//! own, `<state>/git/<task_id>`, outside the workplace, whose objects borrow the clone's as a
//! read-only alternate. The run's settings let the worker write the workplace and that folder,
//! never the clone, and deny the folder's `config`, which `makibad` writes here before the worker
//! exists.
//!
//! After that `makibad` never writes into a run's repository and runs no network or merge command
//! there: the worker can turn any folder under its git folder into a link to somewhere else, so a
//! write would land there. It reads the repository with the git folder, the common folder and the
//! work tree given (never found from the workplace's `.git` file or a `commondir` file, which the
//! worker can write), with no optional lock, no fsmonitor and no submodule recursion (a worker's
//! submodule's own configuration is never run). A head leaves the run only by `deliver`: a push
//! from the run into the clone, whose own receive-pack does the writing.
//!
//! No git `makibad` runs, on the run or on the clone, runs a hook (`core.hooksPath=/dev/null`,
//! Issue 236): a project's own hook is code the person or a worker wrote, and `makibad` runs
//! unsandboxed with the person's credentials. The worker's own git runs them, after the secret
//! scanner, from the folder `create` records.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The lowest git that has `git merge-tree --write-tree`, which `update` merges with.
pub const GIT_LOWEST: (u64, u64) = (2, 38);

/// `Some(false)` when `git --version`'s text names a version below `GIT_LOWEST`; `None` when it
/// names none.
pub fn git_new_enough(text: &str) -> Option<bool> {
    let v = text.split_whitespace().nth(2)?;
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let (major, minor) = (parts.next()??, parts.next()??);
    Some((major, minor) >= GIT_LOWEST)
}

/// `git` on the run's repository at `gitdir` with the work tree `workplace`, read only.
pub fn git(gitdir: &Path, workplace: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(gitdir)
        .env("GIT_DIR", gitdir)
        .env("GIT_COMMON_DIR", gitdir)
        .env("GIT_WORK_TREE", workplace)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            HOOKS_OFF,
        ])
        .stdin(Stdio::null());
    c
}

/// The configuration that runs no hook, for every git `makibad` runs (Issue 236).
pub const HOOKS_OFF: &str = "core.hooksPath=/dev/null";

/// Run `cmd`: its trimmed output, or git's message after `what`.
pub fn out(mut cmd: Command, what: &str) -> Result<String, String> {
    let o = cmd.output().map_err(|e| format!("cannot run git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(format!(
            "{what}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// `git` with `args` on the run's repository.
pub fn read(gitdir: &Path, workplace: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = git(gitdir, workplace);
    c.args(args);
    out(c, &format!("git {}", args.join(" ")))
}

/// Whether `gitdir` is a run repository and `workplace` a work tree of it.
pub fn is_run(gitdir: &Path, workplace: &Path) -> bool {
    gitdir.join("HEAD").is_file() && workplace.join(".git").is_file()
}

/// The commit `rev` names in the run's repository, if any.
pub fn commit(gitdir: &Path, workplace: &Path, rev: &str) -> Option<String> {
    read(
        gitdir,
        workplace,
        &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")],
    )
    .ok()
}

/// Uncommitted changes in the work tree (untracked files when `untracked`), submodules not read.
pub fn status(gitdir: &Path, workplace: &Path, untracked: bool) -> Result<String, String> {
    let u = if untracked {
        "--untracked-files=all"
    } else {
        "--untracked-files=no"
    };
    read(
        gitdir,
        workplace,
        &["status", "--porcelain", u, "--ignore-submodules=all"],
    )
}

/// The submodules of the index whose folder in the work tree is not empty: their work is never
/// read (their own configuration would run), so it counts as unsaved. Only the index is read.
pub fn checked_out_submodules(gitdir: &Path, workplace: &Path) -> Result<Vec<String>, String> {
    let staged = read(gitdir, workplace, &["ls-files", "--stage", "-z"])?;
    Ok(staged
        .split('\0')
        .filter_map(|e| e.strip_prefix("160000 ")?.split_once('\t'))
        .map(|(_, p)| p.to_string())
        .filter(|p| std::fs::read_dir(workplace.join(p)).is_ok_and(|mut d| d.next().is_some()))
        .collect())
}

/// Push the commit `oid` of the run into the clone `repo` as `refname` (`force`: replacing what is
/// there). The clone's own receive-pack writes; the run is only read.
pub fn deliver(
    gitdir: &Path,
    workplace: &Path,
    repo: &Path,
    oid: &str,
    refname: &str,
    force: bool,
) -> Result<(), String> {
    let repo = std::path::absolute(repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let spec = format!("{}{oid}:{refname}", if force { "+" } else { "" });
    let mut c = git(gitdir, workplace);
    c.args([
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.file.allow=always",
        "push",
        "-q",
        "--no-verify",
        "--no-recurse-submodules",
        // The clone's receive-pack is a process of its own: `-c` on the push does not reach it.
        "--receive-pack=git -c core.hooksPath=/dev/null receive-pack",
    ])
    .arg(&repo)
    .arg(&spec);
    out(c, &format!("handing {oid} to {}", repo.display())).map(drop)
}

/// The ids of the clone's `refs/remotes/origin/*`: what the clone last saw at origin.
pub fn at_origin(repo: &Path) -> Result<Vec<String>, String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo).args(["-c", HOOKS_OFF]).args([
        "for-each-ref",
        "--format=%(objectname)",
        "refs/remotes/origin",
    ]);
    Ok(out(c, "reading the clone's remote branches")?
        .lines()
        .map(String::from)
        .collect())
}

/// The commits reachable from `revs` of the run (a missing one skipped) or from any of its local
/// branches and tags, and from none of `not` (commit ids).
pub fn count_not(
    gitdir: &Path,
    workplace: &Path,
    revs: &[&str],
    not: &[String],
) -> Result<u64, String> {
    // `^<id>` for each, never a `--not` line: git takes an option on this input only from 2.42 on
    // (its release notes), above `GIT_LOWEST` (Issue 2555).
    let input: String = revs
        .iter()
        .map(|r| format!("{r}\n"))
        .chain(not.iter().map(|id| format!("^{id}\n")))
        .collect();
    let mut child = git(gitdir, workplace)
        .args([
            "rev-list",
            "--count",
            "--ignore-missing",
            "--branches",
            "--tags",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("git has no input")?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let o = child
        .wait_with_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let _ = writer.join();
    let text = String::from_utf8_lossy(&o.stdout);
    if !o.status.success() {
        return Err(format!(
            "git rev-list: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    text.trim()
        .parse()
        .map_err(|_| format!("git rev-list: {text:?}"))
}

/// The paths Claude Code's sandbox masks inside a worker's work tree (Issue 318). A session that
/// ends badly can leave them on disk as empty regular files; those are not work. A new run's
/// `info/exclude` hides them from the worker's git (`create_for_worker`, Issue 1428).
pub const SANDBOX_MASKS: [&str; 23] = [
    ".bash_profile",
    ".bashrc",
    ".gitconfig",
    ".gitmodules",
    ".profile",
    ".ripgreprc",
    ".zprofile",
    ".zshrc",
    ".mcp.json",
    ".idea",
    ".vscode",
    ".claude/agents",
    ".claude/commands",
    ".claude/hooks",
    ".claude/launch.json",
    ".claude/loop.md",
    ".claude/output-styles",
    ".claude/routines",
    ".claude/scheduled_tasks.json",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/skills",
    ".claude/workflows",
];

/// The lines that hide `SANDBOX_MASKS` in a run's `info/exclude`: each path at the root only, and
/// only when it is not a folder (a real folder there is work), unless an ignore file the run reads
/// already (the project's, the person's, a git template's) hides a folder there: its rule stands.
fn mask_lines(gitdir: &Path, workplace: &Path) -> Vec<String> {
    // A file inside is asked about, so that git takes the path, not there yet, as a folder. Git
    // fails when none is hidden, or on a path behind a link: every folder is then left visible.
    let inside = SANDBOX_MASKS.map(|p| format!("{p}/makiba"));
    let mut ask = vec!["check-ignore", "--"];
    ask.extend(inside.iter().map(String::as_str));
    let hidden = read(gitdir, workplace, &ask).unwrap_or_default();
    let mut lines = Vec::new();
    for (p, file) in SANDBOX_MASKS.iter().zip(&inside) {
        lines.push(format!("/{p}"));
        if !hidden.lines().any(|l| l == file) {
            lines.push(format!("!/{p}/"));
        }
    }
    lines
}

/// The untracked files at or under a path of `SANDBOX_MASKS` that the project's and the person's
/// own ignore files do not hide: `info/exclude` is not read, so `mask_lines` hides nothing here.
pub fn untracked_at_masks(gitdir: &Path, workplace: &Path) -> Result<Vec<String>, String> {
    let absolute = |p: &Path| std::path::absolute(p).map_err(|e| format!("{}: {e}", p.display()));
    let (gitdir, workplace) = (absolute(gitdir)?, absolute(workplace)?);
    let mut c = git(&gitdir, &workplace);
    // `ls-files --others` runs only inside the work tree.
    c.current_dir(&workplace).args([
        "ls-files",
        "-z",
        "--others",
        "--exclude-per-directory=.gitignore",
    ]);
    if let Some(global) = global_ignore(&gitdir, &workplace).filter(|p| p.is_file()) {
        c.arg("-X").arg(global);
    }
    c.arg("--").args(SANDBOX_MASKS);
    Ok(out(c, "git ls-files")?
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect())
}

/// The person's own ignore file: `core.excludesFile`, or git's default place for it.
fn global_ignore(gitdir: &Path, workplace: &Path) -> Option<PathBuf> {
    let set = ["config", "--path", "--get", "core.excludesFile"];
    if let Ok(p) = read(gitdir, workplace, &set) {
        // A relative one is read from the work tree.
        return Some(workplace.join(p));
    }
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty());
    let config = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(var("HOME")?).join(".config")))?;
    Some(config.join("git/ignore"))
}

/// The folder at the root of a run's work tree where the worker keeps an artifact for a later step
/// of its task (Issue 1121): a design, a fix patch kept for the step after the test commit. The
/// work tree survives `makiba down` and `makiba up`, the launch's `TMPDIR` does not; the run's
/// close removes it with the work tree.
pub const KEEP: &str = ".makiba-keep";

/// The kept folder `KEEP` of `workplace`, made with mode 0700, and ignored by the run's repository
/// at `gitdir` through its `info/exclude`, so it is never committed and a close does not count it
/// as unsaved; with `masks`, so are the sandbox's masks (`mask_lines`). Called by `make` only,
/// before the worker has either folder (no write into a run's repository afterwards, see the
/// module's note).
fn keep(gitdir: &Path, workplace: &Path, masks: bool) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let info = gitdir.join("info");
    std::fs::create_dir_all(&info).map_err(|e| format!("{}: {e}", info.display()))?;
    let exclude = info.join("exclude");
    let mut text = match std::fs::read_to_string(&exclude) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", exclude.display())),
    };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let mut lines = if masks {
        mask_lines(gitdir, workplace)
    } else {
        Vec::new()
    };
    lines.push(format!("/{KEEP}/"));
    for line in &lines {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(&exclude, text).map_err(|e| format!("{}: {e}", exclude.display()))?;
    // The work tree was just checked out: anything already at the name (a link, a folder, a file)
    // is the project's own, tracked, and would put the kept artifacts elsewhere or into a commit.
    let dir = workplace.join(KEEP);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => format!(
                "the project tracks {KEEP}, the folder a worker keeps its artifacts in: rename it in the project"
            ),
            _ => format!("{}: {e}", dir.display()),
        })?;
    // The project's own ignore files come before `info/exclude`: one that takes the folder back
    // (`!*`, `!*/`) would let an artifact be committed and counted as unsaved. The folder itself
    // is asked, not a file in it: git never looks inside an ignored folder, so nothing in it can
    // be taken back, while a sample file could be ignored by a rule another name escapes.
    read(gitdir, workplace, &["check-ignore", "-q", &format!("{KEEP}/")]).map_err(|_| {
        format!(
            "the project's ignore rules take back {KEEP}, the folder a worker keeps its artifacts in: it must stay ignored"
        )
    })?;
    Ok(())
}

/// Make the run's repository at `gitdir` and its work tree `workplace` on a new `branch` at the
/// commit `start` of the clone `repo`, with `hooks` as its hooks path and the project's own hooks
/// folder recorded as `git_hook::PROJECT_KEY` (`project_hooks`), and its kept folder (`keep`). The
/// `.git` file is written last: a workplace without one is a preparation cut short.
pub fn create(
    repo: &Path,
    gitdir: &Path,
    workplace: &Path,
    branch: &str,
    start: &str,
    hooks: &Path,
) -> Result<(), String> {
    make(repo, gitdir, workplace, branch, start, hooks, false, None)
}

/// `create`, with the sandbox's masks hidden from the run's git (`mask_lines`, Issue 1428): what
/// a worker is given.
pub fn create_for_worker(
    repo: &Path,
    gitdir: &Path,
    workplace: &Path,
    branch: &str,
    start: &str,
    hooks: &Path,
) -> Result<(), String> {
    make(repo, gitdir, workplace, branch, start, hooks, true, None)
}

/// `create_for_worker`, with the run's `project` recorded as `git_hook::RUN_PROJECT_KEY` (Issue
/// 2084): its git hooks read the list of known private strings without that project's own
/// repository name. What prepare makes for a code run.
pub fn create_for_project(
    repo: &Path,
    gitdir: &Path,
    workplace: &Path,
    branch: &str,
    start: &str,
    hooks: &Path,
    project: &str,
) -> Result<(), String> {
    make(
        repo,
        gitdir,
        workplace,
        branch,
        start,
        hooks,
        true,
        Some(project),
    )
}

/// `create`, with the sandbox's masks hidden when `masks`, and `project` recorded when given.
#[allow(clippy::too_many_arguments)]
fn make(
    repo: &Path,
    gitdir: &Path,
    workplace: &Path,
    branch: &str,
    start: &str,
    hooks: &Path,
    masks: bool,
    project: Option<&str>,
) -> Result<(), String> {
    let clone = |args: &[&str]| {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(repo)
            .args(["-c", HOOKS_OFF])
            .args(args)
            .stdin(Stdio::null());
        out(c, &format!("git {}", args.join(" ")))
    };
    let project_hooks = project_hooks(repo, hooks)?;
    let repo = std::path::absolute(repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let objects = clone(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ])?;
    let start = clone(&["rev-parse", "--verify", &format!("{start}^{{commit}}")])?;
    // The clone's object format (sha1 or sha256), or its objects could not be borrowed.
    let format = clone(&["rev-parse", "--show-object-format"])?;
    for d in [gitdir, workplace] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let mut init = Command::new("git");
    init.env("GIT_DIR", gitdir)
        .args(["init", "-q", &format!("--object-format={format}")])
        .stdin(Stdio::null());
    out(init, "git init")?;
    std::fs::write(
        gitdir.join("objects/info/alternates"),
        format!("{objects}\n"),
    )
    .map_err(|e| format!("the run's alternates: {e}"))?;
    let repo_s = repo.to_string_lossy();
    let hooks_s = hooks.to_string_lossy();
    // `git init` without a work tree wrote `core.bare = true`: replaced, not added beside it.
    read(gitdir, workplace, &["config", "core.bare", "false"])?;
    let mut config = vec![
        ("core.logAllRefUpdates", "true".to_string()),
        ("core.hooksPath", hooks_s.into_owned()),
        (crate::hooks::git_hook::PROJECT_KEY, project_hooks),
        ("remote.origin.url", repo_s.into_owned()),
        (
            "remote.origin.fetch",
            "+refs/remotes/origin/*:refs/remotes/origin/*".to_string(),
        ),
    ];
    if let Some(project) = project {
        config.push((crate::hooks::git_hook::RUN_PROJECT_KEY, project.to_string()));
    }
    // The worker's own commits carry the clone's identity, as in a worktree of the clone.
    for key in ["user.name", "user.email"] {
        if let Ok(v) = clone(&["config", "--get", key]) {
            config.push((key, v));
        }
    }
    // A push from the workplace goes where the clone's would (a person's own; a worker has no
    // credential and its push is refused); a fetch reads the clone.
    let pushurls = clone(&["config", "--get-all", "remote.origin.pushurl"])
        .or_else(|_| clone(&["config", "--get", "remote.origin.url"]))
        .unwrap_or_default();
    for url in pushurls.lines() {
        config.push(("remote.origin.pushurl", url.to_string()));
    }
    for (k, v) in &config {
        read(gitdir, workplace, &["config", "--add", k, v])?;
    }
    read(gitdir, workplace, &["fetch", "-q", "--no-tags", "origin"])?;
    read(
        gitdir,
        workplace,
        &["update-ref", &format!("refs/heads/{branch}"), &start, ""],
    )?;
    read(
        gitdir,
        workplace,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    )?;
    read(gitdir, workplace, &["reset", "-q", "--hard"])?;
    keep(gitdir, workplace, masks)?;
    std::fs::write(
        workplace.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .map_err(|e| format!("{}: {e}", workplace.display()))
}

/// The hooks folder the clone `repo` would use without `makibad`: the last `core.hooksPath` it
/// reads that is not the scanner's folder `scanner` (expanded as git does, `~/` with this
/// process's home; a relative one kept, for the hook's work tree), or else its `hooks` folder.
/// Read without `HOOKS_OFF`, whose value would be the last.
pub fn project_hooks(repo: &Path, scanner: &Path) -> Result<String, String> {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(repo)
        .args(["config", "--path", "--get-all", "core.hooksPath"])
        .stdin(Stdio::null());
    let o = c.output().map_err(|e| format!("cannot run git: {e}"))?;
    // Status 1: no value is set.
    if !o.status.success() && o.status.code() != Some(1) {
        return Err(format!(
            "reading the clone's core.hooksPath: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    let set = String::from_utf8_lossy(&o.stdout).into_owned();
    if let Some(p) = set.lines().rev().find(|p| Path::new(p) != scanner) {
        return Ok(p.to_string());
    }
    let mut c = Command::new("git");
    c.arg("-C").arg(repo).args([
        "-c",
        HOOKS_OFF,
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]);
    Ok(Path::new(&out(c, "reading the clone's git folder")?)
        .join("hooks")
        .to_string_lossy()
        .into_owned())
}

/// Remove `path`, which must be strictly under `top` (both resolved); nothing when it is gone.
pub fn remove_under(top: &Path, path: &Path) -> Result<(), String> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
        Ok(_) => {}
    }
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let under = std::fs::canonicalize(top).is_ok_and(|t| real.starts_with(&t) && real != t);
    if !under {
        return Err(format!(
            "{} is not under {}: it is not removed",
            path.display(),
            top.display()
        ));
    }
    std::fs::remove_dir_all(&real).map_err(|e| format!("{}: {e}", real.display()))
}

/// The name of the holding folder in each folder a close removes from (Issue 644). It cannot be a
/// project slug (letters, digits and `-`), a task id (never starting with `.`) or a launch id.
pub const HOLDING: &str = ".makiba-removing";

/// `<top>/.makiba-removing`, where `take_out` puts what it takes out of `top`.
pub fn holding(top: &Path) -> PathBuf {
    top.join(HOLDING)
}

/// Take `path`, which must be strictly under `top` (both resolved), out of its place (Issue 644):
/// renamed into `top`'s holding folder, which `empty_holding` empties off the tick; nothing when it
/// is gone. On another file system than the holding folder it is removed here, as before, and
/// that is said.
pub fn take_out(top: &Path, path: &Path) -> Result<(), String> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
        Ok(_) => {}
    }
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let top_real = std::fs::canonicalize(top).map_err(|e| format!("{}: {e}", top.display()))?;
    if !real.starts_with(&top_real) || real == top_real {
        return Err(format!(
            "{} is not under {}: it is not removed",
            path.display(),
            top.display()
        ));
    }
    move_out(&top_real, &real)
}

/// Take `entry`, a child of the folder `parent`, out of its place as itself (a link is moved as a
/// link, never followed; Issue 644): `parent` resolved must be strictly under `top` resolved.
pub fn take_out_entry(top: &Path, parent: &Path, entry: &Path) -> Result<(), String> {
    let parent_real =
        std::fs::canonicalize(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let top_real = std::fs::canonicalize(top).map_err(|e| format!("{}: {e}", top.display()))?;
    if !parent_real.starts_with(&top_real) || parent_real == top_real {
        return Err(format!(
            "{} is not under {}: it is not removed",
            parent.display(),
            top.display()
        ));
    }
    let Some(name) = entry.file_name() else {
        return Err(format!("{} names no entry", entry.display()));
    };
    let entry = parent_real.join(name);
    match entry.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", entry.display())),
        Ok(_) => move_out(&top_real, &entry),
    }
}

/// Rename `entry` (under `top`, both resolved) into `top`'s holding folder, made when absent; on
/// another file system, remove it in place.
fn move_out(top: &Path, entry: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let hold = holding(top);
    match std::fs::DirBuilder::new().mode(0o700).create(&hold) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(format!("{}: {e}", hold.display()));
        }
        _ => {}
    }
    let m = hold
        .symlink_metadata()
        .map_err(|e| format!("{}: {e}", hold.display()))?;
    if !m.file_type().is_dir() {
        return Err(format!("{} is not a folder", hold.display()));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let to = hold.join(format!(
        "{nanos}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    match std::fs::rename(entry, &to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            eprintln!(
                "makibad: {} is on another file system than {}: removed on the tick",
                entry.display(),
                hold.display()
            );
            remove_entry(entry)
        }
        Err(e) => Err(format!("{} -> {}: {e}", entry.display(), to.display())),
    }
}

/// Remove `entry` itself: a folder with all it holds (links in it are not followed), anything else
/// as a file. Gone already counts as removed. A test's hold (`removal`) waits here once.
fn remove_entry(entry: &Path) -> Result<(), String> {
    super::crash::hold("removal");
    let gone = match entry.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", entry.display())),
        Ok(m) if m.file_type().is_dir() => std::fs::remove_dir_all(entry),
        Ok(_) => std::fs::remove_file(entry),
    };
    match gone {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", entry.display()))
        }
        _ => Ok(()),
    }
}

/// What the emptier's threads have said once (Issue 675): a holding folder or an entry with its
/// error. The folder check and the removal share it (Issue 1059), so a line is said once in all.
type Said = Mutex<std::collections::HashSet<(PathBuf, String)>>;

/// True the first time `hold` and `why` are said.
fn first(said: &Said, hold: &Path, why: String) -> bool {
    said.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert((hold.to_path_buf(), why))
}

/// Say once per folder and error (Issue 675) that the holding folder `hold` cannot be read (its
/// metadata) or listed (`what`); the emptier tries it again on its next round.
fn say_folder(said: &Said, hold: &Path, what: &str, e: &std::io::Error) {
    if first(said, hold, format!("{what}: {e}")) {
        eprintln!(
            "makibad: cannot {what} the holding folder {}: {e}; tried again",
            hold.display()
        );
    }
}

/// Sets the emptier's stop flag when dropped: on `makibad`'s return, an error or an unwind.
pub struct Emptier(Arc<AtomicBool>);

impl Drop for Emptier {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The holding folders the emptier cannot read or list now (Issue 726), each with when its
/// failure began (milliseconds since the epoch, kept while the failure lasts). The emptier writes
/// it; the anomaly pass reads it.
pub type Failing = Arc<Mutex<BTreeMap<PathBuf, i64>>>;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// One round's look at the holding folder `hold`: what it lists, and whether it could be read and
/// listed through. Gone is no failure and lists nothing; a link is said and lists nothing.
fn look(said: &Said, hold: &Path) -> (Vec<PathBuf>, bool) {
    match hold.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), true),
        Err(e) => {
            say_folder(said, hold, "read", &e);
            return (Vec::new(), false);
        }
        Ok(m) if !m.file_type().is_dir() => {
            if first(said, hold, "not a folder".to_string()) {
                eprintln!(
                    "makibad: {} is not a folder: it is not emptied",
                    hold.display()
                );
            }
            return (Vec::new(), true);
        }
        Ok(_) => {}
    }
    let entries = match std::fs::read_dir(hold) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), true),
        Err(e) => {
            say_folder(said, hold, "list", &e);
            return (Vec::new(), false);
        }
    };
    let mut listed = Vec::new();
    for e in entries {
        match e {
            Ok(e) => listed.push(e.path()),
            // What was listed before the error is removed; the rest waits a round.
            Err(e) => {
                say_folder(said, hold, "list", &e);
                return (listed, false);
            }
        }
    }
    (listed, true)
}

/// Start the emptier (Issue 644): until the returned guard is dropped, two threads look at each
/// of `folders` (holding folders) every second, off the tick. The removal thread empties them: a
/// holding folder that is not a real folder (a link) is said and never listed; each entry removed
/// is said with its time; a failure is said once per entry and error and tried again on the next
/// round. The check thread (Issue 1059) keeps `failing` (Issue 726): the folders that could not be
/// read or listed through, with when that began; a folder leaves it once it lists through again or
/// is gone. The check runs apart from removal, so a removal that lasts does not keep a folder that
/// recovered in `failing`. A holding folder that cannot be read or listed (an error other than
/// gone, Issue 675) is said once per folder and error, by whichever thread sees it first, and
/// tried again; one that is gone is not said. The threads are not joined: a removal under way is
/// not cut short, and the next start goes on with what is left. `state` arms a test's hold
/// (`crash::arm`) on both threads.
pub fn empty_holding(state: &Path, folders: Vec<PathBuf>, failing: Failing) -> Emptier {
    let stop = Arc::new(AtomicBool::new(false));
    let said: Arc<Said> = Default::default();
    // Wait a second between rounds; false once the guard is dropped.
    let pause = |flag: &AtomicBool| {
        for _ in 0..10 {
            if flag.load(Ordering::SeqCst) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        true
    };
    let check = {
        let (flag, state, folders, said) = (
            stop.clone(),
            state.to_path_buf(),
            folders.clone(),
            said.clone(),
        );
        std::thread::Builder::new()
            .name("holding-check".into())
            .spawn(move || {
                super::crash::arm(&state);
                while !flag.load(Ordering::SeqCst) {
                    for hold in &folders {
                        let (_, through) = look(&said, hold);
                        let mut f = failing.lock().unwrap_or_else(PoisonError::into_inner);
                        if through {
                            f.remove(hold);
                        } else {
                            f.entry(hold.clone()).or_insert_with(now_ms);
                        }
                    }
                    if !pause(&flag) {
                        return;
                    }
                }
            })
    };
    if let Err(e) = check {
        eprintln!("makibad: cannot start the check of the holding folders: {e}");
    }
    let (flag, state) = (stop.clone(), state.to_path_buf());
    let spawned = std::thread::Builder::new()
        .name("emptier".into())
        .spawn(move || {
            super::crash::arm(&state);
            while !flag.load(Ordering::SeqCst) {
                let mut listed = Vec::new();
                for hold in &folders {
                    listed.extend(look(&said, hold).0);
                }
                for entry in listed {
                    if flag.load(Ordering::SeqCst) {
                        return;
                    }
                    let at = std::time::Instant::now();
                    match remove_entry(&entry) {
                        Ok(()) => eprintln!(
                            "makibad: removed {} off the tick in {:.1} s",
                            entry.display(),
                            at.elapsed().as_secs_f64()
                        ),
                        Err(why) => {
                            if first(&said, &entry, why.clone()) {
                                eprintln!("makibad: cannot remove {why} off the tick; tried again");
                            }
                        }
                    }
                }
                if !pause(&flag) {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("makibad: cannot start the emptier of the holding folders: {e}");
    }
    Emptier(stop)
}

/// The run's git folder for `task` in the state folder of `settings` (`<state>/settings`).
pub fn dir(settings: &Path, task: &str) -> PathBuf {
    root(settings).join(task)
}

/// `<state>/git`.
pub fn root(settings: &Path) -> PathBuf {
    settings.with_file_name("git")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_git_version_is_read_from_its_text() {
        assert_eq!(git_new_enough("git version 2.43.0"), Some(true));
        assert_eq!(git_new_enough("git version 2.38.0.windows.1"), Some(true));
        assert_eq!(git_new_enough("git version 2.37.9"), Some(false));
        assert_eq!(git_new_enough("git version 3.0"), Some(true));
        assert_eq!(git_new_enough("nonsense"), None);
    }

    /// A run of a sha256 clone is a sha256 repository, whatever git's default format is.
    #[test]
    fn a_run_takes_the_object_format_of_its_clone() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@e"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        std::fs::create_dir(&repo).unwrap();
        git(&["init", "-q", "--object-format=sha256", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "m"]);
        let (gitdir, wt) = (dir.path().join("git"), dir.path().join("work"));
        create(&repo, &gitdir, &wt, "b", "main", &dir.path().join("hooks")).unwrap();
        assert_eq!(
            read(&gitdir, &wt, &["rev-parse", "--show-object-format"]).unwrap(),
            "sha256"
        );
        assert!(commit(&gitdir, &wt, "HEAD").is_some());
    }

    /// A project that tracks the kept folder's name (a link elsewhere, a folder of its own) or whose
    /// own ignore file takes it back (`!*`) gets no run: the kept folder would be outside the work
    /// tree, or could be committed and counted as unsaved (Issue 1121).
    #[test]
    fn a_run_is_refused_when_the_project_tracks_the_kept_folder() {
        for case in ["link", "folder", "negated", "selective"] {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            let git = |args: &[&str]| {
                let o = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.name=t", "-c", "user.email=t@e"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            };
            std::fs::create_dir(&repo).unwrap();
            git(&["init", "-q", "-b", "main"]);
            let outside = dir.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            let added = match case {
                "link" => {
                    std::os::unix::fs::symlink(&outside, repo.join(KEEP)).unwrap();
                    KEEP
                }
                "folder" => {
                    std::fs::create_dir(repo.join(KEEP)).unwrap();
                    std::fs::write(repo.join(KEEP).join("tracked"), "x").unwrap();
                    KEEP
                }
                "negated" => {
                    std::fs::write(repo.join(".gitignore"), "!*\n").unwrap();
                    ".gitignore"
                }
                // Folders taken back, every file ignored but `*.md`: a design.md would show.
                _ => {
                    std::fs::write(repo.join(".gitignore"), "*\n!*/\n!*.md\n").unwrap();
                    git(&["add", "-f", ".gitignore"]);
                    ".gitignore"
                }
            };
            git(&["add", "-f", added]);
            git(&["commit", "-q", "-m", "m"]);
            let (gitdir, wt) = (dir.path().join("git"), dir.path().join("work"));
            let r = create(&repo, &gitdir, &wt, "b", "main", &dir.path().join("hooks"));
            let e = r.expect_err(&format!("{case}: a run was made over the kept folder"));
            assert!(e.contains(KEEP), "{case}: {e}");
            assert!(
                !wt.join(".git").exists(),
                "{case}: the work tree was finished: {e}"
            );
        }
    }

    /// A submodule counts only when its folder holds something: an empty one is not checked out.
    #[test]
    fn a_checked_out_submodule_is_found_from_the_index_alone() {
        let dir = tempfile::tempdir().unwrap();
        // As a run is laid out: the git folder outside the work tree.
        let wt = &dir.path().join("work");
        let gitdir = dir.path().join("git");
        std::fs::create_dir(wt).unwrap();
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        git(&[
            "init",
            "-q",
            "--separate-git-dir",
            &gitdir.to_string_lossy(),
        ]);
        let oid = "1111111111111111111111111111111111111111";
        for p in ["sub", "empty"] {
            git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{oid},{p}"),
            ]);
            std::fs::create_dir(wt.join(p)).unwrap();
        }
        assert!(checked_out_submodules(&gitdir, wt).unwrap().is_empty());
        std::fs::write(wt.join("sub/work.txt"), "unsaved\n").unwrap();
        assert_eq!(checked_out_submodules(&gitdir, wt).unwrap(), ["sub"]);
    }

    /// Issue 644: a folder strictly under its top goes into the top's holding folder; one gone is
    /// nothing; one not under the top, or a holding folder that is a link, is refused.
    #[test]
    fn take_out_moves_into_the_holding_folder_only_under_its_top() {
        let t = tempfile::tempdir().unwrap();
        let top = t.path().join("top");
        std::fs::create_dir_all(top.join("a/b")).unwrap();
        std::fs::write(top.join("a/b/f"), "x").unwrap();
        take_out(&top, &top.join("a")).unwrap();
        assert!(!top.join("a").exists());
        let held: Vec<_> = std::fs::read_dir(holding(&top))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(held.len(), 1);
        assert!(held[0].path().join("b/f").is_file());
        take_out(&top, &top.join("a")).unwrap();
        assert!(take_out(&top, &top).is_err());
        let other = t.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert!(take_out(&top, &other).is_err());
        assert!(other.exists());

        let linked = t.path().join("linked");
        std::fs::create_dir_all(linked.join("c")).unwrap();
        std::os::unix::fs::symlink(&other, holding(&linked)).unwrap();
        assert!(take_out(&linked, &linked.join("c")).is_err());
        assert!(linked.join("c").is_dir());
    }

    /// Issue 644: a document's entry is moved as itself: a link to `out/` moves as a link and
    /// `out/` stays; a dangling link moves too.
    #[test]
    fn take_out_entry_moves_a_link_as_a_link() {
        let t = tempfile::tempdir().unwrap();
        let docs = t.path().join("docs");
        let doc = docs.join("d");
        std::fs::create_dir_all(doc.join("out")).unwrap();
        std::fs::write(doc.join("out/report.md"), "kept").unwrap();
        std::os::unix::fs::symlink(doc.join("out"), doc.join("to-out")).unwrap();
        std::os::unix::fs::symlink(t.path().join("nowhere"), doc.join("dangling")).unwrap();
        take_out_entry(&docs, &doc, &doc.join("to-out")).unwrap();
        take_out_entry(&docs, &doc, &doc.join("dangling")).unwrap();
        assert!(doc.join("out/report.md").is_file());
        assert!(doc.join("to-out").symlink_metadata().is_err());
        assert!(doc.join("dangling").symlink_metadata().is_err());
        for e in std::fs::read_dir(holding(&docs)).unwrap().flatten() {
            assert!(e.file_type().unwrap().is_symlink());
            remove_entry(&e.path()).unwrap();
        }
        assert!(doc.join("out/report.md").is_file());
        assert!(take_out_entry(&docs, &docs, &docs.join("d")).is_err());
    }
}
