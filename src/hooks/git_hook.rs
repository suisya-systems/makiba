//! `makiba hook pre-commit|pre-merge-commit|pre-applypatch|commit-msg|applypatch-msg`
//! (Issue 136, line L-K12):
//! the git hooks that keep a token-shaped line out of the history. `makibad` points a code run's
//! `core.hooksPath` at a folder of its own whose scripts run these, and then the project's own
//! hook of the same name (Issue 236; see `install`).
//!
//! Unlike the Claude Code hooks of this module's parent these are run by git: they read no JSON
//! payload. The first three read every blob the index would commit that differs from `HEAD`, as
//! raw bytes from the object store (no diff text, so attributes, text conversion and binary
//! detection change nothing); `commit-msg` and `applypatch-msg` (`git am`) read the message file
//! git names. A match refuses
//! (exit 1) naming the file, the line and the shape, never the matched text. Anything that cannot
//! be read refuses too.
//!
//! The same hooks refuse what raises the count of a string makibad knows to be private (Issue
//! 2052, line L-K14; see `private_strings`), by the push's rule: `pre-commit` and
//! `pre-applypatch` compare the index with `HEAD` and with each `MERGE_HEAD`, and refuse a kind
//! whose count rose against every one. git 2.43 writes an automatic merge's tree before
//! `pre-merge-commit` and `MERGE_HEAD` only before `commit-msg`, so the scanner script's first
//! `pre-merge-commit` call records the index's tree (`MERGE_RECORD`) and `commit-msg` checks that
//! tree against both parents. `commit-msg` and `applypatch-msg` refuse a message holding a known
//! value. The list is read from the folder `core.hooksPath` names; an absent list refuses nothing
//! here (the push refuses every job then). It is read as the run's project reads it, without
//! that project's own repository name, as the push reads it (Issue 2084: `RUN_PROJECT_KEY` in the
//! run's own `config`, and `private_strings::read_for`). Every refusal makiba prints for these
//! hooks passes through `private_strings::redact`.
//!
//! `pre-commit` and `pre-applypatch` also refuse a file that was in conflict and still holds git's
//! conflict marks (Issue 2608, step S-27; see `conflict_marks`): the push would refuse the branch,
//! and a later commit does not take the marks out of the history.
//!
//! When the message is clean, `commit-msg` also checks a test commit before it is made (Issue
//! 322, line L-K9; see `test_commit`): an `Acceptance-Test` line git does not read as a trailer, a
//! declared path the commit does not change, or a declared test that starts makibad directly.
//! Before that, and in `prepare-commit-msg` and `applypatch-msg` too (cherry-pick, revert, a
//! rebase's picks and `git am` run no `commit-msg`), no commit is made while a design-first task
//! waits for the person's yes (Issue 2463, line L-K13; see `test_commit::design_wait`).
//!
//! `makiba hook prepare-commit-msg <pid>` (Issue 300, line L-K3) holds git's flag that skips the
//! hooks: git runs `prepare-commit-msg` even with that flag, and its script passes the id of the
//! git that runs it, whose argv (as exec received it, after the shell) is read for the flag
//! (`skipping_flag`). It reads no shell text. A commit git's own rebase makes with the flag
//! (`git rebase --continue` after a stop; git 2.43's cherry-pick continues without it, and
//! revert commits in its own process) is refused too, with no exception (Issue 300, the
//! person's choice): the refusal names `git merge` as the way to bring a branch up to date.
//! An argv that cannot be read, or that shows no word, refuses the commit.
//! This holds on Linux and on macOS (Issue 2541), where `base::process` gives the argv; elsewhere
//! (`process::SHOWS_ARGV` false) it passes and the worker's Bash hook keeps reading the flag in
//! the command text. The macOS side was not measured on a Mac when it was written. Not known is
//! whether the agent program's own sandbox shows git's argv to this hook there: where it does
//! not, every commit of a worker is refused with the system's error, and none passes unread.

use super::Refusal;
use super::private_strings::{self, Kind, Known, Tally};
use crate::base::process;
use regex::bytes::Regex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// The git hooks of the scanner, by the names git runs them.
pub const NAMES: [&str; 5] = [
    "pre-commit",
    "pre-merge-commit",
    "pre-applypatch",
    "commit-msg",
    "applypatch-msg",
];

/// The fixed list of token shapes: a name and a pattern each.
const SHAPES: [(&str, &str); 6] = [
    ("an AWS access key id", r"AKIA[0-9A-Z]{16}"),
    ("a GitHub token", r"gh[pousr]_[A-Za-z0-9]{36}"),
    (
        "a GitHub fine-grained token",
        r"github_pat_[A-Za-z0-9_]{82}",
    ),
    ("a private key", r"-----BEGIN ([A-Z0-9]+ )?PRIVATE KEY-----"),
    ("an Anthropic key", r"sk-ant-[A-Za-z0-9_-]{20,}"),
    ("a Slack token", r"xox[abprs]-[A-Za-z0-9-]{10,}"),
];

/// The first token shape in `bytes`: its name and its 1-based line.
pub fn find(bytes: &[u8]) -> Option<(&'static str, usize)> {
    SHAPES
        .iter()
        .filter_map(|(name, pattern)| {
            let m = Regex::new(pattern).expect("a valid pattern").find(bytes)?;
            Some((m.start(), *name))
        })
        .min()
        .map(|(at, name)| {
            let line = bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1;
            (name, line)
        })
}

pub(super) fn git(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// Every path and blob the index holds that differs from `HEAD` (all of it before a first
/// commit), gitlinks and deletions left out.
pub(super) fn staged() -> Result<Vec<(String, String)>, String> {
    let base = match git(&["rev-parse", "--verify", "-q", "HEAD^{tree}"]) {
        Ok(t) => String::from_utf8_lossy(&t).trim().to_string(),
        // No commit yet: the empty tree, in the repository's own hash.
        Err(_) => {
            let t = git(&["hash-object", "-t", "tree", "/dev/null"])?;
            String::from_utf8_lossy(&t).trim().to_string()
        }
    };
    let raw = git(&[
        "diff-index",
        "--cached",
        "--raw",
        "-z",
        "--no-renames",
        "--no-abbrev",
        &base,
    ])?;
    // `:<old mode> <new mode> <old oid> <new oid> <status>` NUL `<path>` NUL, repeated.
    let mut fields = raw.split(|&b| b == 0).filter(|f| !f.is_empty());
    let mut out = Vec::new();
    while let Some(meta) = fields.next() {
        let path = fields.next().ok_or("git diff-index ended early")?;
        let meta = String::from_utf8_lossy(meta);
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [_, mode, _, oid, status] = parts[..] else {
            return Err(format!("cannot read git diff-index: {meta}"));
        };
        if status == "D" || mode == "160000" {
            continue;
        }
        out.push((String::from_utf8_lossy(path).into_owned(), oid.to_string()));
    }
    Ok(out)
}

/// The line the scanner holds.
const LINE: crate::lines::Id = crate::lines::L_K12;

/// The line the private-string checks hold (Issue 2052).
const PRIVATE_LINE: crate::lines::Id = crate::lines::L_K14;

/// The line the check for leftover conflict marks serves (Issue 2608): no file tool wrote them.
const MARKS_LINE: crate::lines::Id = crate::lines::S_27;

/// The environment variable the scanner script sets on its first makiba call of a hook, before
/// the project's hook runs (Issue 2052): `first`.
pub const PASS_ENV: &str = "MAKIBA_HOOK_PASS";

/// The file, in the run's git folder (`git rev-parse --git-path`), where the first
/// `pre-merge-commit` call of an automatic merge records `<HEAD> <tree>` for `commit-msg`.
pub const MERGE_RECORD: &str = "makiba-merge-tree";

/// What a refusal of a known private string asks.
const PRIVATE_ASK: &str = "text private to the person's machine must not enter the git history: \
     take it out, or write a stand-in (<home>, example.com)";

/// The known private strings, from the folder `core.hooksPath` names. No key, or no list file
/// there: none. Anything else that fails is a refusal naming no path.
fn known_list() -> Result<Vec<Known>, Refusal> {
    let cannot = |why: String| {
        Refusal::new(
            PRIVATE_LINE,
            "the list of known private strings",
            format!(
                "the list of known private strings cannot be read ({why}), so this commit \
                 cannot be checked for them"
            ),
        )
    };
    let out = Command::new("git")
        .args(["config", "--path", "--get", "core.hooksPath"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| cannot(format!("cannot run git config: {e}")))?;
    match out.status.code() {
        Some(0) => {}
        Some(1) => return Ok(Vec::new()),
        code => {
            return Err(cannot(format!(
                "git config --get core.hooksPath failed (exit {})",
                code.map_or("by a signal".to_string(), |c| c.to_string())
            )));
        }
    }
    let dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']));
    if let Err(e) = std::fs::symlink_metadata(dir.join(private_strings::FILE))
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return Ok(Vec::new());
    }
    let project = run_project().map_err(cannot)?;
    private_strings::read_for(&dir, project.as_deref()).map_err(cannot)
}

/// The run's project (`RUN_PROJECT_KEY`, Issue 2084): named alike by the `config` file of the git
/// folder and by that of the common git folder, each read as a file alone; else none. The worker
/// can point either folder elsewhere (the workplace's `.git` file, a `commondir` file,
/// `GIT_DIR`, `GIT_COMMON_DIR`), but the run's branch lives in the common folder, so a commit
/// that reaches it has the run's own `config`, which the worker cannot write, as the common one;
/// a folder of the worker's own as the other then names another project and nothing is left
/// out. A value from the command line or the environment is never read. Errors name no path.
fn run_project() -> Result<Option<String>, String> {
    let mut named = Vec::new();
    for which in ["--absolute-git-dir", "--git-common-dir"] {
        let dir = git(&["rev-parse", "--path-format=absolute", which])
            .map_err(|_| format!("git rev-parse {which} failed"))?;
        let dir = PathBuf::from(String::from_utf8_lossy(&dir).trim_end_matches(['\r', '\n']));
        named.push(project_in(&dir)?);
    }
    Ok(match &named[..] {
        [Some(a), Some(b)] if a == b => Some(a.clone()),
        _ => None,
    })
}

/// `RUN_PROJECT_KEY` in the `config` file of the git folder `dir`; none when it is not there.
fn project_in(dir: &Path) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .arg("config")
        .arg("--file")
        .arg(dir.join("config"))
        .args(["--get", RUN_PROJECT_KEY])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git config: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        )),
        Some(1) => Ok(None),
        code => Err(format!(
            "git config --get {RUN_PROJECT_KEY} failed (exit {})",
            code.map_or("by a signal".to_string(), |c| c.to_string())
        )),
    }
}

/// One entry of `git diff-index --raw -z` or `git diff-tree --raw -z` output.
struct RawEntry {
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    path: String,
}

/// The entries of `--raw -z --no-renames` output: `:<old mode> <new mode> <old oid> <new oid>
/// <status>` NUL `<path>` NUL, repeated.
fn raw_entries(raw: &[u8]) -> Result<Vec<RawEntry>, String> {
    let mut fields = raw.split(|&b| b == 0).filter(|f| !f.is_empty());
    let mut out = Vec::new();
    while let Some(meta) = fields.next() {
        let path = fields.next().ok_or("git's raw diff ended early")?;
        let meta = String::from_utf8_lossy(meta);
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_oid, new_oid, _] = parts[..] else {
            return Err(format!("cannot read git's raw diff: {meta}"));
        };
        out.push(RawEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            path: String::from_utf8_lossy(path).into_owned(),
        });
    }
    Ok(out)
}

/// What a change adds by the push's rule (Issue 2010): given its raw diff against each parent,
/// the first tally (a kind, or one repository's name) whose count in paths and blobs rose against
/// every parent, with the first path whose own count of it rose against the first parent and its
/// line in that path's new blob (none
/// when the path itself holds it). A side whose id is all zeros counts nothing; a gitlink counts
/// its path only.
fn added(
    raws: &[Vec<u8>],
    list: &[Known],
) -> Result<Option<(Kind, String, Option<usize>)>, String> {
    let zero = |oid: &str| oid.bytes().all(|b| b == b'0');
    let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
    let mut rises: Vec<HashMap<Tally, i64>> = Vec::new();
    let mut where_first: HashMap<Tally, (String, Option<String>)> = HashMap::new();
    for (i, raw) in raws.iter().enumerate() {
        let mut rise: HashMap<Tally, i64> = HashMap::new();
        for e in raw_entries(raw)? {
            let mut side = |mode: &str, oid: &str| -> Result<HashMap<Tally, i64>, String> {
                let mut n: HashMap<Tally, i64> = HashMap::new();
                if zero(oid) {
                    return Ok(n);
                }
                for (k, c) in private_strings::counts(e.path.as_bytes(), list) {
                    *n.entry(k).or_default() += c as i64;
                }
                if mode != "160000" {
                    if !blobs.contains_key(oid) {
                        blobs.insert(oid.to_string(), git(&["cat-file", "blob", oid])?);
                    }
                    for (k, c) in private_strings::counts(&blobs[oid], list) {
                        *n.entry(k).or_default() += c as i64;
                    }
                }
                Ok(n)
            };
            let new = side(&e.new_mode, &e.new_oid)?;
            let old = side(&e.old_mode, &e.old_oid)?;
            // Each tally once, whichever side holds it.
            let mut keys: Vec<Tally> = new.keys().chain(old.keys()).copied().collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let d = new.get(&k).copied().unwrap_or(0) - old.get(&k).copied().unwrap_or(0);
                if d == 0 {
                    continue;
                }
                if d > 0 && i == 0 && !where_first.contains_key(&k) {
                    let blob =
                        (!zero(&e.new_oid) && e.new_mode != "160000").then(|| e.new_oid.clone());
                    where_first.insert(k, (e.path.clone(), blob));
                }
                *rise.entry(k).or_default() += d;
            }
        }
        rises.push(rise);
    }
    // Each kind of the machine's strings, and each repository's name, as the push counts them.
    let mut tallies: Vec<Tally> = private_strings::counts(b"", list)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    tallies.sort();
    for tally in tallies {
        if rises.is_empty()
            || !rises
                .iter()
                .all(|r| r.get(&tally).copied().unwrap_or(0) > 0)
        {
            continue;
        }
        let (path, blob) = where_first
            .get(&tally)
            .cloned()
            .unwrap_or_else(|| ("a file".to_string(), None));
        let (kind, one) = tally;
        // The line of the value that rose: the one name, else any value of the kind.
        let of = one.map_or(list, |i| &list[i..=i]);
        let line = blob.and_then(|oid| {
            blobs
                .get(&oid)
                .and_then(|b| private_strings::line_of_kind(b, of, kind))
        });
        return Ok(Some((kind, path, line)));
    }
    Ok(None)
}

/// The ids `MERGE_HEAD` lists; none when there is no merge in progress.
fn merge_heads() -> Result<Vec<String>, String> {
    let path = git(&["rev-parse", "--git-path", "MERGE_HEAD"])?;
    let path = String::from_utf8_lossy(&path).trim_end().to_string();
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text.split_whitespace().map(str::to_string).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read MERGE_HEAD: {e}")),
    }
}

/// `HEAD`'s commit, if there is one.
fn head_commit() -> Option<String> {
    git(&["rev-parse", "--verify", "-q", "HEAD^{commit}"])
        .ok()
        .map(|h| String::from_utf8_lossy(&h).trim().to_string())
}

/// The path of `MERGE_RECORD`.
fn record_path() -> Result<PathBuf, String> {
    let path = git(&["rev-parse", "--git-path", MERGE_RECORD])?;
    Ok(PathBuf::from(String::from_utf8_lossy(&path).trim_end()))
}

/// Remove `MERGE_RECORD`; an absent one is no error.
fn remove_record(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove the merge's record: {e}")),
    }
}

/// The refusal of what a change adds.
fn adds_refusal(kind: Kind, path: &str, line: Option<usize>, merge: bool) -> Refusal {
    let words = kind.words();
    let against = if merge { " against both parents" } else { "" };
    let (matched, what) = match line {
        Some(n) => (
            format!("{path}, line {n}, {words}"),
            format!("{path} adds {words} (line {n})"),
        ),
        None => (
            format!("{path}, {words}"),
            format!("the path {path} adds {words}"),
        ),
    };
    let what = if merge {
        format!("the merge: {what}{against}")
    } else {
        what
    };
    Refusal::new(PRIVATE_LINE, matched, format!("{what}; {PRIVATE_ASK}"))
}

/// The private-string check of the staged change: the index against `HEAD` (the empty tree
/// before a first commit) and each `MERGE_HEAD`.
fn private_staged(list: &[Known]) -> Result<(), Refusal> {
    let cannot = |why: String| Refusal::new(PRIVATE_LINE, "the staged files", why);
    let base = match head_commit() {
        Some(h) => h,
        None => {
            let t = git(&["hash-object", "-t", "tree", "/dev/null"]).map_err(cannot)?;
            String::from_utf8_lossy(&t).trim().to_string()
        }
    };
    let heads = merge_heads().map_err(cannot)?;
    let mut raws = Vec::new();
    for p in std::iter::once(&base).chain(heads.iter()) {
        raws.push(
            git(&[
                "diff-index",
                "--cached",
                "--raw",
                "-z",
                "--no-renames",
                "--no-abbrev",
                p,
            ])
            .map_err(cannot)?,
        );
    }
    match added(&raws, list).map_err(cannot)? {
        None => Ok(()),
        Some((kind, path, line)) => Err(adds_refusal(kind, &path, line, !heads.is_empty())),
    }
}

/// The object `rev` names, asked with `git rev-parse -q --verify`; none when it names nothing.
fn object(rev: &str) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .args(["rev-parse", "-q", "--verify", "--end-of-options", rev])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => Err(format!(
            "git rev-parse failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// The blob of `path` in `HEAD`; none before a first commit, or when `HEAD` has no file there.
fn blob_at_head(path: &str) -> Result<Option<String>, String> {
    if head_commit().is_none() {
        return Ok(None);
    }
    // `<mode> <type> <oid>` TAB `<path>` NUL.
    let raw = git(&[
        "--literal-pathspecs",
        "ls-tree",
        "-z",
        "--full-tree",
        "HEAD",
        "--",
        path,
    ])?;
    let raw = String::from_utf8_lossy(&raw);
    let mut words = raw.split(['\t', ' ']).skip(1);
    Ok(match (words.next(), words.next()) {
        (Some("blob"), Some(oid)) => Some(oid.to_string()),
        _ => None,
    })
}

/// Each path git's index records as having been in conflict and staged since, with the blobs that
/// were in conflict there by stage (1 the base, 2 ours, 3 theirs): its resolve-undo entries,
/// `<mode> <oid> <stage>` TAB `<path>` NUL.
fn were_in_conflict() -> Result<HashMap<String, HashMap<String, String>>, String> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let raw = git(&["ls-files", "--resolve-undo", "--full-name", "-z"])?;
    for entry in raw.split(|&b| b == 0).filter(|f| !f.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        let Some((meta, path)) = entry.split_once('\t') else {
            return Err("cannot read git ls-files --resolve-undo".into());
        };
        let [mode, oid, stage] = meta.split(' ').collect::<Vec<_>>()[..] else {
            return Err("cannot read git ls-files --resolve-undo".into());
        };
        let stages = out.entry(path.to_string()).or_default();
        // A submodule's commit is no blob.
        if mode != "160000" {
            stages.insert(stage.to_string(), oid.to_string());
        }
    }
    Ok(out)
}

/// `git` with the arguments `args` and `index` as its index.
fn git_with_index(index: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// How long git makes the conflict marks of each of `paths`: its `conflict-marker-size` attribute,
/// and 7 where that is not a number above 0, as git's merge reads it. Both by the worktree's
/// `.gitattributes` as they are now and by `HEAD`'s, which are what git read when it met the
/// conflict: the resolution may have changed them. `HEAD`'s are read through an index of its files
/// that stands in the run's git folder for the two calls alone.
fn mark_sizes(paths: &[&str]) -> Result<HashMap<String, Vec<usize>>, String> {
    let read = |cached: &[&'static str]| -> Vec<&str> {
        let mut args = vec!["check-attr", "-z"];
        args.extend(cached);
        args.extend(["conflict-marker-size", "--"]);
        args.extend(paths);
        args
    };
    let mut raws = vec![git(&read(&[]))?];
    if head_commit().is_some() {
        let name = format!("makiba-head-index-{}", std::process::id());
        let index = git(&["rev-parse", "--path-format=absolute", "--git-path", &name])?;
        let index = PathBuf::from(String::from_utf8_lossy(&index).trim_end());
        let at_head = git_with_index(&index, &["read-tree", "HEAD"])
            .and_then(|_| git_with_index(&index, &read(&["--cached"])));
        let _ = std::fs::remove_file(&index);
        raws.push(at_head?);
    }
    let mut out: HashMap<String, Vec<usize>> = HashMap::new();
    for raw in &raws {
        // `<path>` NUL `<attribute>` NUL `<value>` NUL, for each path.
        let fields: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
        for entry in fields.chunks_exact(3) {
            let size = String::from_utf8_lossy(entry[2]).parse().unwrap_or(0);
            out.entry(String::from_utf8_lossy(entry[0]).into_owned())
                .or_default()
                .push(if size == 0 { 7 } else { size });
        }
    }
    Ok(out)
}

/// The lines of `bytes` shaped like a conflict mark git writes, each with its 1-based number. For
/// a size of `sizes`: that many or more of `<`, `>` or `|` and then a space or the line's end, or
/// a line of exactly that many `=`, and with `nested` (a merge of renamed files, whose marks git
/// makes one longer) of one more too. git's own check (`git diff --check`) is not used: with git
/// 2.43 it passes over a file holding a NUL byte or whose `diff` attribute is unset, and over
/// marks longer than the size.
fn marks<'a>(bytes: &'a [u8], sizes: &[usize], nested: bool) -> Vec<(usize, &'a [u8])> {
    let shaped = |l: &[u8]| {
        let Some(&c) = l.first() else { return false };
        let run = l.iter().take_while(|&&b| b == c).count();
        sizes.iter().any(|&size| match c {
            b'<' | b'>' | b'|' => run >= size && matches!(l.get(run), None | Some(b' ')),
            b'=' => run == l.len() && (run == size || nested && run == size + 1),
            _ => false,
        })
    };
    lines(bytes)
        .enumerate()
        .filter(|(_, l)| shaped(l))
        .map(|(i, l)| (i + 1, l))
        .collect()
}

/// The lines of `bytes`, without their ends.
fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
}

/// A path that was in conflict, and what a file resolved from it is compared with.
struct Conflict {
    path: String,
    sizes: Vec<usize>,
    /// Only one blob was in conflict here, as where both sides renamed the file: git recorded its
    /// own merge, whose marks are one longer.
    nested: bool,
    /// `HEAD`'s file, the base, ours and theirs, as far as there are such.
    sides: [Option<Vec<u8>>; 4],
}

impl Conflict {
    /// The first line of `new` that is a mark the sides do not explain. The same line as often as
    /// `HEAD`'s file or a side holds it, or as both sides together add it to the base, was not
    /// left by the conflict; one more was. In git's own merge its longer marks explain nothing.
    fn first_mark_left(&self, new: &[u8]) -> Option<usize> {
        let mut counts: [HashMap<&[u8], usize>; 4] = Default::default();
        for (i, side) in self.sides.iter().enumerate() {
            let side = side.as_deref().unwrap_or_default();
            for (_, l) in marks(side, &self.sizes, self.nested) {
                let run = l.iter().take_while(|&&b| b == l[0]).count();
                if i > 0 && self.nested && self.sizes.iter().any(|s| run == s + 1) {
                    continue;
                }
                *counts[i].entry(l).or_default() += 1;
            }
        }
        let mut seen: HashMap<&[u8], usize> = HashMap::new();
        marks(new, &self.sizes, self.nested)
            .into_iter()
            .find(|(_, l)| {
                let [head, base, ours, theirs] =
                    [0, 1, 2, 3].map(|i| counts[i].get(l).copied().unwrap_or(0));
                let n = seen.entry(l).or_default();
                *n += 1;
                *n > head
                    .max(ours)
                    .max(theirs)
                    .max((ours + theirs).saturating_sub(base))
            })
            .map(|(line, _)| line)
    }

    /// Whether `new`, at another path, is this file moved with its marks. git writes both sides of
    /// a conflict into the file, so `new` holds more than half of the lines of each side, and more
    /// than half of those that side holds and the other does not: lines both hold may stand in any
    /// file. Of git's own merge (`nested`) it holds every line. Blank lines and marks are left
    /// out, and each line counts once. Where git had no two sides to write, as when one deleted
    /// the file, it left no marks.
    fn moved_to(&self, new: &[u8]) -> bool {
        let text = |bytes| -> HashSet<&[u8]> {
            let marks = marks(bytes, &self.sizes, self.nested);
            let marks: HashSet<&[u8]> = marks.into_iter().map(|(_, l)| l).collect();
            lines(bytes)
                .filter(|l| !l.trim_ascii().is_empty() && !marks.contains(l))
                .collect()
        };
        let sides: Vec<HashSet<&[u8]>> = self.sides[2..]
            .iter()
            .flatten()
            .map(|side| text(side))
            .collect();
        let new = text(new);
        let mostly = |of: &HashSet<&[u8]>| of.intersection(&new).count() * 2 > of.len();
        match &sides[..] {
            [merged] if self.nested => !merged.is_empty() && merged.is_subset(&new),
            [ours, theirs] => {
                let own = [ours - theirs, theirs - ours];
                if ours == theirs {
                    // They differ in order alone: git wrote every line, and so must `new` hold.
                    return !ours.is_empty() && ours.is_subset(&new);
                }
                mostly(ours)
                    && mostly(theirs)
                    && own.iter().all(|side| side.is_empty() || mostly(side))
            }
            _ => false,
        }
    }
}

/// Issue 2608: no `staged` file that was in conflict still holds git's conflict marks (see
/// `Conflict::first_mark_left`). A path that was in conflict and is no longer in the index may
/// have been moved, so the other staged files are looked at for it too. git keeps its record of a
/// conflict after the commit that ends it, until a merge or a checkout makes the index again; it
/// is read then too, since a squash merge or `cherry-pick -n` leaves no sign of a step in progress.
fn conflict_marks(staged: &[(String, String)]) -> Result<(), Refusal> {
    let cannot = |why: String| Refusal::new(MARKS_LINE, "the staged files", why);
    let blob = |oid: &str| git(&["cat-file", "blob", oid]).map_err(cannot);
    let recorded = were_in_conflict().map_err(cannot)?;
    let mut paths: Vec<&str> = Vec::new();
    let mut gone: HashSet<&str> = HashSet::new();
    for path in recorded.keys() {
        if staged.iter().any(|(p, _)| p == path) {
            paths.push(path);
        } else if object(&format!(":0:{path}")).map_err(cannot)?.is_none() {
            paths.push(path);
            gone.insert(path);
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    let mut sizes = mark_sizes(&paths).map_err(cannot)?;
    let mut conflicts: Vec<Conflict> = Vec::new();
    for path in paths {
        let stages = &recorded[path];
        let in_head = blob_at_head(path).map_err(cannot)?;
        let mut sides: [Option<Vec<u8>>; 4] = Default::default();
        for (i, oid) in [
            in_head.as_ref(),
            stages.get("1"),
            stages.get("2"),
            stages.get("3"),
        ]
        .into_iter()
        .enumerate()
        {
            sides[i] = oid.map(|oid| blob(oid)).transpose()?;
        }
        conflicts.push(Conflict {
            path: path.to_string(),
            sizes: sizes
                .remove(path)
                .ok_or_else(|| cannot(format!("git check-attr did not name {path}")))?,
            nested: stages.len() == 1,
            sides,
        });
    }
    let mut held = Vec::new();
    for (path, oid) in staged {
        let here = conflicts.iter().find(|c| c.path == *path);
        if here.is_none() && gone.is_empty() {
            continue;
        }
        let new = blob(oid)?;
        let line = match here {
            Some(conflict) => conflict.first_mark_left(&new),
            None => conflicts
                .iter()
                .filter(|c| gone.contains(c.path.as_str()))
                .filter_map(|c| c.first_mark_left(&new).filter(|_| c.moved_to(&new)))
                .min(),
        };
        if let Some(line) = line {
            held.push(format!("{path}, line {line}"));
        }
    }
    if held.is_empty() {
        return Ok(());
    }
    Err(Refusal::new(
        MARKS_LINE,
        held[0].clone(),
        format!(
            "a file that was in conflict still holds git's conflict marks ({}), and a later commit \
             does not take them out of the history: write each file named here whole with the \
             Write tool (a Codex worker: with apply_patch), see that the write was accepted, then \
             git add it and commit again. Only where that conflict was resolved and committed \
             before, and these marks are meant to be there, make git forget it first: git \
             update-index --clear-resolve-undo",
            held.join("; ")
        ),
    ))
}

/// `pre-merge-commit`'s first call: record `HEAD` and the index's tree, which is the automatic
/// merge's tree (git wrote it before this hook), for `commit-msg`.
fn record_merge() -> Result<(), Refusal> {
    let cannot = |why: String| Refusal::new(PRIVATE_LINE, "the merge's record", why);
    let head = head_commit().ok_or_else(|| cannot("the merge has no HEAD".into()))?;
    let tree = git(&["write-tree"]).map_err(cannot)?;
    let tree = String::from_utf8_lossy(&tree).trim().to_string();
    let path = record_path().map_err(cannot)?;
    let tmp = path.with_file_name(format!("{MERGE_RECORD}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{head} {tree}\n"))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            cannot(format!("cannot write the merge's record: {e}"))
        })
}

/// `commit-msg` in an automatic merge: the recorded tree against `HEAD` and each `MERGE_HEAD`.
/// With no merge in progress, or no record (a merge concluded by `git commit`, which
/// `pre-commit` checked), nothing.
fn private_merge(list: &[Known]) -> Result<(), Refusal> {
    let cannot = |why: String| Refusal::new(PRIVATE_LINE, "the merge's record", why);
    let heads = merge_heads().map_err(cannot)?;
    if heads.is_empty() {
        return Ok(());
    }
    let path = record_path().map_err(cannot)?;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(cannot(format!("cannot read the merge's record: {e}"))),
    };
    remove_record(&path).map_err(cannot)?;
    let head = head_commit().unwrap_or_default();
    let tree = match text.split_whitespace().collect::<Vec<_>>()[..] {
        [h, t] if h == head => t.to_string(),
        _ => {
            return Err(cannot(
                "the merge's tree cannot be told: its record names another HEAD or is not a record"
                    .into(),
            ));
        }
    };
    let mut raws = Vec::new();
    for p in std::iter::once(&head).chain(heads.iter()) {
        raws.push(
            git(&[
                "diff-tree",
                "-r",
                "--raw",
                "-z",
                "--no-renames",
                "--no-abbrev",
                p,
                &tree,
            ])
            .map_err(cannot)?,
        );
    }
    match added(&raws, list).map_err(cannot)? {
        None => Ok(()),
        Some((kind, path, line)) => Err(adds_refusal(kind, &path, line, true)),
    }
}

fn check(name: &str, args: &[String], list: &[Known]) -> Result<(), Refusal> {
    let found = if name == "commit-msg" || name == "applypatch-msg" {
        let cannot = |why: String| Refusal::new(LINE, "the commit message file", why);
        let file = args
            .first()
            .ok_or_else(|| cannot("git named no message file".into()))?;
        let text = std::fs::read(file).map_err(|e| cannot(format!("cannot read {file}: {e}")))?;
        match find(&text) {
            Some((shape, line)) => Some(("the commit message".to_string(), shape, line)),
            None => {
                // Issue 2052: a known private string in the message, then an automatic merge's
                // tree.
                if let Some((kind, n)) = private_strings::first(&text, list) {
                    let words = kind.words();
                    return Err(Refusal::new(
                        PRIVATE_LINE,
                        format!("the commit message, line {n}, {words}"),
                        format!("the commit message holds {words} (line {n}); {PRIVATE_ASK}"),
                    ));
                }
                if name == "commit-msg" {
                    if !list.is_empty() {
                        private_merge(list)?;
                    }
                    // A clean message of a commit: the test commit's check (Issue 322).
                    super::test_commit::design_wait(file, &text)?;
                    super::test_commit::check(file, &text)?;
                } else {
                    // Issue 2463: `git am` runs no `commit-msg`; its commit waits for the design
                    // too.
                    super::test_commit::design_wait(file, &text)?;
                }
                None
            }
        }
    } else {
        let cannot = |why: String| Refusal::new(LINE, "the staged files", why);
        if name == "pre-commit" {
            // A record left by an unfinished merge is never read for a later commit.
            remove_record(&record_path().map_err(cannot)?).map_err(cannot)?;
        }
        let mut found = None;
        let staged = staged().map_err(cannot)?;
        for (path, oid) in &staged {
            let bytes = git(&["cat-file", "blob", oid]).map_err(cannot)?;
            if let Some((shape, line)) = find(&bytes) {
                found = Some((path.clone(), shape, line));
                break;
            }
        }
        if found.is_none() {
            if name == "pre-merge-commit" {
                if std::env::var(PASS_ENV).as_deref() == Ok("first") {
                    record_merge()?;
                }
            } else {
                if !list.is_empty() {
                    private_staged(list)?;
                }
                conflict_marks(&staged)?;
            }
        }
        found
    };
    match found {
        None => Ok(()),
        // The file, the line and the shape; never the matched text, which may be a secret.
        Some((what, shape, line)) => Err(Refusal::new(
            LINE,
            format!("{what}, line {line}, {shape}"),
            format!(
                "{what} holds a line shaped like {shape} (line {line}); a secret must not enter the git history. \
                 Take it out, or build test data at run time; a person commits a false positive themselves"
            ),
        )),
    }
}

/// Run the git hook `name` with git's arguments.
pub fn main(name: &str, args: &[String]) -> ExitCode {
    // Issue 2052: the list first; its errors name no path.
    let done = known_list().and_then(|list| {
        check(name, args, &list).map_err(|mut r| {
            // No refusal shows a known value: paths, git's words and file names are redacted.
            r.matched = private_strings::redact(&r.matched, &list);
            r.reason = private_strings::redact(&r.reason, &list);
            r.key = r.key.map(|k| private_strings::redact(&k, &list));
            r
        })
    });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(refusal) => {
            eprintln!("{}", refusal.message(name));
            ExitCode::from(1)
        }
    }
}

/// The git hook that refuses git's flag that skips the hooks (Issue 300, line L-K3). git runs it
/// even with that flag, so it sees what `pre-commit` and `commit-msg` would not.
pub const FLAG_HOOK: &str = "prepare-commit-msg";

/// The line the flag check holds.
const FLAG_LINE: crate::lines::Id = crate::lines::L_K3;

/// git commit's short options that take a value (required `m F C c t`, stuck-optional `S u`):
/// what follows one of them in a bundle is its value.
const VALUE_SHORT: &[char] = &['m', 'F', 'C', 'c', 't', 'S', 'u'];

/// The element of `argv` (the argv of the git that runs the hook) that asks git commit to skip
/// the hooks, if any. The commit's options are the elements after the first one equal to
/// `commit` (after argv[0] when its basename is `git-commit`), read to the end: a `--` is not a
/// stop, so `-m -- -n` is read too. Refused: a prefix of `--no-verify` at least as long as
/// `--no-ver` (up to `=`), and a single-dash bundle whose letters hold `n` before the first
/// short option that takes a value. Conservative: a separate value that looks like the flag
/// (`-m -n`) is refused too; with no `commit` element (merge, rebase, cherry-pick), nothing is.
pub fn skipping_flag(argv: &[String]) -> Option<String> {
    let dashed = argv
        .first()
        .and_then(|a| Path::new(a).file_name())
        .is_some_and(|n| n == "git-commit");
    let start = if dashed {
        1
    } else {
        argv.iter().skip(1).position(|a| a == "commit")? + 2
    };
    argv.iter().skip(start).find(|a| is_skip(a)).cloned()
}

fn is_skip(arg: &str) -> bool {
    if let Some(long) = arg.strip_prefix("--") {
        let name = long.split('=').next().unwrap_or_default();
        return name.len() >= "no-ver".len() && "no-verify".starts_with(name);
    }
    let Some(bundle) = arg.strip_prefix('-') else {
        return false;
    };
    for c in bundle.chars() {
        if c == 'n' {
            return true;
        }
        if VALUE_SHORT.contains(&c) || !c.is_ascii_alphabetic() {
            return false;
        }
    }
    false
}

/// The argv of process `pid`, as exec received it; an error when it cannot be read or shows no
/// word.
fn argv_of(pid: &str) -> Result<Vec<String>, String> {
    let id: u32 = pid
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| pid.parse().ok())
        .flatten()
        .ok_or_else(|| format!("{pid:?} is not the id of the git that runs the hook"))?;
    let raw = process::cmdline(id)
        .map_err(|e| format!("cannot read the argv of git (process {pid}): {e}"))?;
    let argv: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    if argv.is_empty() {
        return Err(format!(
            "cannot read the argv of git (process {pid}): the system shows no argument of it"
        ));
    }
    Ok(argv)
}

fn check_flag(args: &[String]) -> Result<(), Refusal> {
    if !process::SHOWS_ARGV {
        // Here the Bash hook `deny-no-verify-code-run` reads the flag in the text.
        return Ok(());
    }
    let pid = args.first().map(String::as_str).unwrap_or_default();
    let argv = argv_of(pid).map_err(|why| Refusal::new(FLAG_LINE, "the argv of git", why))?;
    if let Some(arg) = skipping_flag(&argv) {
        return Err(Refusal::new(
            FLAG_LINE,
            arg.clone(),
            format!(
                "git commit {arg} skips the repository's hooks (the secret scanner among them); run it without the flag. \
                 If these letters are part of the message, pass it as -m \"<text>\" or put it in a file and pass -F <file>. \
                 A rebase continued after a stop makes git commit the step with this flag, so it is refused too: \
                 abort it (git rebase --abort) and bring the branch up to date with git merge"
            ),
        ));
    }
    Ok(())
}

/// Run `FLAG_HOOK` with the id of the git that runs it, then git's arguments.
pub fn flag_main(args: &[String]) -> ExitCode {
    match check_flag(args).and_then(|()| design_wait_before(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(refusal) => {
            eprintln!("{}", refusal.message(FLAG_HOOK));
            ExitCode::from(1)
        }
    }
}

/// Issue 2463 (line L-K13): the design-wait check of `test_commit::design_wait` in `FLAG_HOOK`,
/// whose arguments after the git's id are git's (the message file first). git runs
/// `prepare-commit-msg` for the commits of cherry-pick, revert and a rebase's picks, which run no
/// `commit-msg`, so none of them is made while the design waits either. Its refusal is redacted
/// as the scanner's are.
fn design_wait_before(args: &[String]) -> Result<(), Refusal> {
    let list = known_list()?;
    let checked = (|| {
        let file = args.get(1).ok_or_else(|| {
            Refusal::new(
                crate::lines::L_K13,
                "the commit message file",
                "git named no message file".to_string(),
            )
        })?;
        let text = std::fs::read(file).map_err(|e| {
            Refusal::new(
                crate::lines::L_K13,
                "the commit message file",
                format!("cannot read {file}: {e}"),
            )
        })?;
        super::test_commit::design_wait(file, &text)
    })();
    checked.map_err(|mut r| {
        r.matched = private_strings::redact(&r.matched, &list);
        r.reason = private_strings::redact(&r.reason, &list);
        r.key = r.key.map(|k| private_strings::redact(&k, &list));
        r
    })
}

/// The shell text of a refusal by the script of hook `name`, as `Refusal::message` writes it;
/// `reason` and `matched` may hold shell expansions (inside double quotes).
fn script_refusal(name: &str, reason: &str, matched: &str) -> String {
    let statement = crate::lines::statement(LINE);
    format!(
        "echo \"makiba: refused by hook {name} (line {LINE}: {statement}): {reason}. Matched: \\\"{matched}\\\"\" >&2"
    )
}

/// Shell single quotes around `s`.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The hook names whose scripts only forward to the project's own hook (Issue 236): every name
/// git runs by name except the scanner's, `FLAG_HOOK`, `push-to-checkout` and `proc-receive`
/// (whose mere presence changes what git does) and `fsmonitor-watchman` (not run by name).
pub const FORWARDED: [&str; 18] = [
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "post-rewrite",
    "post-applypatch",
    "pre-push",
    "pre-auto-gc",
    "reference-transaction",
    "post-index-change",
    "sendemail-validate",
    "pre-receive",
    "update",
    "post-receive",
    "post-update",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
];

/// The run's configuration key naming the project's own hooks folder (Issue 236).
pub const PROJECT_KEY: &str = "makiba.projectHooksPath";

/// The run's configuration key naming its project (Issue 2084), which makibad writes before the
/// worker exists: the list of known private strings is read without that project's own name.
pub const RUN_PROJECT_KEY: &str = "makiba.project";

/// The shell lines that run the project's hook `name` from the folder `PROJECT_KEY` names, if
/// there is one, as the last step when `last` (its status is the script's).
fn forward(name: &str, last: bool) -> String {
    let run = if last { "exec " } else { "" };
    let then = if last { "" } else { " || exit $?" };
    let refused = script_refusal(
        name,
        &format!("{PROJECT_KEY} names the secret scanner's own folder $d"),
        &format!("{PROJECT_KEY}=$d"),
    );
    format!(
        "d=$(git config --get {PROJECT_KEY}) || exit 0\n\
         [ -x \"$d/{name}\" ] || exit 0\n\
         if [ \"$d/{name}\" -ef \"$0\" ]; then\n\
         \x20 {refused}\n\
         \x20 exit 1\n\
         fi\n\
         {run}\"$d/{name}\" \"$@\"{then}\n"
    )
}

/// Write the scripts of `NAMES`, `FLAG_HOOK` and `FORWARDED` into `dir`, each running `makiba`
/// (an absolute path) and refusing with the path when it is missing or cannot run. A scanner
/// script scans, runs the project's hook of its name (Issue 236) and scans again, for what that
/// hook staged or wrote; the `FLAG_HOOK` script passes makiba its parent's id (`$PPID`, the git
/// that runs the hook, since git starts a hook itself) and then runs the project's hook; a
/// forwarding script runs the project's hook only. What `prepare-commit-msg` or
/// `commit-msg` stages is not in that commit (git writes its tree before them): it stays staged,
/// and the next commit's `pre-commit` scan reads it. A script already as wanted is left as it is.
pub fn install(dir: &Path, makiba: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    let m = quoted(&makiba.to_string_lossy());
    let head = |name: &str| {
        let refused = script_refusal(
            name,
            "the secret scanner $m is missing or cannot run; install makiba at that path again, or restart makibad from the installed binary and prepare a worktree, which rewrites this hook",
            "$m",
        );
        format!(
            "#!/bin/sh\n\
             # Written by makibad (Issues 136, 236): the secret scanner of a code run, then the project's own hook. Preparing a worktree rewrites it.\n\
             m={m}\n\
             if [ ! -x \"$m\" ]; then\n\
             \x20 {refused}\n\
             \x20 exit 1\n\
             fi\n"
        )
    };
    let scripts = NAMES
        .iter()
        .map(|name| {
            // Issue 2052: the first call, before the project's hook, says so (`PASS_ENV`).
            let script = format!(
                "{}{PASS_ENV}=first \"$m\" hook {name} \"$@\" || exit $?\n{}exec \"$m\" hook {name} \"$@\"\n",
                head(name),
                forward(name, false)
            );
            (name, script)
        })
        .chain(std::iter::once((
            &FLAG_HOOK,
            format!(
                "{}\"$m\" hook {FLAG_HOOK} \"$PPID\" \"$@\" || exit $?\n{}",
                head(FLAG_HOOK),
                forward(FLAG_HOOK, true)
            ),
        )))
        .chain(FORWARDED.iter().map(|name| {
            let script = format!(
                "#!/bin/sh\n# Written by makibad (Issue 236): the project's own hook. Preparing a worktree rewrites it.\n{}",
                forward(name, true)
            );
            (name, script)
        }));
    for (name, script) in scripts {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(&script) {
            std::fs::write(&path, &script)?;
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn the_flag_is_read_from_git_commits_arguments_only() {
        let refused = |w: &[&str]| skipping_flag(&argv(w));
        let g = ["git", "-C", "/w", "-c", "user.name=t"];
        let with = |rest: &[&'static str]| [&g[..], rest].concat();
        for (rest, arg) in [
            (&["commit", "-n", "-m", "x"][..], "-n"),
            (&["commit", "--no-verify"], "--no-verify"),
            (&["commit", "--no-ver"], "--no-ver"),
            (&["commit", "--no-verify=1"], "--no-verify=1"),
            (&["commit", "-anm", "x"], "-anm"),
            (&["commit", "-qn"], "-qn"),
            (&["commit", "-m", "--", "-n"], "-n"),
            (&["commit", "-m", "-n"], "-n"),
        ] {
            assert_eq!(refused(&with(rest)).as_deref(), Some(arg), "{rest:?}");
        }
        assert_eq!(
            refused(&["/usr/lib/git-core/git-commit", "-n"]).as_deref(),
            Some("-n")
        );
        for rest in [
            &["commit", "-m", "bash -n; never --no-verify"][..],
            &["commit", "-uno", "-m", "x"],
            &["commit", "-Cmain"],
            &["commit", "-Fnotes.txt"],
            &["commit", "-mrun"],
            &["commit", "--no-verbose", "-m", "x"],
            &["commit", "--no-ve"],
            &["merge", "-n", "x"],
            &["rebase", "--continue"],
        ] {
            assert_eq!(refused(&with(rest)), None, "{rest:?}");
        }
    }

    #[test]
    fn each_shape_is_found_on_its_line_and_plain_text_is_not() {
        let aws = format!("{}{}", "AKIA", "Z".repeat(16));
        assert_eq!(
            find(format!("a\nb {aws}\n").as_bytes()),
            Some((SHAPES[0].0, 2))
        );
        assert_eq!(find(b"AKIA lowercase akia0123456789abcdef"), None);
        // Line counting goes through NUL bytes, as in a file git calls binary.
        assert_eq!(
            find(format!("\0\n\0{aws}").as_bytes()).map(|f| f.1),
            Some(2)
        );
        // The patterns as written here are not tokens themselves.
        for (_, p) in SHAPES {
            assert_eq!(find(p.as_bytes()), None, "{p}");
        }
    }
}
