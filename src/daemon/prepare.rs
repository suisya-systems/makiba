//! Preparing a taken run (Issue M3-2): its workplace and its per-task settings file.
//!
//! A launch is prepared once its `run_taken` event exists (M3-1). Code: a repository of the run's
//! own (Issue 241, `run_repo`) with its work tree `$MAKIBA_WORKERS_DIR/<project>/<task_id>` and
//! its git folder `<state>/git/<task_id>`, borrowing the project's own repository's objects, on a
//! new branch from the project's default branch. Document: `$MAKIBA_DOCS_DIR/<task_id>/out/`, no git. Then
//! the agent module writes `<state>/settings/<task_id>.json`, the worker role's settings with the
//! task's added, and the worker's rules file is written where the agent reads it (spec sections
//! 2 and 9, Issue 134). The stage
//! moves `planned`, `worktree_ready`, `settings_ready`, each recorded before the next step, and
//! a launch already past a stage is not touched for it. Nothing is written inside a worktree
//! after it is made; a code launch sets the run's hooks path to the secret scanner's (Issue 136),
//! whose scripts then run the project's own hooks (Issue 236), and leaves the clone's own.
//!
//! Reading of the Issue where the spec is silent (reported to the secretary):
//! - (Owner) The project's own repository is `$MAKIBA_REPOS_DIR/<project>` (default
//!   `~/makiba-repos/<project>`); with no git repository there the launch fails. Preparation
//!   clones nothing: the verb `project` does (Issue 184).
//! - The new branch is named `runs.branch` when set, else `makiba/<task_id>`; it starts from
//!   `projects.default_branch`.
//! - (Owner) The workplace path is read from `run_launch.worktree`; `Places::workplace` computes
//!   it, for the dispatch verb to use when it makes the row.

use super::run_repo;
use super::suite_stuck::Mended;
use crate::agents::{self, Agent, Role, TaskSettings};
use crate::base::BaseDenies;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The folder under the scanner's hooks folder that holds the design markers (Issue 337), one file
/// per task, read by the worker's commit hook.
pub const DESIGN_WAIT: &str = "design-wait";

/// The folders preparation writes into.
#[derive(Clone)]
pub struct Places {
    pub workers: PathBuf,
    pub docs: PathBuf,
    pub repos: PathBuf,
    pub settings: PathBuf,
    /// `<state>/state.db`: denied to agents, whose `status` goes through the door (M4-2).
    pub state_db: PathBuf,
}

/// `$var`, else `~/<default>` (spec section 2).
fn dir_from_env(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(default)
    })
}

/// The repositories folder: `$MAKIBA_REPOS_DIR`, else `~/makiba-repos`.
pub fn repos_from_env() -> PathBuf {
    dir_from_env("MAKIBA_REPOS_DIR", "makiba-repos")
}

impl Places {
    /// `$MAKIBA_WORKERS_DIR` and `$MAKIBA_DOCS_DIR` with the defaults of spec section 2;
    /// the settings folder is `<state>/settings`.
    pub fn from_env(state: &Path) -> Places {
        Places {
            workers: dir_from_env("MAKIBA_WORKERS_DIR", "makiba-workers"),
            docs: dir_from_env("MAKIBA_DOCS_DIR", "makiba-docs"),
            repos: repos_from_env(),
            settings: state.join("settings"),
            state_db: state.join("state.db"),
        }
    }

    /// Where the workplace of a launch is (spec section 2): the worktree of a code task, or the
    /// working folder of a document task.
    pub fn workplace(&self, kind: &str, project: &str, task: &str) -> PathBuf {
        if kind == "document" {
            self.docs.join(task)
        } else {
            self.workers.join(project).join(task)
        }
    }
}

/// The person's git and GitHub CLI credential files, denied to a worker and the curator (Issue
/// 140): the ssh keys, git's plain credential store and the CLI's stored login, at their default
/// places and under `XDG_CONFIG_HOME` as this process has it. Folders, then files.
pub(crate) fn credentials() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = vec![
        PathBuf::from("~/.git-credentials"),
        PathBuf::from("~/.config/git/credentials"),
    ];
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
        let xdg = PathBuf::from(xdg);
        files.push(xdg.join("git/credentials"));
        files.push(xdg.join("gh/hosts.yml"));
    }
    (vec![PathBuf::from("~/.ssh")], files)
}

/// Each path absolute as this process reads it: a relative one (a relative `MAKIBA_PERSON_KEY`,
/// `MAKIBA_STATE_DIR` or `XDG_RUNTIME_DIR`) would be read from the agent's folder. The `~/` form
/// is the home's in both places and is kept.
fn absolute_unless_home(ps: Vec<PathBuf>) -> std::result::Result<Vec<PathBuf>, String> {
    ps.into_iter()
        .map(|p| {
            if p.starts_with("~") {
                Ok(p)
            } else {
                std::path::absolute(&p).map_err(|e| format!("{}: {e}", p.display()))
            }
        })
        .collect()
}

/// The folders, then the files, makibad denies a launch of `role` for read and write, beside the
/// role's own settings: the base's, the keys and the Claude reader's token (Issue 1748) where they
/// are now (`MAKIBA_PERSON_KEY` may move them), `state_db` with SQLite's side files, which hold the same rows, and for a role other than
/// the secretary the person's git credentials (Issue 140, line L-K2).
fn runtime_denies(
    role: Role,
    denies: &BaseDenies,
    state_db: &Path,
) -> std::result::Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let (cred_dirs, cred_files) = if role == Role::Secretary {
        (vec![], vec![])
    } else {
        credentials()
    };
    let state_db = state_db.display().to_string();
    let dirs = absolute_unless_home(
        [
            &denies.resolved[..],
            &denies.folders[..],
            &cred_dirs[..],
            // The approval key's staging folder (Issue 590), for every role.
            &[crate::cli::approval_staging_path()][..],
        ]
        .concat(),
    )?;
    let files = absolute_unless_home(
        [
            &[
                crate::cli::person_key_path(),
                crate::cli::gate_key_path(),
                crate::cli::approval_key_path(),
                crate::cli::operator_key_path(),
                crate::cli::reader_token_path(),
                PathBuf::from(&state_db),
                PathBuf::from(format!("{state_db}-wal")),
                PathBuf::from(format!("{state_db}-shm")),
            ][..],
            &cred_files[..],
        ]
        .concat(),
    )?;
    Ok((dirs, files))
}

/// A path the person named for the secretary that its Bash's `allowRead` does not get as one
/// (Issue 2096).
pub(crate) struct LeftOut {
    /// As named.
    pub path: String,
    /// `pattern`, `mount`, `home`, `deny` or `private`.
    pub why: &'static str,
    /// Of a `deny`: the `denyRead` entry it would reopen, as that list spells it.
    pub entry: Option<String>,
    pub reason: String,
}

/// Whether the sandbox reads `p`, as spelled or resolved, as a pattern: the characters are
/// `read_scope::plain`'s (Issue 2117).
fn wild(p: &Path) -> bool {
    use crate::agents::read_scope::plain;
    !plain(&p.to_string_lossy())
        || !plain(&crate::hooks::worker_boundary::resolve(p).to_string_lossy())
}

/// Split the paths the person named into those the secretary's Bash is granted and those left out
/// of it, given its `denyRead` entries `deny` as spelled: left out is a path the sandbox reads as
/// a pattern, one `read_scope::allowed` does not keep as a tool's, and one
/// `secretary_reads::checked` refuses (Issue 2101). The launch grants by it and `config set`
/// answers with it (Issue 2096).
fn named_left_out(
    named: &[PathBuf],
    deny: &[String],
    home: &Path,
    mount_root: &Path,
) -> (Vec<PathBuf>, Vec<LeftOut>) {
    use crate::agents::read_scope;
    use crate::hooks::worker_boundary::resolve;
    let (real_home, real_mount) = (resolve(home), resolve(mount_root));
    let mut kept = Vec::new();
    let mut left = Vec::new();
    for p in named {
        let one = std::slice::from_ref(p);
        let refused = crate::hooks::secretary_reads::checked(one, home)
            .1
            .pop()
            .map(|(_, why)| why);
        let met = read_scope::allowed(&[], one, deny, home, mount_root)
            .left
            .pop()
            .map(|(_, met)| met);
        let mut entry = None;
        let (why, reason) = if wild(p) {
            ("pattern", "the sandbox reads it as a pattern".to_string())
        } else if let Some(met) = met {
            let why = if met == real_home {
                "home"
            } else if met == real_mount {
                "mount"
            } else {
                entry = deny
                    .iter()
                    .find(|d| read_scope::expand(d, &real_home, Path::new("/")) == met)
                    .cloned();
                "deny"
            };
            (why, format!("it would reopen {}", met.display()))
        } else if refused.is_some() {
            ("private", String::new())
        } else {
            kept.push(p.clone());
            continue;
        };
        left.push(LeftOut {
            path: p.to_string_lossy().into_owned(),
            why,
            entry,
            reason: refused.unwrap_or(reason),
        });
    }
    (kept, left)
}

/// The `left_out` of `named` at the secretary's next launch (Issue 2096), by the deny list that
/// launch writes: its role's, `runtime_denies` of `state_db` and the base's `denies`, the private
/// places, the doors folder (Issue 2509), the targets it closes and the account's own folders
/// (`read_scope::user_folders`, Issue 2618). `None` when the list cannot be built.
pub(crate) fn secretary_left_out(
    named: &[PathBuf],
    state_db: &Path,
    denies: &BaseDenies,
) -> Option<Vec<LeftOut>> {
    use crate::agents::read_scope;
    if named.is_empty() {
        return Some(Vec::new());
    }
    let home = read_scope::home()?;
    let (dirs, files) = runtime_denies(Role::Secretary, denies, state_db).ok()?;
    let mut deny = agents::secretary_deny_read(&dirs, &files).ok()?;
    // The launch denies the doors folder beside its settings folder, `<state>/settings`.
    deny.push(
        agents::doors_dir(&state_db.with_file_name("settings").join("secretary.json"))
            .display()
            .to_string(),
    );
    let mut closed = read_scope::tool_reach(&home).closed;
    closed.extend(read_scope::user_folders().ok()?);
    deny.extend(closed.iter().map(|c| c.display().to_string()));
    let mount = Path::new(read_scope::MOUNT_ROOT);
    Some(named_left_out(named, &deny, &home, mount).1)
}

/// `<state>/tmp`, where each launch's own temporary folder is (Issue 243).
pub fn tmp_root(settings: &Path) -> PathBuf {
    settings.with_file_name("tmp")
}

/// The temporary folder of launch `id` (`run_launch.id`): `<state>/tmp/<id>`, absolute. A row id
/// keeps the path short whatever the task id, and a resume, a new row, gets a new one.
pub fn tmp_dir(settings: &Path, id: i64) -> PathBuf {
    let dir = tmp_root(settings).join(id.to_string());
    std::path::absolute(&dir).unwrap_or(dir)
}

/// Make launch `id`'s temporary folder, mode 0700 (its parent too, when it makes it).
fn make_tmp_dir(settings: &Path, id: i64) -> std::result::Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = tmp_dir(settings, id);
    let shown = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(shown)?;
    // Already there (a pass cut short): the mode as if made now.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(shown)?;
    Ok(dir)
}

/// The short roots of this process (Issue 2663): the folders that hold the temporary folders of
/// launches whose `<state>/tmp/<id>` is too long a path for the agent program.
struct ShortRoots {
    /// `read_scope::default_short_root`, and the one the person named, if any. The links of the
    /// folder above each are resolved, never the root's own name: it may not be a link.
    all: Vec<PathBuf>,
    /// The one `read_scope::SHORT_TMP_VAR` names.
    named: Option<PathBuf>,
}

impl ShortRoots {
    /// The root new folders are made in.
    fn used(&self) -> &Path {
        self.all.last().expect("the default root")
    }

    /// The roots, each fit to stand in the sandbox's lists: a literal path that is no folder of
    /// `held` (the home and makiba's own places) and none above one. Otherwise why not.
    fn from_env(held: &[PathBuf]) -> std::result::Result<ShortRoots, String> {
        let mut all = Vec::new();
        for spelled in spelled_roots() {
            all.push(short_root(&spelled, held).map_err(|why| {
                format!(
                    "{} cannot hold the temporary folders of launches: {why}; name another folder in {}",
                    spelled.display(),
                    crate::agents::read_scope::SHORT_TMP_VAR
                )
            })?);
        }
        let named = all.get(1).cloned();
        Ok(ShortRoots { all, named })
    }
}

/// The default short root, then the one makibad's environment names, if any, as spelled.
fn spelled_roots() -> impl Iterator<Item = PathBuf> {
    use crate::agents::read_scope::{SHORT_TMP_VAR, default_short_root};
    let named = std::env::var_os(SHORT_TMP_VAR)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    std::iter::once(default_short_root()).chain(named)
}

/// `spelled` as a short root, the links above its last name resolved (`ShortRoots::from_env`).
fn short_root(spelled: &Path, held: &[PathBuf]) -> std::result::Result<PathBuf, String> {
    use crate::agents::read_scope::plain;
    use crate::hooks::worker_boundary::resolve;
    if !spelled.is_absolute() {
        return Err("it is not an absolute path".into());
    }
    let (Some(above), Some(name)) = (spelled.parent(), spelled.file_name()) else {
        return Err("its last part is no folder's name".into());
    };
    let root = resolve(above).join(name);
    let leads = resolve(spelled);
    for p in [spelled, &root, &leads] {
        if !p.to_str().is_some_and(plain) {
            return Err("the sandbox would not read it as the path it spells".into());
        }
    }
    for h in held.iter().map(|h| resolve(h)) {
        if h.starts_with(&root) || h.starts_with(&leads) {
            return Err(format!("it is or holds {}", h.display()));
        }
    }
    Ok(root)
}

/// The name of a short folder as `mkdtemp` takes it: each `X` becomes a random letter or digit.
const SHORT_NAME: &str = "XXXXXX";

/// Make a folder of mode 0700 with a random name of its own in `root`.
fn make_short_dir(root: &Path) -> std::result::Result<PathBuf, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let template = root.join(SHORT_NAME);
    let shown = |e: std::io::Error| format!("{}: {e}", template.display());
    let mut path = std::ffi::CString::new(template.as_os_str().as_bytes())
        .map_err(|e| shown(e.into()))?
        .into_bytes_with_nul();
    // SAFETY: `path` ends in one NUL, and `mkdtemp` writes only over the six `X` before it.
    if unsafe { libc::mkdtemp(path.as_mut_ptr().cast()) }.is_null() {
        return Err(shown(std::io::Error::last_os_error()));
    }
    path.pop();
    Ok(PathBuf::from(std::ffi::OsString::from_vec(path)))
}

/// Make the temporary folder of launch `id` where an agent program with the limit `limit` can use
/// it (Issue 2663): `<state>/tmp/<id>` where that path fits, else a short folder in the root in
/// use, which `<state>/tmp/<id>` then names as a symbolic link: the record of where the folder
/// is, in a folder no agent can write. The folder is made first, so a stop in between leaves one
/// empty folder. No launch gets the shared folder: with no short place the reason is returned.
fn make_launch_tmp(
    settings: &Path,
    id: i64,
    limit: &agents::TmpLimit,
    roots: &ShortRoots,
) -> std::result::Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let own = tmp_dir(settings, id);
    // A pass cut short: its link and folder go, and the launch gets a new one.
    if own.is_symlink() {
        take_out_tmp(settings, id)?;
    }
    let real = crate::hooks::worker_boundary::resolve(&own);
    if limit.fits(&own) && limit.fits(&real) {
        return make_tmp_dir(settings, id);
    }
    let root = roots.used();
    let made = if limit.fits(&root.join(SHORT_NAME)) {
        crate::base::socket_len::make_own_folder(root).and_then(|()| {
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("{}: {e}", root.display()))?;
            make_short_dir(root)
        })
    } else {
        Err(format!("a folder in {} is too long too", root.display()))
    };
    let dir = made.map_err(|why| {
        format!(
            "this launch has no temporary folder its commands could use: {} has {} bytes and the agent program takes {}; {why}; name a short folder of yours in {}",
            own.display(),
            own.as_os_str().len().max(real.as_os_str().len()),
            limit.longest(),
            crate::agents::read_scope::SHORT_TMP_VAR
        )
    })?;
    let linked = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(tmp_root(settings))
        .map_err(|e| e.to_string())
        // A folder there was made under another limit by a pass cut short.
        .and_then(|()| run_repo::take_out(&tmp_root(settings), &own))
        .and_then(|()| std::os::unix::fs::symlink(&dir, &own).map_err(|e| e.to_string()));
    if let Err(e) = linked {
        let _ = std::fs::remove_dir(&dir);
        return Err(format!("{}: {e}", own.display()));
    }
    Ok(dir)
}

/// The temporary folder of launch `id`: where its link leads (Issue 2663), else `<state>/tmp/<id>`.
pub fn launch_tmp(settings: &Path, id: i64) -> PathBuf {
    let own = tmp_dir(settings, id);
    std::fs::read_link(&own).unwrap_or(own)
}

/// Take the temporary folder of launch `id` out of its place (`run_repo::take_out`), a short one
/// (Issue 2663) with its link. A link whose folder is gone is removed alone; so is one that leads
/// anywhere but to a folder of this user right in a short root, which is said and left.
pub fn take_out_tmp(settings: &Path, id: i64) -> std::result::Result<(), String> {
    let own = tmp_dir(settings, id);
    let Ok(target) = std::fs::read_link(&own) else {
        return run_repo::take_out(&tmp_root(settings), &own);
    };
    match short_dir_root(&target) {
        Ok(Some(root)) => run_repo::take_out(&root, &target)?,
        Ok(None) => {}
        Err(why) => eprintln!(
            "makibad: {} leads to {}, which is not removed: {why}",
            own.display(),
            target.display()
        ),
    }
    match std::fs::remove_file(&own) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", own.display()))
        }
        _ => Ok(()),
    }
}

/// The short root that holds the launch folder `target`; `None` when `target` is gone. Otherwise
/// why it is not one makibad may remove.
fn short_dir_root(target: &Path) -> std::result::Result<Option<PathBuf>, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = match target.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(m) => m,
    };
    let hidden = |n: &std::ffi::OsStr| n.to_string_lossy().starts_with('.');
    let root = roots_there()
        .into_iter()
        .find(|r| target.parent() == Some(r) && !target.file_name().is_none_or(hidden))
        .ok_or("it is not a launch's folder in a short root")?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
        return Err("it is not a folder of this user".into());
    }
    Ok(Some(root))
}

/// The short roots that are there and this user's own.
fn roots_there() -> Vec<PathBuf> {
    spelled_roots()
        .filter_map(|r| short_root(&r, &[]).ok())
        .filter(|r| crate::base::socket_len::check_own_folder(r).is_ok())
        .collect()
}

/// The holding folders of the short roots (Issue 2663), for `run_repo::empty_holding`: of each
/// root that is this user's own or not there yet. Another user's is not looked at.
pub fn short_holdings() -> Vec<PathBuf> {
    spelled_roots()
        .filter_map(|r| short_root(&r, &[]).ok())
        .filter(|r| {
            let gone = std::io::ErrorKind::NotFound;
            r.symlink_metadata().is_err_and(|e| e.kind() == gone)
                || crate::base::socket_len::check_own_folder(r).is_ok()
        })
        .map(|r| run_repo::holding(&r))
        .collect()
}

/// Refuse the launch whose finished settings file is `file` unless they open its temporary folder
/// `tmp` to it and nothing else in or above a short root (Issue 2663): a place granted for another
/// reason that is, holds or lies inside one would open the folders of other launches.
fn check_short_tmp(
    file: &Path,
    home: &Path,
    tmp: &Path,
    roots: &ShortRoots,
) -> std::result::Result<(), String> {
    use crate::agents::read_scope::{Lists, SHORT_TMP_VAR, expand};
    use crate::hooks::worker_boundary::resolve;
    let shown = |e: String| format!("{}: {e}", file.display());
    let text = std::fs::read_to_string(file).map_err(|e| shown(e.to_string()))?;
    let settings: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| shown(e.to_string()))?;
    let list = |key: &str| -> Vec<PathBuf> {
        settings["sandbox"]["filesystem"][key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(|s| expand(s, home, Path::new("/")))
            .collect()
    };
    let (write, read) = (list("allowWrite"), list("allowRead"));
    let own = resolve(tmp);
    if !write.contains(&own) || !Lists::of(&settings, home).may_read(&own) {
        return Err(format!(
            "the settings of this launch do not open its own temporary folder {}",
            own.display()
        ));
    }
    for entry in write.iter().chain(&read).filter(|e| **e != own) {
        if let Some(root) = roots
            .all
            .iter()
            .find(|r| entry.starts_with(r) || r.starts_with(entry))
        {
            return Err(format!(
                "{} is open to this launch and is, holds or lies inside {}, where other launches may have their temporary folders; name another folder in {SHORT_TMP_VAR}",
                entry.display(),
                root.display()
            ));
        }
    }
    Ok(())
}

/// The GitHub CLI's configuration folder, as gh finds it: `GH_CONFIG_DIR` when non-empty, else
/// `$XDG_CONFIG_HOME/gh` when that is non-empty, else `<home>/.config/gh` (Issue 2032).
fn gh_config_dir(home: &Path) -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    match (var("GH_CONFIG_DIR"), var("XDG_CONFIG_HOME")) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(config)) => PathBuf::from(config).join("gh"),
        (None, None) => home.join(".config/gh"),
    }
}

/// The secretary's memory folder for the working folder `workplace`, under the state folder
/// above `settings`, made (Issues 930, 1056); `None`, said on standard error, when it cannot be
/// made.
///
/// Made for the first time, it starts as a copy of the folder Claude Code kept the memory in
/// before (`<config>/projects/<slug>/memory`), when there is one; that folder is left as it is.
/// The copy is made beside it and renamed into place, so a copy cut short is made again at the
/// next launch, and a folder already there is never copied over.
///
/// A symbolic link at the memory folder or at its parent `<state>/memory` is refused before
/// anything is written there (Issue 1054): it would widen the secretary's write surface to
/// wherever it points.
fn secretary_memory(agent: &dyn Agent, settings: &Path, workplace: &Path) -> Option<PathBuf> {
    let state = settings.parent().unwrap_or(Path::new("."));
    let made = agent.memory_dir(state, workplace).and_then(|dir| {
        for p in dir.parent().into_iter().chain([dir.as_path()]) {
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(std::io::Error::other(format!("{}: is a link", p.display())));
            }
        }
        let old = agent.default_memory_dir(workplace).filter(|o| o.is_dir());
        if let Some(old) = old.filter(|_| !dir.exists()) {
            copy_memory(&old, &dir)?;
        }
        std::fs::create_dir_all(&dir)
            .map(|()| dir.clone())
            .map_err(|e| std::io::Error::other(format!("{}: {e}", dir.display())))
    });
    match made {
        Ok(dir) => Some(dir),
        Err(e) => {
            eprintln!("makibad: the secretary's memory folder: {e}; it stays read-only");
            None
        }
    }
}

/// Copy the memory folder `old` to `dir` (Issue 1056): into `<dir>.partial` first, then renamed.
fn copy_memory(old: &Path, dir: &Path) -> std::io::Result<()> {
    let mut partial = dir.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let shown =
        |p: &Path, e: std::io::Error| std::io::Error::other(format!("{}: {e}", p.display()));
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(|e| shown(&partial, e))?;
    }
    copy_tree(old, &partial).map_err(|e| shown(old, e))?;
    std::fs::rename(&partial, dir).map_err(|e| shown(dir, e))
}

/// Copy the folders and plain files under `from` into `to`; anything else is left out.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub struct Prepare {
    places: Places,
    /// What the base says a role must not reach (spec section 6.2).
    denies: BaseDenies,
    /// Issue 2050: how makibad's last write of the list of known private strings went (Issue
    /// 2051's pass), as the push is told; a failed one may leave an older file readable.
    list_written: std::sync::Mutex<std::result::Result<(), String>>,
    /// Issue 2050: the machine's strings that pass puts in every write of the list, derived at
    /// makibad's start; `None` until it is told.
    list_machine: std::sync::Mutex<Option<Vec<crate::hooks::private_strings::Known>>>,
    /// Issue 2812: per held task, when the project's hold list was last read for its marker and
    /// what was found (`hold_unreadable`).
    hold_read: std::sync::Mutex<HashMap<String, (std::time::Instant, Option<&'static str>)>>,
    /// Whether the settings are written for macOS, where they name the agents' shell (Issue 2724).
    macos: bool,
}

/// Issue 2812: how old a reading of the hold list may be for a marker.
const HOLD_READ: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone)]
struct Launch {
    id: i64,
    /// `None`: a launch without a run (Issue 166); `project` and `default_branch` are empty then.
    task: Option<String>,
    role: String,
    project: String,
    default_branch: String,
    branch: Option<String>,
    kind: String,
    agent: String,
    stage: String,
    worktree: String,
    spawn: String,
    /// The `landed` of the run's `belt_dispatched` (Issue 490): the merges its start must hold.
    landed: Option<String>,
}

impl Prepare {
    pub fn new(places: Places, denies: BaseDenies) -> Prepare {
        Prepare {
            places,
            denies,
            list_written: std::sync::Mutex::new(Ok(())),
            list_machine: std::sync::Mutex::new(None),
            hold_read: Default::default(),
            macos: cfg!(target_os = "macos"),
        }
    }

    /// `macos` in place of this system's own answer, for a test (Issue 2724).
    pub fn for_macos(mut self, macos: bool) -> Prepare {
        self.macos = macos;
        self
    }

    /// Issue 2050: the machine's strings makibad's pass writes into the list, as derived at its
    /// start (`PrivateRepos::machine`).
    pub fn private_strings_machine(&self, machine: Vec<crate::hooks::private_strings::Known>) {
        *self
            .list_machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(machine);
    }

    /// Issue 2050: how makibad's last write of the list of known private strings went; while it
    /// failed, no curator is launched.
    pub fn private_strings_refreshed(&self, done: std::result::Result<(), String>) {
        *self
            .list_written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = done;
    }

    /// The taken launches still `planned` or `worktree_ready`.
    fn taken(w: &StateWriter) -> Result<Vec<Launch>> {
        let mut st = w.conn().prepare(
            "SELECT l.id, r.task_id, l.role, COALESCE(p.slug, ''),
                    COALESCE(p.default_branch, 'main'),
                    r.branch, l.kind, l.agent, l.stage, l.worktree, l.spawn_id,
                    (SELECT json_extract(b.payload_json, '$.landed') FROM events b
                     WHERE b.run_id = r.id AND b.kind = 'belt_dispatched'
                     ORDER BY b.id DESC LIMIT 1)
             FROM run_launch l LEFT JOIN runs r ON r.id = l.run_id
             LEFT JOIN projects p ON p.id = r.project_id
             WHERE l.stage IN ('planned', 'worktree_ready')
               AND (l.run_id IS NULL
                    OR EXISTS (SELECT 1 FROM events e WHERE e.kind = 'run_taken'
                               AND json_valid(e.payload_json)
                               AND json_extract(e.payload_json, '$.spawn_id') = +l.spawn_id))
             ORDER BY l.id",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(Launch {
                    id: r.get(0)?,
                    task: r.get(1)?,
                    role: r.get(2)?,
                    project: r.get(3)?,
                    default_branch: r.get(4)?,
                    branch: r.get(5)?,
                    kind: r.get(6)?,
                    agent: r.get(7)?,
                    stage: r.get(8)?,
                    worktree: r.get(9)?,
                    spawn: r.get(10)?,
                    landed: r.get(11)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// One pass: moves every taken launch still `planned` or `worktree_ready` as far as it goes.
    /// Returns the task ids that reached `settings_ready`. Each stage is written only over the one
    /// read (Issue 163): a launch moved meanwhile by somebody else is left as it is. A launch that cannot be prepared goes
    /// through the failure path of M3-6 (Issue 124): `worker_spawn_failed` with the stage and the
    /// reason, the launch and its run `failed`, and a notice to the secretary, in one transaction.
    pub fn pass(&self, w: &StateWriter) -> Result<Vec<String>> {
        // Kept until the ledger changes (Issue 2562).
        let launches = w.kept("prepare: launches", || Self::taken(w))?;
        let mut ready = Vec::new();
        for l in launches {
            match self.prepare(w, &l) {
                Ok(true) => ready.push(l.task.unwrap_or(l.role)),
                // Moved by somebody else (a close, `makiba down`): left as it is (Issue 163).
                Ok(false) => {}
                Err(why) => {
                    // The stage it got to: `prepare` may have moved it past the one read.
                    let stage: String = w.conn().query_row(
                        "SELECT stage FROM run_launch WHERE id = ?1",
                        [l.id],
                        |r| r.get(0),
                    )?;
                    if matches!(stage.as_str(), "planned" | "worktree_ready") {
                        let task = l.task.as_deref();
                        super::verify::fail(
                            w,
                            l.id,
                            task,
                            &l.spawn,
                            &stage,
                            &why,
                            &super::verify::Sight::none(),
                        )?;
                    }
                }
            }
        }
        // Issue 634: on the loop too, so a launch over since the start does not keep its folder
        // until the run's close or the next start.
        if let Err(e) = self.sweep(w) {
            eprintln!("makibad: the temporary folders of launches that are over: {e}");
        }
        Ok(ready)
    }

    /// At `makibad`'s start (Issue 243) and at the end of every pass (Issue 634): the temporary
    /// folder of every launch that is over goes, decided by the rows alone (never by a terminal
    /// being absent, never by a folder's name):
    /// the launch `failed` while it was prepared (its `worker_spawn_failed` names `planned` or
    /// `worktree_ready`: no process was started), or a later launch of its run (of its role, for
    /// a launch without a run) `verified`. A launch that failed later may keep its terminal for
    /// inspection, so its folder stays until the run's close, which ends the terminals first. A
    /// folder no such row names is left. Only the launches whose folder is still there are looked
    /// up (Issue 634): the pass runs every tick, and its cost follows the folders present, not the
    /// launches' whole history. The failure of a run's launch is looked up among its run's own
    /// events (`idx_events_run`, Issue 920; the failure path writes the event with the launch's
    /// run), so its cost follows that run's events, not other runs' failures; a launch without a
    /// run is looked up among all failures.
    pub fn sweep(&self, w: &StateWriter) -> Result<()> {
        let root = tmp_root(&self.places.settings);
        let present: Vec<i64> = match std::fs::read_dir(&root) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let id: i64 = name.parse().ok()?;
                    (id.to_string() == name).then_some(id)
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                eprintln!(
                    "makibad: the temporary folders under {}: {e}",
                    root.display()
                );
                Vec::new()
            }
        };
        if present.is_empty() {
            return Ok(());
        }
        let ids: Vec<i64> = w
            .conn()
            .prepare(
                "SELECT l.id FROM run_launch l
                 WHERE l.id IN (SELECT value FROM json_each(?1))
                   AND ((l.stage = 'failed'
                        AND l.run_id IS NOT NULL
                        AND EXISTS (SELECT 1 FROM events e
                                    WHERE e.run_id = l.run_id
                                      AND +e.kind = 'worker_spawn_failed'
                                      AND json_valid(e.payload_json)
                                      AND json_extract(e.payload_json, '$.spawn_id') = +l.spawn_id
                                      AND json_extract(e.payload_json, '$.stage')
                                          IN ('planned', 'worktree_ready')))
                    OR (l.stage = 'failed'
                        AND l.run_id IS NULL
                        AND EXISTS (SELECT 1 FROM events e
                                    WHERE e.kind = 'worker_spawn_failed'
                                      AND json_valid(e.payload_json)
                                      AND json_extract(e.payload_json, '$.spawn_id') = +l.spawn_id
                                      AND json_extract(e.payload_json, '$.stage')
                                          IN ('planned', 'worktree_ready')))
                    OR EXISTS (SELECT 1 FROM run_launch n
                               WHERE n.id > l.id AND n.stage = 'verified'
                                 AND (n.run_id = l.run_id
                                      OR (n.run_id IS NULL AND l.run_id IS NULL
                                          AND n.role = l.role))))",
            )?
            .query_map([serde_json::Value::from(present).to_string()], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in ids {
            if let Err(e) = take_out_tmp(&self.places.settings, id) {
                eprintln!("makibad: the temporary folder of launch {id}: {e}");
            }
        }
        Ok(())
    }

    /// The tasks that may have a design marker, each with whether its run is over.
    fn may_be_marked(w: &StateWriter) -> Result<Vec<(String, bool)>> {
        let rows = w
            .conn()
            .prepare(
                "SELECT DISTINCT r.task_id, r.status IN ('completed', 'abandoned')
                 FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE (e.kind = 'delegate_sent'
                        AND json_extract(e.payload_json, '$.design_first') = 1)
                    OR (e.kind = 'change_kept'
                        AND json_array_length(e.payload_json, '$.held') > 0)",
            )?
            .query_map([], |r| r.try_into())?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Issue 337 (line L-K13): the marker `<state>/git-hooks/design-wait/<task>` that the worker's
    /// commit hook reads (`hooks::test_commit::design_wait`), kept in agreement with the ledger
    /// for every run dispatched design-first: present, holding the reason, while
    /// `push::design_wait` gives one and the run is not completed or abandoned; absent otherwise.
    /// Run each pass after `pass`, from committed records only, so an approval is seen at the next
    /// pass after its transaction and a write that failed is tried again. The marker is a
    /// projection of the ledger: `makibad` never reads it for a decision; the push holds the line.
    /// Issue 2812: the same for every run whose `keep` found a held path (`change_kept`, `held`).
    pub fn design_markers(&self, w: &StateWriter) -> Result<()> {
        // The list is kept until the ledger changes (Issue 2562); each marker file is looked at now.
        let tasks = w.kept("prepare: may be marked", || Self::may_be_marked(w))?;
        let dir = self.hooks_dir().map(|d| d.join(DESIGN_WAIT));
        for (task, over) in tasks {
            // A run that is over has nothing left to do once its marker is gone.
            if over && matches!(&dir, Ok(d) if !d.join(&task).exists()) {
                continue;
            }
            if let Err(e) = self.design_marker(w, &task) {
                eprintln!("makibad: the design marker of {task}: {e}");
            }
        }
        Ok(())
    }

    /// The full-suite grant's markers made to agree with the ledger (Issue 667, line S-1):
    /// `<hooks path>/suite-grant/<task>` holds the id of the grant's `suite_granted` for each run
    /// that holds it (`suite::granted`), and every other file of that folder is removed. The
    /// worker's hook `full-suite` reads them. The door and the hand-off of makibad's loop make
    /// them agree too, once their write is committed (`suite::markers_agree`, Issue 1244).
    ///
    /// The ledger is read and the files written under the write lock (an IMMEDIATE transaction,
    /// read only), so that a grant, a release or a report of the door, whose markers are made to
    /// agree under that lock after its commit, comes wholly before or after and is not undone by a
    /// stale read.
    pub fn suite_markers(&self, w: &StateWriter) -> std::result::Result<(), String> {
        self.mend_suite_markers(w).result()
    }

    /// `suite_markers`, with what could not be mended path by path, for the anomaly of a marker
    /// that cannot be removed (`suite_stuck`, Issue 2797).
    pub fn mend_suite_markers(&self, w: &StateWriter) -> Mended {
        // Issue 727: without the lock the read may be stale, so nothing is written this pass.
        if let Err(e) = w.begin_as("suite markers") {
            return Mended::Unknown(format!("the write lock: {e}"));
        }
        let r = self.suite_markers_locked(w);
        let _ = w.rollback();
        r.unwrap_or_else(Mended::Unknown)
    }

    fn suite_markers_locked(&self, w: &StateWriter) -> std::result::Result<Mended, String> {
        let holders = super::suite::granted(w.conn()).map_err(|e| format!("the grants: {e}"))?;
        let dir = self.hooks_dir()?.join(super::suite::SUITE_GRANT);
        // Issue 1253: the strays go first, and every marker is tried: a write that fails (a full
        // disk, a non-file at a holder's path) leaves no ended grant allowed, nor another
        // holder's marker unwritten. Every failure is returned, for the caller to log.
        let (mut unlisted, mut stuck, mut unwritten) = (None, Vec::new(), Vec::new());
        // The folder is held open: what is listed is removed from the folder that was listed.
        let markers = super::suite::Markers::open(&dir).unwrap_or_else(|e| {
            unlisted = Some(e.to_string());
            None
        });
        if let Some(markers) = &markers {
            let names = markers.list().unwrap_or_else(|e| vec![Err(e)]);
            super::crash::hold("suite_markers_listed");
            for name in names {
                match name {
                    Err(e) => unlisted = Some(e.to_string()),
                    Ok(name) if holders.iter().any(|h| name == *h.task) => {}
                    Ok(name) => {
                        if let Err(e) = markers.remove(&name) {
                            stuck.push((dir.join(name), e.to_string()));
                        }
                    }
                }
            }
        }
        for h in &holders {
            let written = match &markers {
                Some(markers) if markers.names(&h.task, h.event) => Ok(()),
                Some(markers) => markers.write(&h.task, h.event),
                None => super::suite::write_marker(&dir, &h.task, h.event),
            };
            if let Err(e) = written {
                unwritten.push(format!("{}: {e}", dir.join(&h.task).display()));
            }
        }
        Ok(Mended::Known {
            dir,
            unlisted,
            stuck,
            unwritten,
        })
    }

    /// Issue 2812: `design_approval::hold_unreadable`, read again at most every `HOLD_READ`: the
    /// markers are made to agree each pass, and this one reads git. The push reads it afresh.
    fn hold_unreadable(
        &self,
        w: &StateWriter,
        task: &str,
    ) -> rusqlite::Result<Option<&'static str>> {
        let mut read = self
            .hold_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, found)) = read.get(task)
            && at.elapsed() < HOLD_READ
        {
            return Ok(*found);
        }
        let found = super::design_approval::hold_unreadable(w.conn(), &self.places.repos, task)?;
        read.insert(task.to_string(), (std::time::Instant::now(), found));
        Ok(found)
    }

    /// The marker of `task` made to agree with the ledger (`design_markers`).
    fn design_marker(&self, w: &StateWriter, task: &str) -> std::result::Result<(), String> {
        let db = |e: rusqlite::Error| format!("the design approval of {task}: {e}");
        let open: bool = w
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1
                                AND status NOT IN ('completed', 'abandoned'))",
                [task],
                |r| r.get(0),
            )
            .map_err(db)?;
        let why = if open {
            super::push::design_wait_with(w.conn(), task, &|| self.hold_unreadable(w, task))
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        let dir = self.hooks_dir()?.join(DESIGN_WAIT);
        let marker = dir.join(task);
        match why {
            Some(why) => {
                if std::fs::read_to_string(&marker).ok().as_deref() != Some(why.as_str()) {
                    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    std::fs::write(&marker, why)
                        .map_err(|e| format!("{}: {e}", marker.display()))?;
                }
            }
            None => match std::fs::remove_file(&marker) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{}: {e}", marker.display()));
                }
                _ => {}
            },
        }
        Ok(())
    }

    /// `Ok(false)`: a stage update found the launch moved by somebody else; nothing more is done.
    fn prepare(&self, w: &StateWriter, l: &Launch) -> std::result::Result<bool, String> {
        let db = |e: crate::db::Error| e.to_string();
        let one = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\']);
        if let Some(task) = &l.task
            && (!one(task) || !one(&l.project))
        {
            return Err(format!("task id or project is not a plain name: {task:?}"));
        }
        let (_, role) = super::launch::roles(&l.role)
            .ok_or_else(|| format!("no launch role named {:?}", l.role))?;
        let workplace = PathBuf::from(&l.worktree);
        if l.stage == "planned" {
            // Issue 2007: where the run's work tree stands before any worker has had it.
            let mut start = None;
            // A launch without a run starts in its folder (Issue 166); a document task in its own.
            if l.task.is_none() {
                std::fs::create_dir_all(&workplace).map_err(|e| e.to_string())?;
            } else if l.kind == "document" {
                std::fs::create_dir_all(workplace.join("out")).map_err(|e| e.to_string())?;
            } else {
                self.add_worktree(l, &workplace)?;
                let task = l.task.as_deref().unwrap_or_default();
                let gitdir = run_repo::dir(&self.places.settings, task);
                start = run_repo::commit(&gitdir, &workplace, "HEAD");
            }
            super::crash::hold("worktree_ready");
            // The record of the start goes first: the stage never says `worktree_ready` without
            // it. A launch stopped between the two is still `planned`, prepared again.
            if let Some(start) = &start {
                // The first record stays: a launch prepared again finds the worker's own HEAD.
                let recorded: bool = w
                    .conn()
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                         WHERE r.task_id = ?1 AND e.kind = 'run_worktree_made')",
                        [l.task.as_deref()],
                        |q| q.get(0),
                    )
                    .map_err(|e| db(e.into()))?;
                if !recorded {
                    write_event(
                        w,
                        "run_worktree_made",
                        "makibad",
                        l.task.as_deref(),
                        &serde_json::json!({"start": start}),
                    )
                    .map_err(db)?;
                }
            }
            let n = w
                .write(|| {
                    w.conn().execute(
                        "UPDATE run_launch SET stage = 'worktree_ready'
                         WHERE id = ?1 AND stage = 'planned'",
                        [l.id],
                    )
                })
                .map_err(|e| db(e.into()))?;
            if n == 0 {
                return Ok(false);
            }
            super::crash::point("worktree_ready");
        }
        let agent: Box<dyn Agent> = agents::by_name(&l.agent)
            .ok_or_else(|| format!("no agent module named {:?}", l.agent))?;
        std::fs::create_dir_all(&self.places.settings).map_err(|e| e.to_string())?;
        // The test agent reads no rules file, and its tests leave the share folder at its default.
        if agent.name() != "fake" {
            agents::on_path("claude")
                .ok_or("no `claude` program on PATH, where `makiba up` checked it")?;
            agents::write_rules(role).map_err(|e| format!("the rules file: {e}"))?;
            agents::link_entry_point().map_err(|e| format!("the hooks' entry point: {e}"))?;
        }
        // The secret scanner (Issue 136): the run's hooks path, outside the write surface.
        let mut deny_write_dirs = vec![crate::cli::share_dir()];
        // The workplace is the sandbox's write surface; its `.mcp.json` is not (Issue 137).
        let mut write_dirs = vec![workplace.clone()];
        let mut deny_write_files = vec![workplace.join(".mcp.json")];
        if let Some(task) = l.task.as_deref().filter(|_| l.kind != "document") {
            let repo = self.places.repos.join(&l.project);
            deny_write_dirs.push(self.install_scanner(&repo)?);
            // Issue 337: the commit hook's marker is there before the worker starts.
            self.design_marker(w, task)?;
            // The clone's configuration, by makiba's own entry (Issue 140).
            deny_write_files.push(repo.join(".git").join("config"));
            // The run's own repository (Issue 241): every launch, a resume's too, is checked.
            let gitdir = run_repo::dir(&self.places.settings, task);
            if !run_repo::is_run(&gitdir, &workplace) {
                return Err(format!(
                    "the workplace {} has no repository of its own at {} (made before Issue 241, or removed); close the run with --abandon and dispatch it again",
                    workplace.display(),
                    gitdir.display()
                ));
            }
            say_project_hooks(task, &gitdir, &workplace);
            // Its objects and refs are the worker's to write; its configuration is not.
            deny_write_files.push(gitdir.join("config"));
            write_dirs.push(gitdir);
        }
        // The launch's own temporary folder (Issue 243), not the shared one: `TMPDIR` and
        // `CLAUDE_CODE_TMPDIR` name it in the settings and in the launch's environment. Where the
        // agent program takes only a short path, it may lie in a short root (Issue 2663).
        let short = match agent.tmp_limit() {
            Some(limit) => Some((limit, ShortRoots::from_env(&self.held_places())?)),
            None => None,
        };
        let tmp = match &short {
            Some((limit, roots)) => make_launch_tmp(&self.places.settings, l.id, limit, roots)?,
            None => make_tmp_dir(&self.places.settings, l.id)?,
        };
        write_dirs.push(tmp.clone());
        // The secretary's own memory folder (Issues 930, 1056), under makibad's state folder;
        // nothing under Claude Code's configuration folder is writable. A folder that cannot be
        // made leaves the launch as before.
        let memory = if role == Role::Secretary {
            secretary_memory(&*agent, &self.places.settings, &workplace)
        } else {
            None
        };
        if let Some(m) = &memory {
            write_dirs.push(m.clone());
        }
        // Issue 1586: the record of a step auto mode refused the secretary is under the hooks
        // path, which it cannot write whatever the person's own settings grant.
        if role == Role::Secretary {
            let hooks = self.hooks_dir()?;
            std::fs::create_dir_all(&hooks).map_err(|e| format!("{}: {e}", hooks.display()))?;
            deny_write_dirs.push(hooks);
        }
        // Claude Code's own shared folders: its sandbox adds one to the write surface itself, and
        // gives the other to commands whose own folder it finds too long.
        deny_write_dirs.extend(agents::claude_shared_tmp());
        let (deny_dirs, deny_files) = runtime_denies(role, &self.denies, &self.places.state_db)?;
        // The strict network allow-list (Issue 244, lines L-K2 and L-K7): a worker reaches its
        // project's listed hosts only, the curator none; the secretary keeps its role's.
        let allowed_hosts = match role {
            Role::Secretary => None,
            _ if l.task.is_none() => Some(vec![]),
            _ => Some(super::project::hosts_of(w.conn(), &l.project).map_err(|e| e.to_string())?),
        };
        let settings = TaskSettings {
            role: Some(role),
            allowed_hosts,
            write_dirs,
            deny_dirs,
            deny_files,
            deny_write_dirs,
            deny_write_files: absolute_unless_home(deny_write_files)?,
        };
        // Issue 2050: the curator's curated notes and skill candidates, kept free of an alias and
        // of a stale list before its settings are written.
        let protected = if role == Role::Curator {
            Some(self.curator_places(&workplace)?)
        } else {
            None
        };
        let placed = super::launch::settings_file(
            &self.places.settings,
            l.task.as_deref(),
            &l.role,
            &l.spawn,
        );
        // Issue 2548: every step below writes the draft; the run's earlier worker, whose terminal
        // ends only when the launch starts, goes on reading the file it was started with.
        let draft = agents::SettingsDraft::of(&placed).map_err(|e| e.to_string())?;
        let settings_file = draft.file().to_path_buf();
        agent
            .write_task_settings(&settings_file, &settings)
            .map_err(|e| e.to_string())?;
        if let Some(places) = &protected {
            agents::deny_sandbox_write(&settings_file, places).map_err(|e| e.to_string())?;
            agents::set_private_strings_dir(&settings_file, &self.hooks_dir()?)
                .map_err(|e| e.to_string())?;
        }
        agents::set_tmp_dir(&settings_file, &tmp).map_err(|e| e.to_string())?;
        // Issue 274: where this agent's hooks leave their refusals for makibad to count.
        let agent_id = match l.task.as_deref() {
            Some(task) => format!("{}{task}", crate::spec::WORKER_AGENT_PREFIX),
            None => l.role.clone(),
        };
        let record = self
            .hooks_dir()?
            .join(crate::hooks::refusal_record::DIR)
            .join(agent_id);
        agents::set_env(
            &settings_file,
            crate::hooks::refusal_record::VAR,
            &record.display().to_string(),
        )
        .map_err(|e| e.to_string())?;
        // Issue 2006: where the check after a worker's call keeps its state, and the run's
        // repository and worktree it reads; a document run has no tracked files to watch.
        if role == Role::Worker {
            match l.task.as_deref().filter(|_| l.kind != "document") {
                Some(task) => {
                    let dir = super::tracked_files::dir(&self.hooks_dir()?, task);
                    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    let gitdir = std::path::absolute(run_repo::dir(&self.places.settings, task))
                        .map_err(|e| e.to_string())?;
                    let tree = std::path::absolute(&workplace).map_err(|e| e.to_string())?;
                    for (var, value) in [
                        ("MAKIBA_TRACKED_DIR", dir),
                        ("MAKIBA_RUN_GIT", gitdir),
                        ("MAKIBA_RUN_TREE", tree),
                    ] {
                        agents::set_env(&settings_file, var, &value.display().to_string())
                            .map_err(|e| e.to_string())?;
                    }
                    // Issue 2365: the command lines the person declared as the project's
                    // generators, whose new files the check keeps.
                    if let Some(list) = super::project::generators_of(w.conn(), &l.project)
                        .map_err(|e| e.to_string())?
                    {
                        agents::set_env(
                            &settings_file,
                            crate::hooks::tracked_files::GENERATORS,
                            &list,
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
                None => agents::set_env(&settings_file, "MAKIBA_TRACKED", "off")
                    .map_err(|e| e.to_string())?,
            }
        }
        if let Some(m) = &memory {
            agents::set_memory_dir(&settings_file, m).map_err(|e| e.to_string())?;
        }
        // Issue 1995: a worker or the curator reads only its own places and the build tools.
        if role != Role::Secretary {
            self.read_scope(w, l, &*agent, role, &workplace, &tmp, &settings_file)?;
        }
        // Issue 1440: where makibad puts the copies of the files the person attaches for the
        // secretary, which the secretary reads in place of the base's own.
        if role == Role::Secretary {
            let state = self.places.state_db.parent().unwrap_or(Path::new("."));
            agents::set_env(
                &settings_file,
                super::attachments::ENV,
                &super::attachments::dir(state).display().to_string(),
            )
            .map_err(|e| e.to_string())?;
            // Issue 2032: the private places are in `denyRead` before either read scope is built
            // (the launch adds them again, for a launch an older makibad prepared).
            agents::deny_private_places(&settings_file).map_err(|e| e.to_string())?;
            // Issue 2107: the targets of tool entries refused by a credential name are closed to
            // both: denied to its file tools here, and to its Bash by `read_scope::write`.
            let home = crate::agents::read_scope::home()
                .ok_or("no home folder is known: the secretary's read scope is built on it")?;
            let reach = crate::agents::read_scope::tool_reach(&home);
            self.secretary_reads(&settings_file, &reach.closed)?;
            // Issue 2032: then the secretary's Bash reads only its places (its sandbox).
            let named = crate::daemon::language::get(
                w.conn(),
                "",
                crate::hooks::secretary_reads::PATHS_KEY,
            )
            .map_err(|e| e.to_string())?
            .map(|v| crate::hooks::secretary_reads::named(&v))
            .unwrap_or_default();
            self.secretary_read_scope(
                &*agent,
                &workplace,
                &tmp,
                memory.as_deref(),
                &named,
                reach,
                &settings_file,
            )?;
        }
        // What the launch step adds to every agent (Issues 1999, 2509), so that the file put in
        // place lacks no read deny; that step adds them again, for a launch an older makibad
        // prepared.
        agents::deny_private_places(&settings_file).map_err(|e| e.to_string())?;
        agents::deny_door_files(&settings_file, &agents::doors_dir(&placed))
            .map_err(|e| e.to_string())?;
        // Issue 2724: on macOS every shell command starts through the agents' shell; the launch
        // step makes its link. For the test agent too: the sandbox's probe reads what is prepared
        // for it.
        if self.macos {
            agents::agent_shell::set(&settings_file, &agents::agent_shell::link())
                .map_err(|e| e.to_string())?;
        }
        // Issue 2663: every launch of a program with a limit, whether or not it uses a short root,
        // is closed to what others keep there, and its finished lists are read back.
        if let Some((_, roots)) = &short {
            agents::deny_short_tmp(&settings_file, &roots.all, roots.named.as_deref())
                .map_err(|e| e.to_string())?;
            let home = crate::agents::read_scope::home()
                .ok_or("no home folder is known: the launch's lists are read with it")?;
            check_short_tmp(&settings_file, &home, &tmp, roots)?;
        }
        draft.place().map_err(|e| e.to_string())?;
        super::crash::hold("settings_ready");
        let n = w
            .write(|| {
                w.conn().execute(
                    "UPDATE run_launch SET stage = 'settings_ready'
                     WHERE id = ?1 AND stage = 'worktree_ready'",
                    [l.id],
                )
            })
            .map_err(|e| db(e.into()))?;
        if n == 0 {
            return Ok(false);
        }
        super::crash::point("settings_ready");
        Ok(true)
    }

    /// The secret scanner's git hooks (Issue 136) in `<state>/git-hooks`, absolute, which a code
    /// run's `core.hooksPath` names (`run_repo::create`). The project clone's own hooks path is the
    /// person's (Issue 236): one that is still the scanner's folder, set before Issue 236, is unset,
    /// and the log says that a local value it replaced is lost. A clone with per-worktree
    /// configuration is refused. Returns the folder, for the run's settings to deny for write.
    fn install_scanner(&self, repo: &Path) -> std::result::Result<PathBuf, String> {
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["-c", run_repo::HOOKS_OFF])
                .args(args)
                .output()
                .map_err(|e| e.to_string())
        };
        let per_worktree = git(&[
            "config",
            "--type=bool",
            "--get",
            "extensions.worktreeConfig",
        ])?;
        if String::from_utf8_lossy(&per_worktree.stdout).trim() == "true" {
            return Err(format!(
                "{} has extensions.worktreeConfig on, so a worktree could set its own hooks path past the secret scanner; turn it off",
                repo.display()
            ));
        }
        let dir = self.hooks_dir()?;
        let exe = super::exe::started_path()
            .ok_or("the scanner's program: cannot tell the path of makiba's own executable")?;
        crate::hooks::git_hook::install(&dir, exe)
            .map_err(|e| format!("the secret scanner's hooks in {}: {e}", dir.display()))?;
        let want = dir.to_string_lossy().into_owned();
        let local = git(&["config", "--local", "--get", "core.hooksPath"])?;
        if String::from_utf8_lossy(&local.stdout).trim_end_matches('\n') == want {
            let unset = git(&["config", "--local", "--unset-all", "core.hooksPath"])?;
            if !unset.status.success() {
                return Err(format!(
                    "cannot unset core.hooksPath in {}: {}",
                    repo.display(),
                    String::from_utf8_lossy(&unset.stderr).trim()
                ));
            }
            eprintln!(
                "makibad: {}: core.hooksPath no longer names the secret scanner, which runs in each code run (Issue 236); a local core.hooksPath set before makiba cannot be recovered: set it again and dispatch again",
                repo.display()
            );
        }
        Ok(dir)
    }

    /// Issue 1995: deny the home folder and `/mnt` (on macOS `/Volumes`: `read_scope::MOUNT_ROOT`)
    /// to the launch whose settings file is `file`, and reopen its own places and the build tools
    /// under home (`read_scope::allowed`). An entry that would reopen another deny is left out and printed. No home folder: refused.
    /// Issue 1996: a worker's build tools are its project's (`project_tools`); the curator's are
    /// every `TOOLS` entry present.
    #[allow(clippy::too_many_arguments)]
    fn read_scope(
        &self,
        w: &StateWriter,
        l: &Launch,
        agent: &dyn Agent,
        role: Role,
        workplace: &Path,
        tmp: &Path,
        file: &Path,
    ) -> std::result::Result<(), String> {
        use crate::agents::read_scope;
        let home = read_scope::home()
            .ok_or("no home folder is known: a worker's read scope is built on it")?;
        let share = crate::cli::share_dir();
        let mut own = vec![
            workplace.to_path_buf(),
            tmp.to_path_buf(),
            share.clone(),
            super::curator::knowledge_dir(),
        ];
        own.extend(agent.shell_snapshots(&home));
        // A launch inherits the base's `CLAUDE_CONFIG_DIR` (not in `launch::unset()`): the shell
        // snapshots of the configuration folder makibad sees too, when that is not the default.
        if let Some(snapshots) = agent.config_shell_snapshots().filter(|s| !own.contains(s)) {
            own.push(snapshots);
        }
        // The program git's scanner scripts run, wherever the entry point's link leads.
        own.extend(super::exe::started_path().map(Path::to_path_buf));
        if let Ok(target) = std::fs::canonicalize(share.join("makiba")) {
            own.push(target);
        }
        if let Some(task) = l.task.as_deref().filter(|_| l.kind != "document") {
            let gitdir = run_repo::dir(&self.places.settings, task);
            // The objects the run borrows: the alternates line git follows.
            let objects = gitdir.join("objects");
            if let Ok(text) = std::fs::read_to_string(objects.join("info/alternates")) {
                for borrowed in text
                    .lines()
                    .map(str::trim)
                    .filter(|p| !p.is_empty() && !p.starts_with('#'))
                    .map(|p| objects.join(p))
                {
                    // The git folder that holds them too: a `git fetch origin` reads the clone's
                    // HEAD, refs and configuration, not its objects alone.
                    if borrowed.ends_with("objects")
                        && let Some(clone_git) = borrowed.parent()
                    {
                        own.push(clone_git.to_path_buf());
                    }
                    own.push(borrowed);
                }
            }
            // The origin the run fetches from, when it is a folder on this machine: its `.git`
            // entry (a folder, or the file that names a separate git folder), or the folder itself
            // when it is bare. Its working tree stays closed.
            if let Ok(url) = run_repo::read(
                &gitdir,
                workplace,
                &["config", "--get", "remote.origin.url"],
            ) {
                let url = url.trim();
                let origin = Path::new(url.strip_prefix("file://").unwrap_or(url));
                if origin.is_absolute() {
                    let dot_git = origin.join(".git");
                    if std::fs::symlink_metadata(&dot_git).is_ok() {
                        own.push(dot_git);
                    } else if origin.join("objects").is_dir() {
                        own.push(origin.to_path_buf());
                    }
                }
            }
            own.push(gitdir.clone());
            let scanner = self.hooks_dir()?;
            own.push(scanner.clone());
            // The project's own hooks, as the run's configuration names them for the scanner
            // scripts (a relative path is read in the workplace, as git does), else the clone's.
            let key = crate::hooks::git_hook::PROJECT_KEY;
            match run_repo::read(&gitdir, workplace, &["config", "--get", key]) {
                Ok(p) if !p.trim().is_empty() => own.push(workplace.join(p.trim())),
                _ => {
                    let repo = self.places.repos.join(&l.project);
                    if let Ok(p) = run_repo::project_hooks(&repo, &scanner) {
                        own.push(repo.join(p.trim()));
                    }
                }
            }
        }
        let mount = Path::new(read_scope::MOUNT_ROOT);
        // Issue 2100: the targets of tool entries refused by a credential name are closed.
        let reach = if role == Role::Curator {
            let reach = read_scope::tool_reach(&home);
            for (spelling, why) in &reach.left {
                eprintln!("makibad: read scope: {spelling} left out: {why}");
            }
            reach
        } else {
            self.project_tools(w, l, workplace, &home)?
        };
        let scope = read_scope::write(file, &home, mount, &own, &reach)?;
        for closed in &reach.closed {
            eprintln!(
                "makibad: read scope: {} closed: a tool entry refused by a credential name leads there",
                closed.display()
            );
        }
        for (entry, met) in &scope.left {
            eprintln!(
                "makibad: read scope: {} left out: it would reopen {}",
                entry.display(),
                met.display()
            );
        }
        // Issue 2651: the absolute path, never one built from TMPDIR: a sandboxed command's TMPDIR
        // can be another folder than the launch's (Issue 2663).
        match read_scope::rustup_home(&home, tmp, &scope.kept) {
            Ok(Some(dir)) => agents::set_env(file, "RUSTUP_HOME", &dir.display().to_string())
                .map_err(|e| e.to_string())?,
            Ok(None) => {}
            Err(e) => eprintln!(
                "makibad: read scope: no rustup home of links was made, so cargo does not run through rustup's shim in this launch: {e}"
            ),
        }
        Ok(())
    }

    /// Issue 1996: a worker launch's tool places under `home` (`read_scope::reads`): `ALWAYS`, the
    /// tool groups the tracked files of its worktree show (a code run; nothing is written, they
    /// count for this launch only) and its project's `read_paths`. An entry that crosses a line
    /// is left out and printed; a worktree that cannot be listed shows no group, and is printed.
    fn project_tools(
        &self,
        w: &StateWriter,
        l: &Launch,
        workplace: &Path,
        home: &Path,
    ) -> std::result::Result<crate::agents::read_scope::Reach, String> {
        use crate::agents::read_scope;
        let mut groups: Vec<&'static str> = Vec::new();
        if let Some(task) = l.task.as_deref().filter(|_| l.kind != "document") {
            let gitdir = run_repo::dir(&self.places.settings, task);
            match run_repo::read(&gitdir, workplace, &["ls-files", "-z"]) {
                Ok(list) => {
                    let files: Vec<&str> = list.split('\0').filter(|f| !f.is_empty()).collect();
                    groups = read_scope::recognise(&files).into_keys().collect();
                }
                Err(e) => eprintln!(
                    "makibad: read scope of {task}: its worktree's files cannot be listed, so no tool group is drafted from them: {e}"
                ),
            }
        }
        let listed = super::project::reads_of(w.conn(), &l.project).map_err(|e| e.to_string())?;
        let reach = read_scope::worker_reach(home, &groups, &listed);
        for (spelling, why) in &reach.left {
            eprintln!("makibad: read scope: {spelling} left out: {why}");
        }
        Ok(reach)
    }

    /// Issue 2011: name in the secretary's settings at `file` what its reading tools may read
    /// beside its own folders (`secretary_reads::Scope`): the state.db and the repositories
    /// folder it finds the active projects' clones and the person's named paths by, makiba's
    /// workers, docs and knowledge folders, and the settings' `denyRead` entries, expanded, with
    /// the tool targets `closed` (Issue 2107), which `secretary_read_scope` adds to `denyRead`
    /// after. The home folder itself is not one of them (Issue 2032): it is the sandbox's broad
    /// deny, which the file tools' own places reopen.
    fn secretary_reads(&self, file: &Path, closed: &[PathBuf]) -> std::result::Result<(), String> {
        use crate::agents::read_scope;
        use crate::hooks::secretary_reads::{SCOPE_VAR, Scope};
        let home = read_scope::home()
            .ok_or("no home folder is known: the secretary's read scope is built on it")?;
        let resolved_home = crate::hooks::worker_boundary::resolve(&home);
        let absolute =
            |p: &Path| std::path::absolute(p).map_err(|e| format!("{}: {e}", p.display()));
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let settings: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut deny: Vec<PathBuf> = settings["sandbox"]["filesystem"]["denyRead"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(|d| read_scope::expand(d, &home, Path::new("/")))
            .filter(|d| *d != resolved_home)
            .collect();
        for c in closed {
            if !deny.contains(c) {
                deny.push(c.clone());
            }
        }
        let scope = Scope {
            state_db: absolute(&self.places.state_db)?,
            repos: absolute(&self.places.repos)?,
            places: vec![
                absolute(&self.places.workers)?,
                absolute(&self.places.docs)?,
                absolute(&super::curator::knowledge_dir())?,
            ],
            deny,
        };
        agents::set_env(file, SCOPE_VAR, &scope.to_json().to_string()).map_err(|e| e.to_string())
    }

    /// Issue 2050: the curator's protected places in its knowledge folder `workplace`, made if
    /// missing (so its sandbox binds an existing path), for its sandbox to deny to its commands.
    /// Refused while `curated` or `skill-candidates.md` is a symbolic link, an entry under
    /// `curated/` is one, or such a file has another hard link: through an alias a command could
    /// change a curated note from a place it may write. Refused too when the list of known private
    /// strings is not current (`list_is_current`), so a stale list is never what its hook reads at
    /// the start. No error names an absolute path.
    fn curator_places(&self, workplace: &Path) -> std::result::Result<Vec<PathBuf>, String> {
        use crate::hooks::private_writes::{CANDIDATES, CURATED};
        use std::os::unix::fs::MetadataExt;
        let alias = |rel: &str, what: &str| {
            format!(
                "{rel} in the knowledge folder {what}: through an alias the curator's commands could change a curated note; remove it before the curator is launched again"
            )
        };
        let curated = workplace.join(CURATED);
        let candidates = workplace.join(CANDIDATES);
        for (path, rel) in [(&curated, CURATED), (&candidates, CANDIDATES)] {
            match std::fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(alias(rel, "is a symbolic link"));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{rel} in the knowledge folder: {}", e.kind())),
            }
        }
        std::fs::create_dir_all(&curated)
            .map_err(|e| format!("{CURATED} in the knowledge folder: {}", e.kind()))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&candidates)
            .map_err(|e| format!("{CANDIDATES} in the knowledge folder: {}", e.kind()))?;
        let links = |m: &std::fs::Metadata, rel: &str| {
            if m.is_file() && m.nlink() > 1 {
                Err(alias(rel, &format!("has {} hard links", m.nlink())))
            } else {
                Ok(())
            }
        };
        let m = std::fs::symlink_metadata(&candidates)
            .map_err(|e| format!("{CANDIDATES} in the knowledge folder: {}", e.kind()))?;
        links(&m, CANDIDATES)?;
        let mut folders = vec![(curated.clone(), PathBuf::from(CURATED))];
        while let Some((dir, rel)) = folders.pop() {
            let entries = std::fs::read_dir(&dir)
                .map_err(|e| format!("{} in the knowledge folder: {}", rel.display(), e.kind()))?;
            for entry in entries {
                let entry = entry.map_err(|e| {
                    format!("{} in the knowledge folder: {}", rel.display(), e.kind())
                })?;
                let rel = rel.join(entry.file_name());
                let shown = rel.display().to_string();
                let m = std::fs::symlink_metadata(entry.path())
                    .map_err(|e| format!("{shown} in the knowledge folder: {}", e.kind()))?;
                if m.file_type().is_symlink() {
                    return Err(alias(&shown, "is a symbolic link"));
                }
                links(&m, &shown)?;
                if m.is_dir() {
                    folders.push((entry.path(), rel));
                }
            }
        }
        self.list_is_current()?;
        let mut places = vec![curated, candidates];
        for p in places.clone() {
            if let Ok(real) = std::fs::canonicalize(&p)
                && !places.contains(&real)
            {
                places.push(real);
            }
        }
        Ok(places)
    }

    /// Issue 2050: the list of known private strings its hook reads holds the machine's strings as
    /// they are derived now, and makibad's last write of it did not fail. The file is written by
    /// makibad's own pass (Issue 2051), which adds the private repositories' names, so it is read
    /// here, never written: a failed write may leave an older file readable that lacks a name.
    /// The pass writes the machine's strings of makibad's start, so now's must be among them,
    /// whether or not the file is there: else its next write would put back an older list. No
    /// file at all is otherwise no older list: its hook then refuses every write in its scope
    /// (fail closed), so the curator is launched.
    fn list_is_current(&self) -> std::result::Result<(), String> {
        use crate::hooks::private_strings;
        let refused = |why: String| {
            format!("the list of known private strings {why}, so the curator is not launched")
        };
        self.list_written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map_err(|why| refused(format!("was not brought up to date ({why})")))?;
        let now = private_strings::derive_here().map_err(|why| {
            refused(format!(
                "cannot be derived now ({why}); restart makibad once they can be"
            ))
        })?;
        let changed = "the machine's identity changed since makibad's start; restart makibad";
        if let Some(machine) = self
            .list_machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && now.iter().any(|k| !machine.contains(k))
        {
            return Err(refused(format!(
                "would not hold a string makibad derives now ({changed})"
            )));
        }
        let dir = self.hooks_dir()?;
        match std::fs::symlink_metadata(dir.join(private_strings::FILE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            _ => {}
        }
        let written = private_strings::read(&dir)
            .map_err(|why| refused(format!("cannot be read ({why})")))?;
        if now.iter().any(|k| !written.contains(k)) {
            return Err(refused(format!(
                "lacks a string makibad derives now ({changed})"
            )));
        }
        Ok(())
    }

    /// Issue 2032: deny the home folder and `MOUNT_ROOT` to the secretary's Bash, as Issue 1995
    /// does for a worker, and reopen only its places: its folder `workplace`, temporary folder `tmp`,
    /// memory folder and the attachments; makiba's share, workers, docs and knowledge folders; the
    /// repositories folder as a whole (a project registered during the session is read at once);
    /// the GitHub CLI's configuration; Claude Code's shell snapshots and this conversation's
    /// folder; the build tools; and the paths the person named (`named`). A named path is a grant,
    /// not one of makiba's places: it is left out under `MOUNT_ROOT` as a tool is, and when it has a
    /// credential-named part or lies in a place no read list reaches (`secretary_reads::checked`,
    /// Issue 2101). Every entry that holds a character the sandbox reads as a pattern
    /// (`read_scope::plain`, Issue 2117), as spelled or resolved, is left out,
    /// since `read_scope::allowed` compares paths literally. Each entry left out is printed.
    /// Issue 2107: the build tools are `reach` (`read_scope::tool_reach`), written by
    /// `read_scope::write` as a worker's are: the targets it closes become `denyRead` entries
    /// before `allowRead` is decided, and one no literal specific deny can close refuses the launch.
    #[allow(clippy::too_many_arguments)]
    fn secretary_read_scope(
        &self,
        agent: &dyn Agent,
        workplace: &Path,
        tmp: &Path,
        memory: Option<&Path>,
        named: &[PathBuf],
        reach: crate::agents::read_scope::Reach,
        file: &Path,
    ) -> std::result::Result<(), String> {
        use crate::agents::read_scope;
        let home = read_scope::home()
            .ok_or("no home folder is known: the secretary's read scope is built on it")?;
        let state = self.places.state_db.parent().unwrap_or(Path::new("."));
        let share = crate::cli::share_dir();
        let mut own: Vec<PathBuf> = vec![workplace.to_path_buf(), tmp.to_path_buf()];
        own.extend(memory.map(Path::to_path_buf));
        own.push(super::attachments::dir(state));
        own.push(share.clone());
        own.extend(super::exe::started_path().map(Path::to_path_buf));
        if let Ok(target) = std::fs::canonicalize(share.join("makiba")) {
            own.push(target);
        }
        own.extend([
            self.places.workers.clone(),
            self.places.docs.clone(),
            super::curator::knowledge_dir(),
            self.places.repos.clone(),
            gh_config_dir(&home),
        ]);
        own.extend(agent.shell_snapshots(&home));
        own.extend(agent.config_shell_snapshots());
        own.extend(agent.project_dir(workplace));
        let own: Vec<PathBuf> = own
            .iter()
            .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
            .collect();
        let mount = Path::new(read_scope::MOUNT_ROOT);
        // The named paths granted: those `named_left_out` keeps, against the denies `write` will
        // give `allowed`.
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let settings: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut deny: Vec<String> = settings["sandbox"]["filesystem"]["denyRead"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let users = read_scope::user_folders()?;
        deny.extend((reach.closed.iter().chain(&users)).map(|closed| closed.display().to_string()));
        let (named, refused) = named_left_out(named, &deny, &home, mount);
        for left in &refused {
            eprintln!(
                "makibad: read scope: {} left out: {}",
                left.path, left.reason
            );
        }
        for (spelling, why) in &reach.left {
            eprintln!("makibad: read scope: {spelling} left out: {why}");
        }
        // Build tools and named paths: neither may lie under `MOUNT_ROOT`.
        let (own, own_wild): (Vec<PathBuf>, Vec<PathBuf>) = own.into_iter().partition(|p| !wild(p));
        let (mut others, others_wild): (Vec<PathBuf>, Vec<PathBuf>) =
            reach.kept.into_iter().partition(|p| !wild(p));
        others.extend(named);
        for p in own_wild.iter().chain(&others_wild) {
            eprintln!(
                "makibad: read scope: {} left out: the sandbox reads it as a pattern",
                p.display()
            );
        }
        let reach = read_scope::Reach {
            kept: others,
            left: Vec::new(),
            closed: reach.closed,
        };
        // What `allowed` keeps is resolved, and each entry given to it passed `wild` as spelled
        // and resolved: none holds a pattern character.
        let scope = read_scope::write(file, &home, mount, &own, &reach)?;
        for closed in &reach.closed {
            eprintln!(
                "makibad: read scope: {} closed: a tool entry refused by a credential name leads there",
                closed.display()
            );
        }
        for (entry, met) in &scope.left {
            eprintln!(
                "makibad: read scope: {} left out: it would reopen {}",
                entry.display(),
                met.display()
            );
        }
        Ok(())
    }

    /// The places a short root may neither be nor hold (Issue 2663): the home, the mount root and
    /// makiba's own folders.
    fn held_places(&self) -> Vec<PathBuf> {
        use crate::agents::read_scope;
        let state = self.places.state_db.parent().unwrap_or(Path::new("."));
        let mut held = vec![
            PathBuf::from(read_scope::MOUNT_ROOT),
            state.to_path_buf(),
            self.places.workers.clone(),
            self.places.docs.clone(),
            self.places.repos.clone(),
            crate::cli::share_dir(),
            super::curator::knowledge_dir(),
        ];
        held.extend(read_scope::home());
        held
    }

    /// `<state>/git-hooks`, absolute.
    fn hooks_dir(&self) -> std::result::Result<PathBuf, String> {
        let dir = self.places.settings.with_file_name("git-hooks");
        std::path::absolute(&dir).map_err(|e| format!("{}: {e}", dir.display()))
    }

    /// A pass cut short before the stage was written leaves the workplace behind: it is kept only
    /// when it is a clean work tree of the run's own repository on the expected branch.
    fn check_existing(gitdir: &Path, path: &Path, branch: &str) -> std::result::Result<(), String> {
        let on_branch = run_repo::is_run(gitdir, path)
            && run_repo::read(gitdir, path, &["symbolic-ref", "--short", "HEAD"]).as_deref()
                == Ok(branch);
        if on_branch && run_repo::status(gitdir, path, true).as_deref() == Ok("") {
            Ok(())
        } else {
            Err(format!(
                "{} exists and is not a clean worktree of the project on {branch}",
                path.display()
            ))
        }
    }

    /// The run's own repository (Issue 241, `run_repo`) on `<branch>` from the clone's fetched
    /// default branch (`start_of`, Issue 1184), its git folder `<state>/git/<task>`.
    fn add_worktree(&self, l: &Launch, path: &Path) -> std::result::Result<(), String> {
        let repo = Some(self.places.repos.join(&l.project)).filter(|r| r.join(".git").exists());
        let repo = repo.ok_or_else(|| {
            format!(
                "project {:?} has no git repository in the repositories folder; register it with the tool project",
                l.project
            )
        })?;
        let task = l.task.as_deref().unwrap_or_default();
        let branch = l.branch.clone().unwrap_or_else(|| format!("makiba/{task}"));
        let gitdir = run_repo::dir(&self.places.settings, task);
        let git_root = run_repo::root(&self.places.settings);
        if path.join(".git").symlink_metadata().is_ok() {
            return Self::check_existing(&gitdir, path, &branch);
        }
        // No `.git` file: a preparation cut short (it is written last), or nothing yet. At
        // `planned` no worker has had either folder, so both are made again. Both are taken out
        // (Issue 674, `run_repo::take_out`): the emptier removes them off the tick.
        if path.exists() {
            if !gitdir.exists() {
                return Err(format!(
                    "{} exists and is not a clean worktree of the project on {branch}",
                    path.display()
                ));
            }
            run_repo::take_out(&self.places.workers, path)?;
        }
        let start = start_of(&repo, &l.default_branch, l.landed.as_deref())?;
        std::fs::create_dir_all(&git_root).map_err(|e| format!("{}: {e}", git_root.display()))?;
        run_repo::take_out(&git_root, &gitdir)?;
        // Issue 2084: the run's project, for its git hooks' list of known private strings.
        let hooks = self.hooks_dir()?;
        run_repo::create_for_project(&repo, &gitdir, path, &branch, &start, &hooks, &l.project)
    }
}

/// Where a run's branch starts in the clone `repo`: the commit the clone's
/// `refs/remotes/origin/<branch>` names, the newest tip of the default branch `branch` the clone
/// has fetched (Issue 1184: the clone's local `branch` moves only by the verb `project`, while the
/// verbs `push` and `update` and the belt's clone check move the tracking ref); the local `branch`
/// only when the clone has no such ref. For a range task dispatched on its dependencies' landings
/// (`landed`, Issue 490) the tracking ref must be there and hold each landed merge. Resolved once,
/// so a fetch that moves the ref meanwhile cannot change the start.
fn start_of(
    repo: &Path,
    branch: &str,
    landed: Option<&str>,
) -> std::result::Result<String, String> {
    let landed: Vec<serde_json::Value> = landed
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default();
    let git = |args: &[&str]| {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(repo)
            .args(["-c", run_repo::HOOKS_OFF])
            .args(args)
            .stdin(std::process::Stdio::null());
        run_repo::out(c, &format!("git {}", args.join(" ")))
    };
    if landed.is_empty() {
        let tracking = format!("refs/remotes/origin/{branch}^{{commit}}");
        return Ok(git(&["rev-parse", "--verify", "--quiet", &tracking])
            .unwrap_or_else(|_| branch.to_string()));
    }
    let start = git(&[
        "rev-parse",
        "--verify",
        &format!("refs/remotes/origin/{branch}^{{commit}}"),
    ])?;
    for l in &landed {
        let merge = l["merge_commit"].as_str().unwrap_or_default();
        if merge.is_empty() || git(&["merge-base", "--is-ancestor", merge, &start]).is_err() {
            return Err(format!(
                "the clone's origin/{branch} ({start}) does not hold the merge {merge} of #{}",
                l["issue"]
            ));
        }
    }
    Ok(start)
}

/// Say in the log which of the project's own hooks the run's scanner scripts run (Issue 236): the
/// executable ones named by the run's `git_hook::PROJECT_KEY`, a relative folder read in the
/// workplace as git would.
fn say_project_hooks(task: &str, gitdir: &Path, workplace: &Path) {
    use crate::hooks::git_hook::{FLAG_HOOK, FORWARDED, NAMES, PROJECT_KEY};
    use std::os::unix::fs::PermissionsExt;
    let Ok(dir) = run_repo::read(gitdir, workplace, &["config", "--get", PROJECT_KEY]) else {
        return;
    };
    let names: Vec<&str> = NAMES
        .iter()
        .chain([FLAG_HOOK].iter())
        .chain(FORWARDED.iter())
        .copied()
        .filter(|n| {
            std::fs::metadata(workplace.join(&dir).join(n))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .collect();
    if !names.is_empty() {
        eprintln!(
            "makibad: {task}: the project's own hooks in {dir} ({}) run after the secret scan",
            names.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::dispatch::Dispatch;
    use crate::db::writer::RunUpsert;

    /// Issue 2050: a readable list holding every machine string launches no curator while
    /// makibad's last write of it failed (a failed write may leave an older file that lacks a
    /// private repository's name); once a write succeeds it does.
    #[test]
    fn a_failed_write_of_the_list_holds_the_curator_back() {
        use crate::hooks::private_strings::{self, Kind, Known};
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: dir.path().join("state.db"),
        };
        let prepare = Prepare::new(places, BaseDenies::default());
        // No file yet: no older list, the hook fails closed, the curator is launched.
        if private_strings::derive_here().is_ok() {
            prepare.list_is_current().unwrap();
        }
        let mut list = private_strings::derive_here().unwrap_or_default();
        list.push(Known {
            kind: Kind::PrivateRepo,
            value: "standin-owner/older-name".into(),
        });
        private_strings::write(&prepare.hooks_dir().unwrap(), &list).unwrap();
        prepare.private_strings_refreshed(Err("cannot write the list".into()));
        let why = prepare.list_is_current().unwrap_err();
        assert!(
            why.contains("known private strings")
                && why.contains("was not brought up to date (cannot write the list)"),
            "{why}"
        );
        prepare.private_strings_refreshed(Ok(()));
        if private_strings::derive_here().is_ok() {
            prepare.list_is_current().unwrap();
        }
    }

    /// Issue 2050: once the machine's identity differs from the one makibad's pass writes into the
    /// list, no curator is launched, with the file there or gone: the pass would put back the older
    /// identity at its next write.
    #[test]
    fn an_identity_changed_since_the_start_holds_the_curator_back_without_the_file() {
        use crate::hooks::private_strings::{self, Kind, Known};
        let Ok(now) = private_strings::derive_here() else {
            return;
        };
        if now.is_empty() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: dir.path().join("state.db"),
        };
        let prepare = Prepare::new(places, BaseDenies::default());
        prepare.private_strings_machine(now.clone());
        prepare.list_is_current().unwrap();
        prepare.private_strings_machine(vec![Known {
            kind: Kind::GitEmail,
            value: "older@example.com".into(),
        }]);
        let why = prepare.list_is_current().unwrap_err();
        assert!(
            why.contains("known private strings") && why.contains("identity changed"),
            "{why}"
        );
    }

    /// A code launch whose project has no git repository in the repositories folder fails with a
    /// reason, and nothing is cloned or created.
    #[test]
    fn a_project_without_a_repository_fails_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        let wt = dir.path().join("workers/p/t");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 's', 'fake', 'b', ?1)",
                [wt.to_string_lossy()],
            )
            .unwrap();
        Dispatch::new(4).pass(&w).unwrap();
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: dir.path().join("state.db"),
        };
        assert!(
            Prepare::new(places, BaseDenies::default())
                .pass(&w)
                .unwrap()
                .is_empty()
        );
        let (stage, why): (String, String) = w
            .conn()
            .query_row("SELECT stage, failed_reason FROM run_launch", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(stage, "failed");
        assert!(why.contains("no git repository"), "{why}");
        assert!(!wt.exists());
    }

    /// Issue 2007, diff review round 5: the launch never moves to `worktree_ready` without the
    /// record of where its work tree stands, which a start report is checked against.
    #[test]
    fn the_stage_does_not_move_without_the_record_of_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        for a in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "m",
            ],
        ] {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        let wt = dir.path().join("workers/p/t");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't'), 's', 'code', 'fake', 'b', ?1)",
                [wt.to_string_lossy()],
            )
            .unwrap();
        Dispatch::new(4).pass(&w).unwrap();
        w.conn()
            .execute_batch(
                "CREATE TRIGGER no_record BEFORE INSERT ON events
                 WHEN NEW.kind = 'run_worktree_made'
                 BEGIN SELECT RAISE(ABORT, 'the test fails this insert'); END",
            )
            .unwrap();
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: dir.path().join("state.db"),
        };
        Prepare::new(places, BaseDenies::default())
            .pass(&w)
            .unwrap();
        let failed_at: String = w
            .conn()
            .query_row(
                "SELECT json_extract(payload_json, '$.stage') FROM events
                 WHERE kind = 'worker_spawn_failed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(failed_at, "planned");
    }

    /// A destination that is not a worktree of the project is never taken for a prepared one.
    #[test]
    fn an_unrelated_folder_at_the_destination_fails_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |d: &Path, a: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(d)
                .args(a)
                .status()
                .unwrap();
            assert!(st.success());
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "m",
            ],
        );
        let other = dir.path().join("workers/p/t");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: dir.path().join("state.db"),
        };
        let l = Launch {
            id: 1,
            task: Some("t".into()),
            role: "worker".into(),
            project: "p".into(),
            default_branch: "main".into(),
            branch: None,
            kind: "code".into(),
            agent: "fake".into(),
            stage: "planned".into(),
            worktree: other.to_string_lossy().into(),
            spawn: "s".into(),
            landed: None,
        };
        let why = Prepare::new(places, BaseDenies::default())
            .add_worktree(&l, &other)
            .unwrap_err();
        assert!(why.contains("not a clean worktree"), "{why}");
    }

    /// The start sweep removes the folders of launches that are over by their rows alone: one
    /// that failed while prepared and one with a later `verified` launch of its role; one that
    /// failed after its launch (its terminal may be kept), a live one and a folder no row names
    /// stay.
    #[test]
    fn the_sweep_removes_only_the_folders_of_launches_that_are_over() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let settings = dir.path().join("settings");
        for (spawn, role, stage) in [
            ("a", "curator", "failed"),
            ("b", "secretary", "verified"),
            ("c", "secretary", "verified"),
            ("d", "curator", "settings_ready"),
            ("e", "secretary", "failed"),
        ] {
            w.conn()
                .execute(
                    "INSERT INTO run_launch (spawn_id, role, agent, brief, worktree, stage)
                     VALUES (?1, ?2, 'fake', 'b', '/w', ?3)",
                    [spawn, role, stage],
                )
                .unwrap();
        }
        for (spawn, stage) in [("a", "worktree_ready"), ("e", "dialog_passed")] {
            w.append_event(&crate::db::writer::NewEvent {
                kind: "worker_spawn_failed",
                payload: Some(&serde_json::json!({"spawn_id": spawn, "stage": stage})),
                ..Default::default()
            })
            .unwrap();
        }
        for id in 1..=6 {
            make_tmp_dir(&settings, id).unwrap();
        }
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: settings.clone(),
            state_db: dir.path().join("state.db"),
        };
        Prepare::new(places, BaseDenies::default())
            .sweep(&w)
            .unwrap();
        let left: Vec<bool> = (1..=6).map(|id| tmp_dir(&settings, id).is_dir()).collect();
        assert_eq!(left, [false, false, true, true, true, true]);
    }

    /// A relative deny path is written absolute, as the daemon meant it; `~/` is kept.
    #[test]
    fn relative_deny_paths_are_written_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        let places = Places {
            workers: dir.path().join("workers"),
            docs: dir.path().join("docs"),
            repos: dir.path().join("repos"),
            settings: dir.path().join("settings"),
            state_db: PathBuf::from("rel-state/state.db"),
        };
        let denies = BaseDenies {
            resolved: vec![PathBuf::from("rel-run/base")],
            folders: vec![PathBuf::from("~/.config/the-base")],
            ..Default::default()
        };
        let l = Launch {
            id: 1,
            task: Some("t".into()),
            role: "worker".into(),
            project: "p".into(),
            default_branch: "main".into(),
            branch: None,
            kind: "document".into(),
            agent: "fake".into(),
            stage: "worktree_ready".into(),
            worktree: dir.path().join("docs/t").to_string_lossy().into(),
            spawn: "s".into(),
            landed: None,
        };
        Prepare::new(places, denies).prepare(&w, &l).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings/t.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let denied: Vec<&str> = v["sandbox"]["filesystem"]["denyRead"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .collect();
        for want in [
            cwd.join("rel-run/base"),
            cwd.join("rel-state/state.db"),
            cwd.join("rel-state/state.db-wal"),
        ] {
            assert!(denied.contains(&&*want.to_string_lossy()), "{text}");
        }
        assert!(denied.contains(&"~/.config/the-base"), "{text}");
        assert!(
            denied
                .iter()
                .all(|p| p.starts_with('/') || p.starts_with("~/")),
            "{text}"
        );
    }
}
