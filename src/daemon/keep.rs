//! `keep` (Issue 2368): makibad writes the patch of a worker's uncommitted change into the run's
//! kept folder, so that the take-out the worker's rules require for test-first has no Bash call
//! that writes a patch through a shell redirect, which auto mode may read as undermining oversight.
//!
//! The door's `keep` (worker role only, its own task) checks the paths, then, with the door's lock
//! released, reads the run's repository (`read`); then, in its transaction, places the patch
//! (`place`) and records `change_kept`; the patch stands only with its record (`Placed`).
//!
//! Issue 2812 (line L-K13): the call is also where a change of the project's hold list is first
//! seen, before the test commit: `held` reads the whole worktree, not only the paths named, and
//! `change_kept` records what it found, on which `push::design_wait` waits for a design.
//!
//! The git runs are makibad's, unsandboxed, on a worker's folder, and read only: the run's own
//! repository (`run_repo::git`: optional locks, hooks, fsmonitor and submodule recursion off), no
//! system or global configuration, literal pathspecs, submodules ignored, each run bounded in time
//! and in output (`review::bounded_bytes`). A checked-out submodule refuses the call before any
//! diff, as `rebuild` refuses one: its own configuration is never read. No filter runs: filter
//! drivers come from the run repository's configuration, which makibad made and the worker cannot
//! write.
//!
//! The write never follows a link: the kept folder is opened with `O_NOFOLLOW` (missing or a link:
//! refused, never made), and every step is done on that folder: a `change.patch` there is moved
//! aside as an entry (a link included, never followed; a folder refuses), the new bytes are
//! placed by `transfer::place_in` (a temporary name, then a rename that replaces nothing), and
//! the aside entry is removed after the commit, or put back when the record does not stand.

use super::design_approval::{self, Door};
use super::run_repo;
use super::transfer;
use rustix::fs::{self, AtFlags, FileType, RenameFlags};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The most paths one call names.
pub const MAX_PATHS: usize = 200;

/// The patch's name in the kept folder.
pub const PATCH: &str = "change.patch";

/// The most bytes of a diff read (64 MiB): a longer one refuses the call.
const DIFF_MAX: usize = 64 << 20;

/// The most bytes of a list of names read.
const LIST_MAX: usize = 1 << 20;

/// How long one git run may take.
const BOUND: Duration = Duration::from_secs(60);

/// Why `p` is not a path a worker may keep, if it is not: a plain relative path of the work tree,
/// outside the kept folder and git's own folder, with no pathspec magic.
pub fn refused_path(p: &str) -> Option<&'static str> {
    if p.split('/').next() == Some(run_repo::KEEP) {
        return Some("is in the kept folder");
    }
    if p.starts_with(':') {
        return Some("starts with ':', which names no plain path");
    }
    super::rebuild::refused_path(p)
}

/// The worktree of `task`'s run when `keep` may write into it: a code run not over, whose newest
/// launch has a worktree, with no rebuild open; else why not. Read under the door's lock before
/// the git runs and again before the write (diff review round 2), so that a close or a rebuild
/// asked meanwhile is not written past.
pub fn open_run(
    c: &rusqlite::Connection,
    task: &str,
) -> rusqlite::Result<Result<std::path::PathBuf, String>> {
    use rusqlite::OptionalExtension;
    let run: Option<(String, Option<String>, Option<String>)> = c
        .query_row(
            "SELECT r.status, l.kind, l.worktree FROM runs r
             LEFT JOIN run_launch l ON l.id = (SELECT max(id) FROM run_launch WHERE run_id = r.id)
             WHERE r.task_id = ?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((status, kind, worktree)) = run else {
        return Ok(Err(format!("there is no task {task:?}")));
    };
    if ["completed", "abandoned", "failed"].contains(&status.as_str()) {
        return Ok(Err(format!("task {task} is {status}: keep writes nothing")));
    }
    let (Some("code"), Some(worktree)) = (kind.as_deref(), worktree) else {
        return Ok(Err(format!(
            "task {task} is not a launched code run: keep is for a code run's worktree"
        )));
    };
    if super::rebuild::open(c, task)? {
        return Ok(Err(format!(
            "a rebuild of task {task} is open: keep writes nothing into a workplace being made again"
        )));
    }
    Ok(Ok(std::path::PathBuf::from(worktree)))
}

/// What `read` found: the patch's bytes, its sha256 and the paths its headers name; and `changed`,
/// the changed paths as git lists them, which no text inside a file can look like.
pub struct Kept {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub files: Vec<String>,
    pub changed: Vec<String>,
}

/// One bounded git run on the run's repository with `args`, then `paths` after `--`: its output,
/// or why it failed.
fn git(
    gitdir: &Path,
    worktree: &Path,
    args: &[&str],
    paths: &[String],
    max: usize,
) -> Result<Vec<u8>, String> {
    let mut c = run_repo::git(gitdir, worktree);
    c.current_dir(worktree)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_EXTERNAL_DIFF")
        .args(args);
    if !paths.is_empty() {
        c.arg("--").args(paths);
    }
    let what = format!("git {}", args.first().copied().unwrap_or_default());
    let ran = super::review::bounded_bytes(c, None, BOUND, &AtomicBool::new(false), Some(max))
        .map_err(|e| format!("cannot run git: {e}"))?;
    if ran.over {
        return Err(format!("{what} wrote more than {max} bytes"));
    }
    if ran.timed_out {
        return Err(format!("{what} did not end within {} s", BOUND.as_secs()));
    }
    if !ran.ok {
        return Err(format!("{what}: {}", ran.err.trim()));
    }
    Ok(ran.out)
}

/// The NUL-separated names of `out`.
fn names(out: &[u8]) -> Vec<String> {
    out.split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect()
}

/// The patch of `paths` in the run's work tree, or why `keep` writes none: a checked-out
/// submodule, a new file under a path not marked with `git add -N`, a path with no change, or a
/// git run that failed, ran too long or wrote too much.
pub fn read(gitdir: &Path, worktree: &Path, paths: &[String]) -> Result<Kept, String> {
    // A checked-out submodule: only the index is read, as `run_repo::checked_out_submodules`
    // reads it, bounded.
    let staged = git(
        gitdir,
        worktree,
        &["ls-files", "--stage", "-z"],
        &[],
        LIST_MAX,
    )?;
    let subs: Vec<String> = staged
        .split(|b| *b == 0)
        .filter_map(|e| {
            let e = std::str::from_utf8(e).ok()?;
            let (_, p) = e.strip_prefix("160000 ")?.split_once('\t')?;
            Some(p.to_string())
        })
        .filter(|p| std::fs::read_dir(worktree.join(p)).is_ok_and(|mut d| d.next().is_some()))
        .collect();
    if !subs.is_empty() {
        return Err(format!(
            "the worktree has a checked-out submodule ({}): its work is never read; keep wrote nothing",
            subs.join(", ")
        ));
    }
    // Ignored files included: a new file git ignores under a named path is not marked either, and
    // the patch would leave it out without a word.
    let unmarked = names(&git(
        gitdir,
        worktree,
        &["ls-files", "-z", "--others"],
        paths,
        LIST_MAX,
    )?);
    if !unmarked.is_empty() {
        return Err(format!(
            "not marked: run `git add -N` on {} first, so that the patch holds them; keep wrote nothing",
            unmarked.join(", ")
        ));
    }
    let changed = names(&git(
        gitdir,
        worktree,
        &[
            "diff",
            "-z",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=all",
        ],
        paths,
        LIST_MAX,
    )?);
    for p in paths {
        let under = format!("{p}/");
        if !changed.iter().any(|n| n == p || n.starts_with(&under)) {
            return Err(format!(
                "no change under {p}: name only the change's paths; keep wrote nothing"
            ));
        }
    }
    let bytes = git(
        gitdir,
        worktree,
        &[
            "diff",
            "--binary",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--ignore-submodules=all",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ],
        paths,
        DIFF_MAX,
    )?;
    if bytes.is_empty() {
        return Err("the diff of these paths is empty; keep wrote nothing".into());
    }
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let files = crate::hooks::tracked_files::header_paths(&bytes)
        .into_iter()
        .collect();
    Ok(Kept {
        bytes,
        sha256,
        files,
        changed,
    })
}

/// Issue 2812: where the hold list of a `trust_hold` task's project is read: the project's own
/// clone, its default branch and the lists set at the door. The run's own refs are the worker's to
/// write, so the base is never read from them.
pub struct HoldAt {
    clone: PathBuf,
    branch: String,
    door: Door,
}

/// `HoldAt` of `task`, or `None` for a task that is not held (`design_approval::trust_hold`).
pub fn hold_at(
    c: &rusqlite::Connection,
    repos: &Path,
    task: &str,
) -> rusqlite::Result<Option<HoldAt>> {
    if !design_approval::trust_hold(c, task)? {
        return Ok(None);
    }
    let Some((slug, branch)) = design_approval::project_branch(c, task)? else {
        return Ok(None);
    };
    Ok(Some(HoldAt {
        door: Door::load(c, &slug)?,
        clone: repos.join(slug),
        branch,
    }))
}

/// Issue 2812: what the whole worktree changes against its merge base with the default branch,
/// tracked or new and whatever paths the worker named, and the hold list covers
/// (`design_approval::held_paths`); with the place of the list that cannot be read, if one cannot.
/// `kept`, the changed paths `read` found for its patch (`Kept::changed`), are judged too: the
/// patch is against the index, so it can hold a file that the worktree has back as the merge base
/// has it.
/// New files are read with git's ignore rules, which leave out the empty files the sandbox keeps
/// at places of its own (`run_repo::SANDBOX_MASKS`); one committed all the same is seen at the
/// push. The worktree has no checked-out submodule (`read`).
pub fn held(
    gitdir: &Path,
    worktree: &Path,
    at: &HoldAt,
    kept: &[String],
) -> Result<(Vec<String>, Option<&'static str>), String> {
    let base = design_approval::clone_base(&at.clone, &at.branch).ok_or_else(|| {
        format!(
            "the default branch {} of the project's clone cannot be read, so whether the change \
             touches the project's hold list is not known; keep wrote nothing",
            at.branch
        )
    })?;
    let list = design_approval::hold_list(&at.clone, &base, &at.door);
    let run = |args: &[&str]| git(gitdir, worktree, args, &[], LIST_MAX);
    let merge_base = run(&["merge-base", &base, "HEAD"])?;
    let merge_base = String::from_utf8_lossy(&merge_base).trim().to_string();
    let mut changed: BTreeSet<String> = names(&run(&[
        "diff",
        "-z",
        "--name-only",
        "--no-renames",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        &merge_base,
    ])?)
    .into_iter()
    .collect();
    changed.extend(names(&run(&[
        "ls-files",
        "-z",
        "--others",
        "--exclude-standard",
    ])?));
    let judged = changed.iter().chain(kept).cloned().collect();
    let held = design_approval::held_paths(&judged, &changed, &list);
    Ok((held, list.err()))
}

/// Issue 2812: whether a push or update of `task` is accepted and not ended. It judges what the
/// ledger held when its job started, so no held change is recorded beside it.
pub fn push_under_way(c: &rusqlite::Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb IN ('push', 'update')
                        AND status = 'accepted' AND json_extract(args_json, '$.task') = ?1)",
        [task],
        |r| r.get(0),
    )
}

/// A patch placed in the kept folder, standing until `done` (its record was committed) or `undo`.
pub struct Placed {
    dir: OwnedFd,
    aside: Option<String>,
}

impl Placed {
    /// The record stands: the entry moved aside goes.
    pub fn done(self) {
        if let Some(aside) = &self.aside {
            let _ = fs::unlinkat(&self.dir, aside.as_str(), AtFlags::empty());
        }
    }

    /// The record does not stand: the patch goes and the entry moved aside comes back.
    pub fn undo(self) {
        let _ = fs::unlinkat(&self.dir, PATCH, AtFlags::empty());
        if let Some(aside) = &self.aside {
            let _ = fs::renameat_with(
                &self.dir,
                aside.as_str(),
                &self.dir,
                PATCH,
                RenameFlags::NOREPLACE,
            );
        }
    }
}

/// Why opening the kept folder failed.
fn keep_folder_error(e: &std::io::Error) -> String {
    match e.raw_os_error().map(Errno::from_raw_os_error) {
        Some(Errno::LOOP) | Some(Errno::NOTDIR) => {
            "the run's kept folder is a symbolic link or not a folder, which keep never follows; keep wrote nothing".into()
        }
        Some(Errno::NOENT) => {
            "the run has no kept folder, and keep never makes one; keep wrote nothing".into()
        }
        _ => format!("the run's kept folder cannot be opened: {}", e.kind()),
    }
}

/// Put `bytes` as `change.patch` into the kept folder of `worktree`, through no link, the entry
/// there moved aside first.
pub fn place(worktree: &Path, bytes: &[u8]) -> Result<Placed, String> {
    let root = transfer::open_dir(None, worktree)
        .map_err(|e| format!("the run's worktree cannot be opened: {}", e.kind()))?;
    let dir = transfer::open_dir(Some(&root), Path::new(run_repo::KEEP))
        .map_err(|e| keep_folder_error(&e))?;
    let id = crate::hooks::tracked_files::random_id();
    let aside = match fs::statat(&dir, PATCH, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => None,
        Err(e) => {
            return Err(format!(
                "{PATCH} in the kept folder cannot be read: {}",
                std::io::Error::from(e).kind()
            ));
        }
        Ok(st) if FileType::from_raw_mode(st.st_mode) == FileType::Directory => {
            return Err(format!(
                "{PATCH} in the kept folder is a folder; keep wrote nothing"
            ));
        }
        Ok(_) => {
            let aside = format!(".{PATCH}.{id}.old");
            fs::renameat_with(&dir, PATCH, &dir, aside.as_str(), RenameFlags::NOREPLACE).map_err(
                |e| {
                    format!(
                        "{PATCH} in the kept folder cannot be moved aside: {}",
                        std::io::Error::from(e).kind()
                    )
                },
            )?;
            Some(aside)
        }
    };
    let placed = Placed { dir, aside };
    let tmp = format!(".{PATCH}.{id}.tmp");
    if let Err(why) = transfer::place_in(&placed.dir, &tmp, PATCH, bytes, |f, b| f.write_all(b)) {
        // Nothing of this call is under `PATCH`: only the entry moved aside comes back.
        if let Some(aside) = &placed.aside {
            let _ = fs::renameat_with(
                &placed.dir,
                aside.as_str(),
                &placed.dir,
                PATCH,
                RenameFlags::NOREPLACE,
            );
        }
        return Err(why);
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// Diff review round 2: the run is open to `keep` only while it is a code run not over with a
    /// worktree and no rebuild open, as the door reads it before the git runs and before the write.
    #[test]
    fn a_closed_rebuilt_or_document_run_is_not_open_to_keep() {
        use crate::db::writer::{RunUpsert, StateWriter, write_event};
        let t = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&t.path().join("state.db")).unwrap();
        let add = |task: &str, kind: &str| {
            let run = w
                .upsert_run(&RunUpsert {
                    task_id: task,
                    project_slug: "p",
                    status: Some("in_use"),
                    ..Default::default()
                })
                .unwrap();
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                     VALUES (?1, ?2, ?3, 'fake', 'b', ?4)",
                    rusqlite::params![run, format!("{task}-s"), kind, format!("/w/{task}")],
                )
                .unwrap();
        };
        add("c", "code");
        add("d", "document");
        assert_eq!(
            open_run(w.conn(), "c").unwrap(),
            Ok(std::path::PathBuf::from("/w/c"))
        );
        assert!(open_run(w.conn(), "d").unwrap().is_err());
        assert!(open_run(w.conn(), "none").unwrap().is_err());
        write_event(
            &w,
            "rebuild_asked",
            "secretary",
            Some("c"),
            &serde_json::json!({"task_id": "c", "keep": [], "reason": "r"}),
        )
        .unwrap();
        let why = open_run(w.conn(), "c").unwrap().unwrap_err();
        assert!(why.contains("rebuild"), "{why}");
        add("e", "code");
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = 'e'",
                [],
            )
            .unwrap();
        assert!(open_run(w.conn(), "e").unwrap().is_err());
    }

    /// Diff review round 1: a new file git ignores, under a named folder beside a tracked change,
    /// is not marked either, and refuses the call rather than being left out of the patch.
    #[test]
    fn an_ignored_new_file_under_a_named_folder_is_refused() {
        let t = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        std::fs::create_dir_all(t.join("src")).unwrap();
        git_in(&t, &["init", "-q", "-b", "main"]);
        std::fs::write(t.join(".gitignore"), "*.gen\n").unwrap();
        std::fs::write(t.join("src/a.rs"), "a\n").unwrap();
        git_in(&t, &["add", "-A"]);
        git_in(&t, &["commit", "-q", "-m", "first"]);
        std::fs::write(t.join("src/a.rs"), "a changed\n").unwrap();
        std::fs::write(t.join("src/b.gen"), "made\n").unwrap();
        let why = read(&t.join(".git"), &t, &["src".to_string()])
            .err()
            .expect("an ignored new file is refused");
        assert!(why.contains("src/b.gen"), "{why}");
        assert!(why.contains("git add -N"), "{why}");
        // Marked, it is kept with the change.
        git_in(&t, &["add", "-N", "-f", "src/b.gen"]);
        let kept = read(&t.join(".git"), &t, &["src".to_string()]).unwrap();
        assert_eq!(kept.files, vec!["src/a.rs", "src/b.gen"]);
    }

    /// Issue 2812, diff review round 1: a held file changed in the index and put back in the
    /// worktree is no net change, but the patch holds it, so the task is held for it.
    #[test]
    fn a_held_file_the_patch_alone_holds_is_held() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let (clone, tree) = (root.join("clone"), root.join("tree"));
        std::fs::create_dir_all(clone.join(".github")).unwrap();
        git_in(&clone, &["init", "-q", "-b", "main"]);
        std::fs::write(clone.join(".github/design-hold"), "held.rs\n").unwrap();
        std::fs::write(clone.join("held.rs"), "first\n").unwrap();
        std::fs::write(clone.join("plain.rs"), "first\n").unwrap();
        // Diff review round 2: taken out, this line is `--- a/held.rs` in the patch, as a header.
        std::fs::write(clone.join("note.md"), "a note\n-- a/held.rs\n").unwrap();
        git_in(&clone, &["add", "-A"]);
        git_in(&clone, &["commit", "-q", "-m", "first"]);
        git_in(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let (from, to) = (clone.to_str().unwrap(), tree.to_str().unwrap());
        git_in(&root, &["clone", "-q", from, to]);
        let at = HoldAt {
            clone,
            branch: "main".into(),
            door: Door::default(),
        };
        let held = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
            let kept = read(&tree.join(".git"), &tree, &paths).unwrap();
            held(&tree.join(".git"), &tree, &at, &kept.changed).unwrap()
        };
        std::fs::write(tree.join("plain.rs"), "second\n").unwrap();
        std::fs::write(tree.join("note.md"), "a note\n").unwrap();
        assert_eq!(held(&["plain.rs", "note.md"]), (vec![], None));
        std::fs::write(tree.join("held.rs"), "second\n").unwrap();
        git_in(&tree, &["add", "held.rs"]);
        std::fs::write(tree.join("held.rs"), "first\n").unwrap();
        assert_eq!(held(&["held.rs"]), (vec!["held.rs".to_string()], None));
        // Diff review round 4: with no ref of origin's in the clone nothing is judged, so nothing
        // is kept, also where a tag has the ref's whole name.
        let origin = "refs/remotes/origin/main";
        git_in(&at.clone, &["tag", origin, "HEAD"]);
        git_in(&at.clone, &["update-ref", "-d", origin]);
        let why = super::held(&tree.join(".git"), &tree, &at, &[]).unwrap_err();
        assert!(why.contains("keep wrote nothing"), "{why}");
    }
}
