//! The acceptance gate behind the door verb `gate` (Issue 47), ported from claude-org-ja's
//! `tools/acceptance_gate.py` and the deciding half of `tools/acceptance_merge_hook.py`.
//!
//! It runs no test. It judges from git and from the CI records of the PR's own repository, so a
//! project of any language can use it. A PR passes only when all hold:
//!
//! (a) the protected tree entries at head equal those at the commit that added the acceptance test
//!     (the manifest commit M), and M is the PR's first own commit (its parent is in the base and
//!     every other commit of `base..head` comes after it). Merging the base after M keeps this, and
//!     a protected path M left alone that head holds as the base does counts as a change from the
//!     base, not from the PR. M may change only what `scripts/acceptance-check.sh` lets a test
//!     commit change (its declared paths and test helpers: one rule, run from the built-in copy of
//!     that script, Issue 361), and every path M changes is protected;
//! (b) either the base names one check in `.github/acceptance-check` or `.makiba/acceptance-check`
//!     (Issue 2330: one name; `repo_check`), `.github/workflows/` at head
//!     equals the base, and every run of that check at head succeeded; or before the fix the test
//!     failed: a failed `ci_completed` at M is recorded, the same CI job (app, check name, workflow)
//!     concluded `failure` at M and `success` at head, and the runs of M and of head were made
//!     against one and the same base.
//!
//! Before it, the PR's head must be the head asked for and the latest `ci_completed` of the PR must
//! be `passed` at that head. A PR without a manifest is `no_manifest`; the merge approval mode
//! decides it (`human` lets it through, `acceptance` only when the change is docs-only, or, Issue
//! 1103, test-only (`test_only`) or refactor-only: a `Refactor-Only` trailer (`refactor_values`)
//! that the passed diff review of the head was asked to check, and no change under `.github/` or,
//! Issue 2330, `.makiba/`).
//!
//! What it does not prove: that the declared test itself ran in CI. A change outside the protected
//! paths can drop it from discovery. And it is not the bound: GitHub's branch protection is.
//!
//! Edited tests (Issue 282): a test that was there before the test commit, is not declared and
//! differs at head is reported (`edited_tests`), as is (Issue 1622) one a merge base holds and the
//! pull request changed or deleted, and so (Issue 1233) is a declared test that was
//! there before the test commit and that the test commit itself changed; under `acceptance` such
//! a pull request is refused,
//! under `human` the person is asked. Issue 694: a Rust source file outside a folder `tests` is
//! an edited test, named by its path, when the pull request's own diff removes or rewrites a line
//! inside a test item of the file at the merge base (Issue 928: a `#[cfg(test)]` module or item,
//! or an item under `#[test]`; Issue 965: or under an attribute whose path ends in `test`, such as
//! `#[tokio::test]`, or a `cfg` or `cfg_attr` whose condition holds `test` outside `not(..)`);
//! production lines alone, and added lines alone, are not. Issue 2259: a test kept where its own
//! language keeps it (`*_test.go`, `*.test.ts` and the like, a folder `__tests__`, `test_*.py`:
//! `is_test`) is a test as a whole file, wherever it lies; Issue 2278: so is a source file under
//! the top-level folder `test`, and a `*_spec.rb` under a folder `spec`. Not seen: a test module
//! in a file of its own, an inner `#![cfg(test)]`, and a test of another language whose name or
//! place `is_test` does not read.
//!
//! Test helpers (Issue 513, docs/design/helper-fix.md option D): no rule tells a helper repaired
//! from a helper weakened, so two lists ask the person's key under either mode, each path with
//! the object ids it was judged from: `helpers_changed` (a helper the test commit left alone,
//! changed, added or deleted after it; Issue 1674: or put back over the base's newer content, or
//! added by the base and deleted) and `merged_tests` (a declared path head holds as git's
//! clean merge of the test commit and the base: no condition (a) refusal). A third,
//! `base_helpers` (a helper the base changed after the test commit's parent), is shown and asks
//! nothing (Issue 1499: what the base changed has landed); the line gives how many changed
//! (Issues 1445, 1510). A helper is no edited test; test infrastructure stays under condition (a).
//!
//! Merge order (Issue 331, docs/design/merge-order.md): a pull request whose own changes touch
//! the project's check paths at the base (`landing::CheckPaths`, Issue 2275) may add or tighten a
//! check over its tests; `merge_order` reads, git only,
//! which other open pull requests have a test commit (whose declared tests cannot change), and the
//! door holds it while there are any. Issue 1419: a pull request whose only such path is the
//! acceptance checker is not held (`landing::holds_open_tests`).
//!
//! A merge order the person sets (Issue 338, docs/design/merge-order.md section 6): `merge` action
//! `order` records "A merges only after Issue or pull request B has landed" (`merge_order_set`);
//! `person_orders` reads, from the ledger only, each such order of a pull request and whether its
//! B has landed, and the door refuses A under either mode while one has not.
//!
//! The language check (Issue 339): a pull request whose own changes touch `LANGUAGE_CHECK` (the
//! language check's allowlist, or its checker, which holds its scope) lands only with the
//! person's yes to a question naming each file's mode and object id at head; `language_change`
//! reads them, git only, and the door decides.
//!
//! Pin: the first verdict that saw a manifest records a digest of the declared files and of the
//! other paths the test commit changed (its test helpers); a later
//! verdict for the same PR whose digest differs, or that finds no manifest, is rejected.
//!
//! A head whose acceptance failed by construction (Issue 591, docs/design/acceptance-approval.md
//! 4.4 (1)): `evaluate_failed` reads the failed acceptance job's log (the checker's canonical
//! records at column 0, after the runner's timestamp), checks every record against git by the
//! note's section 5, requires that check to be the one thing that failed at head and `.github/`
//! to be the base's, holds condition (a)'s refusals back for exactly the `changed` paths and
//! judges no condition (b). The door's route to it is build step 4's.

use super::gh::{self, GhError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

pub const TRAILER: &str = "Acceptance-Test";
/// Issue 1794: the trailer key of an approved edit of an existing test that still passes at the
/// test commit. The acceptance check runs it at both ends and never takes it as the proof; for the
/// gate it is a declared path like any other (`find_manifest`), so it stays an edited test.
pub const KEPT_TRAILER: &str = "Acceptance-Kept";
/// Issue 2401: the trailer key of a build or dependency manifest (or lock file) the test commit
/// changes for its test, such as a new test library. The acceptance check's rule 2 judges each
/// value (`test_commit_refusals`); for the gate it is never a declared test (`find_manifest`
/// does not read it), and the landing shows it (`build_declared`).
pub const BUILD_TRAILER: &str = "Acceptance-Build";
const INFRA_NAMES: &[&str] = &[
    "conftest.py",
    "pytest.ini",
    ".pytest.ini",
    "pytest.toml",
    ".pytest.toml",
    "pyproject.toml",
    "setup.cfg",
    "tox.ini",
    "package.json",
];
// ponytail: the carried list; Rust's Cargo.toml / Cargo.lock are not protected (owner to decide).
const INFRA_PREFIXES: &[&str] = &["vitest.config.", "vitest.workspace.", "vite.config."];
const WORKFLOWS: &str = ".github/workflows/";
const REPO_CHECK: &str = ".github/acceptance-check";
/// Issue 2330: the places of the acceptance check's name.
pub const REPO_CHECKS: [&str; 2] = [REPO_CHECK, ".makiba/acceptance-check"];
/// The mode's setting until `config` stores it (spec section 2).
pub const MODE_ENV: &str = "MAKIBA_MERGE_APPROVAL_MODE";

/// A refusal with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject(pub String);

fn reject<T>(why: impl Into<String>) -> Result<T, Reject> {
    Err(Reject(why.into()))
}

/// Why a read of the gate gave no answer (Issue 512): a refusal on what was read, or a read of
/// GitHub that failed (gh's non-zero exit, a timeout, no program, a failed fetch), which says
/// nothing about the pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    Refused(String),
    Unavailable(String),
}

impl From<Reject> for Fault {
    fn from(r: Reject) -> Fault {
        Fault::Refused(r.0)
    }
}

impl From<Fault> for Reject {
    fn from(f: Fault) -> Reject {
        match f {
            Fault::Refused(why) | Fault::Unavailable(why) => Reject(why),
        }
    }
}

/// The most tries of one read of GitHub (Issue 512).
const READ_TRIES: u32 = 3;
/// No new try of a read starts this long after its first began: a timed-out read is not tripled.
const READ_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// The wait between two tries, unless `$MAKIBA_GATE_READ_WAIT_MS` (the test seam) says otherwise.
const READ_WAIT_MS: u64 = 5000;
pub const READ_WAIT_ENV: &str = "MAKIBA_GATE_READ_WAIT_MS";

/// One try of a read: its answer, a fault that no other try changes, or a failed read of GitHub
/// that may answer on another try.
enum Try<T> {
    Done(Result<T, Fault>),
    Again(String),
}

/// A read of GitHub tried up to `READ_TRIES` times, `$MAKIBA_GATE_READ_WAIT_MS` apart, each try
/// starting before `READ_WINDOW` has passed since the first began; a read that still fails is
/// `Fault::Unavailable` with its last message and the number of tries.
fn with_tries<T>(read: impl FnMut() -> Try<T>) -> Result<T, Fault> {
    let wait = std::env::var(READ_WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(READ_WAIT_MS);
    let started = std::time::Instant::now();
    with_tries_in(
        std::time::Duration::from_millis(wait),
        READ_WINDOW,
        || started.elapsed(),
        std::thread::sleep,
        read,
    )
}

/// `with_tries` with its wait, window, clock (the time since the first try began) and sleep: no
/// try is started once `window` has passed, so a wait that would end after it ends the read
/// instead, and the window is read again after the wait (a sleep may last longer than asked: a
/// busy host, a suspended one).
fn with_tries_in<T>(
    wait: std::time::Duration,
    window: std::time::Duration,
    elapsed: impl Fn() -> std::time::Duration,
    sleep: impl Fn(std::time::Duration),
    mut read: impl FnMut() -> Try<T>,
) -> Result<T, Fault> {
    let mut tries = 0;
    loop {
        tries += 1;
        let why = match read() {
            Try::Done(r) => return r,
            Try::Again(why) => why,
        };
        if tries < READ_TRIES && elapsed() + wait < window {
            sleep(wait);
            if elapsed() < window {
                continue;
            }
        }
        let n = if tries == 1 {
            "1 try".to_string()
        } else {
            format!("{tries} tries")
        };
        return Err(Fault::Unavailable(format!("{why} (after {n})")));
    }
}

/// A failed gh call as one line: its message, and the first line of what it wrote on stderr (the
/// error GitHub answered); and whether another try may answer.
fn gh_failure(program: &str, e: GhError) -> (String, bool) {
    match e {
        GhError::Missing => (format!("no program {program}"), false),
        GhError::Cancelled => ("cancelled".into(), false),
        GhError::Failed(f) => {
            let first = f.stderr.lines().map(str::trim).find(|l| !l.is_empty());
            match first {
                Some(l) => (format!("{}: {l}", f.message), true),
                None => (f.message, true),
            }
        }
    }
}

/// One try of a gh read: a failure that another try may change is `Again`, one that it will not
/// (no program, cancelled) is unavailable at once.
fn gh_try(program: &str, args: &[&str], what: &str) -> Try<String> {
    let never = AtomicBool::new(false);
    match gh::run_gh(program, args, &never) {
        Ok(out) => Try::Done(Ok(out)),
        Err(e) => match gh_failure(program, e) {
            (why, true) => Try::Again(format!("{what}: {why}")),
            (why, false) => Try::Done(Err(Fault::Unavailable(format!("{what}: {why}")))),
        },
    }
}

/// The merge approval mode, and a warning for a value that is neither: `human` unless the setting
/// says `acceptance` (as `tools/merge_approval_mode.py`: trimmed, any case, the whole value).
pub fn mode_of(value: Option<&str>) -> (&'static str, Option<String>) {
    let Some(raw) = value else {
        return ("human", None);
    };
    match raw.trim().to_lowercase().as_str() {
        "human" => ("human", None),
        "acceptance" => ("acceptance", None),
        _ => (
            "human",
            Some(format!(
                "merge_approval_mode: invalid value {:?}, using human",
                raw.trim()
            )),
        ),
    }
}

/// The mode now, read from makibad's environment before every answer.
pub fn merge_approval_mode() -> &'static str {
    let value = std::env::var(MODE_ENV).ok();
    let (mode, warning) = mode_of(value.as_deref());
    if let Some(w) = warning {
        eprintln!("makibad: {w}");
    }
    mode
}

/// The setting of one project (Issue 1547).
pub const MODE_KEY: &str = "merge_approval_mode";

/// The mode the person set for `project`; `None` when never set.
pub fn set_mode(c: &rusqlite::Connection, project: &str) -> rusqlite::Result<Option<&'static str>> {
    Ok(super::language::get(c, project, MODE_KEY)?.map(|v| mode_of(Some(&v)).0))
}

/// The mode of `project`: its setting, else the mode of makibad's environment.
pub fn project_mode(
    c: &rusqlite::Connection,
    project: Option<&str>,
) -> rusqlite::Result<&'static str> {
    let set = match project {
        Some(p) => set_mode(c, p)?,
        None => None,
    };
    Ok(set.unwrap_or_else(merge_approval_mode))
}

/// The project of the run of `task`.
pub fn project_of(c: &rusqlite::Connection, task: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    c.query_row(
        "SELECT p.slug FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
        [task],
        |r| r.get(0),
    )
    .optional()
}

// ---- git -----------------------------------------------------------------------------------------

/// No git the gate runs in the clone runs a hook (Issue 236).
const HOOKS_OFF: &str = super::run_repo::HOOKS_OFF;

fn git(repo: &Path, args: &[&str]) -> Result<String, Reject> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", HOOKS_OFF])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return reject(format!(
            "git failed: {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_ok(repo: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", HOOKS_OFF])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn is_infra(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    INFRA_NAMES.contains(&name)
        || INFRA_PREFIXES.iter().any(|p| name.starts_with(p))
        || path.starts_with(WORKFLOWS)
}

fn under(path: &str, p: &str) -> bool {
    path == p || path.starts_with(&format!("{p}/"))
}

fn is_protected(path: &str, manifest: &[String]) -> bool {
    is_infra(path) || manifest.iter().any(|p| under(path, p))
}

pub(super) type Tree = BTreeMap<String, (String, String)>;

/// path -> (mode, object) of every entry of the commit's tree.
pub(super) fn tree(repo: &Path, sha: &str) -> Result<Tree, Reject> {
    let mut out = Tree::new();
    for rec in git(repo, &["ls-tree", "-r", "-z", "--full-tree", sha])?.split('\0') {
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        let f: Vec<&str> = meta.split_whitespace().collect();
        if f.len() == 3 {
            out.insert(path.to_string(), (f[0].to_string(), f[2].to_string()));
        }
    }
    Ok(out)
}

/// The one commit of `base..head` that declares the test, with its paths; `None` when none does.
/// The paths declared `Acceptance-Kept` (Issue 1794) are declared paths too.
pub fn find_manifest(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Option<(String, Vec<String>)>, Reject> {
    let format = format!(
        "--format=%H%x00%(trailers:key={TRAILER},key={KEPT_TRAILER},valueonly,separator=%x1f)%x1e"
    );
    let log = git(repo, &["log", &format, &format!("{base}..{head}")])?;
    let mut found = Vec::new();
    for rec in log.split('\u{1e}') {
        let (sha, values) = rec.trim().split_once('\0').unwrap_or((rec.trim(), ""));
        let paths: Vec<String> = values
            .split('\u{1f}')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
            .collect();
        if !sha.is_empty() && !paths.is_empty() {
            found.push((sha.to_string(), paths));
        }
    }
    if found.len() > 1 {
        let shas: Vec<&str> = found.iter().map(|(s, _)| &s[..12]).collect();
        return reject(format!(
            "more than one commit declares {TRAILER} ({}): the manifest was rewritten",
            shas.join(", ")
        ));
    }
    let Some((sha, paths)) = found.pop() else {
        return Ok(None);
    };
    let mut clean = Vec::new();
    for p in paths {
        let parts: Vec<&str> = p.split('/').collect();
        if p.starts_with('/') || parts.contains(&"..") || p.contains('\\') || p.starts_with('-') {
            return reject(format!("invalid manifest path {p:?}"));
        }
        let norm: Vec<&str> = parts
            .into_iter()
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        clean.push(norm.join("/"));
    }
    Ok(Some((sha, clean)))
}

/// Issue 2401: the `Acceptance-Build` values of the commit `sha`, trimmed and with empty and `.`
/// segments dropped, as the acceptance checker's `declared` reads them. Read only: whether each is
/// valid is the checker's rule 2 (`test_commit_refusals`), which the gate runs before it shows
/// them.
pub fn build_declared(repo: &Path, sha: &str) -> Result<Vec<String>, Reject> {
    let format = format!("--format=%(trailers:key={BUILD_TRAILER},valueonly,separator=%x1f)");
    let values = git(repo, &["log", "-1", "--no-walk", &format, sha])?;
    Ok(values
        .trim_end_matches('\n')
        .split('\u{1f}')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| {
            let parts: Vec<&str> = v
                .split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .collect();
            if parts.is_empty() {
                ".".to_string()
            } else {
                parts.join("/")
            }
        })
        .collect())
}

/// Issue 2401: a commit of `base..head` that declares `Acceptance-Build` and is not the test
/// commit (`find_manifest`'s; any such commit when there is none): its id. A build manifest is
/// declared only in the test commit, beside its `Acceptance-Test`, where the acceptance check's
/// rule 2 judges it; elsewhere neither the push nor the gate would run that rule on it.
pub fn build_outside(repo: &Path, base: &str, head: &str) -> Result<Option<String>, Reject> {
    let format =
        format!("--format=%H%x00%(trailers:key={BUILD_TRAILER},valueonly,separator=%x1f)%x1e");
    let log = git(repo, &["log", &format, &format!("{base}..{head}")])?;
    let test = find_manifest(repo, base, head)?.map(|(m, _)| m);
    for rec in log.split('\u{1e}') {
        let (sha, values) = rec.trim().split_once('\0').unwrap_or((rec.trim(), ""));
        let declares = values.split('\u{1f}').any(|v| !v.trim().is_empty());
        if !sha.is_empty() && declares && test.as_deref() != Some(sha) {
            return Ok(Some(sha.to_string()));
        }
    }
    Ok(None)
}

/// The refusal of `build_outside`'s commit `sha`, said the same by the push and the gate.
pub fn build_outside_words(sha: &str) -> String {
    format!(
        "commit {} declares {BUILD_TRAILER} but is not the test commit: a build manifest is declared only in the test commit, beside its {TRAILER} (Issue 2401)",
        &sha[..sha.len().min(12)]
    )
}

/// A commit of `base..head` with an `Acceptance-Test:` line that git does not read as a trailer of
/// that key (a blank line inside the trailer block, as on pull request 308): its id. Such a
/// branch would declare no test, and CI would print `ACCEPTANCE: none`. A valid trailer does not
/// cover a second such line outside the trailer block: git reads only the valid one, and the
/// manifest would leave the other test unprotected, so more lines than values read name the commit.
pub fn stray_trailer(repo: &Path, base: &str, head: &str) -> Result<Option<String>, Reject> {
    let format =
        format!("--format=%H%x00%(trailers:key={TRAILER},valueonly,separator=%x1f)%x00%B%x1e");
    let log = git(repo, &["log", &format, &format!("{base}..{head}")])?;
    let key = format!("{}:", TRAILER.to_lowercase());
    for rec in log.split('\u{1e}') {
        let mut parts = rec.trim_start().splitn(3, '\0');
        let (Some(sha), Some(read), Some(body)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let lines = body
            .lines()
            .filter(|l| l.trim_start().to_lowercase().starts_with(&key))
            .count();
        let values = read
            .split('\u{1f}')
            .filter(|v| !v.trim().is_empty())
            .count();
        if lines > values {
            return Ok(Some(sha.to_string()));
        }
    }
    Ok(None)
}

/// Issue 307: whether `head` may be pushed or recorded before CI. Refused when a commit of
/// `base..head` has an `Acceptance-Test:` line git does not read as a trailer, and when the branch
/// declares a test in a commit M other than `head` with no failed CI run recorded at M (`failed`;
/// `scope` says where it was looked for). The merge gate takes a test-first proof only from that
/// failed run, and the order cannot be repaired once a later head is at origin.
pub fn before_ci(
    repo: &Path,
    base: &str,
    head: &str,
    failed: &dyn Fn(&str) -> bool,
    scope: &str,
) -> Result<(), Reject> {
    if let Some(sha) = stray_trailer(repo, base, head)? {
        return reject(format!(
            "commit {} has an {TRAILER} line that git does not read as a trailer (a blank line inside the trailer block, such as one before Co-Authored-By, or a line outside the block?), so the branch would not declare every test it names: fix the message before it is pushed (git interpret-trailers --parse shows what git reads). Line L-K9: a merge needs CI on the exact head and the acceptance gate",
            &sha[..sha.len().min(12)]
        ));
    }
    let Some((m, paths)) = find_manifest(repo, base, head)? else {
        return Ok(());
    };
    if m == head || failed(&m) {
        return Ok(());
    }
    reject(format!(
        "the branch declares its acceptance test in commit {} ({TRAILER}: {}), and no failed CI run is recorded at it {scope}: push the test commit alone first (push with head {m}), open or record the pull request at it and let CI fail there; then push the rest. Line L-K9: a merge needs CI on the exact head and the acceptance gate, which takes a test-first proof only from a failed CI run at the test commit",
        &m[..12],
        paths.join(", ")
    ))
}

/// The acceptance checker of makiba's own CI, built in: the one place of the rule of what a test
/// commit may change (Issue 361). The gate runs its `--test-commit` mode, never restates it.
/// Issue 2001: makibad's push runs its `--side` mode where the base holds no copy that knows it.
pub(crate) const CHECKER: &str = include_str!("../../scripts/acceptance-check.sh");

/// The paths the test commit `msha` may not change, by the rule of `scripts/acceptance-check.sh`
/// (docs/acceptance-check.md, rule 2): every path it changes that is neither under a path it
/// declares nor a test helper, sorted. The checker runs in `repo` with git hooks off; the
/// configuration its caller's git sees through `GIT_CONFIG_COUNT` is kept, the hooks-off entry
/// put after it, so the commit hook's checker reads trailers as the hook's git does (Issue 2318).
pub fn test_commit_refusals(repo: &Path, msha: &str) -> Result<Vec<String>, Reject> {
    let (key, value) = HOOKS_OFF.split_once('=').unwrap_or((HOOKS_OFF, ""));
    let inherited = match std::env::var("GIT_CONFIG_COUNT") {
        Err(std::env::VarError::NotPresent) => 0,
        Ok(n) if n.trim().is_empty() => 0,
        Ok(n) => n.trim().parse::<usize>().map_err(|e| {
            Reject(format!(
                "GIT_CONFIG_COUNT {n:?} is not a count ({e}), so the acceptance checker cannot be run with git's configuration"
            ))
        })?,
        Err(e) => return reject(format!("GIT_CONFIG_COUNT cannot be read: {e}")),
    };
    let out = Command::new("bash")
        .args(["-c", CHECKER, "acceptance-check", "--test-commit", msha])
        .current_dir(repo)
        .env("GIT_CONFIG_COUNT", (inherited + 1).to_string())
        .env(format!("GIT_CONFIG_KEY_{inherited}"), key)
        .env(format!("GIT_CONFIG_VALUE_{inherited}"), value)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run bash for the acceptance checker: {e}")))?;
    match out.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => {
            // An empty line is kept: a name made only of newlines prints as one.
            let paths: BTreeSet<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(String::from)
                .collect();
            if paths.is_empty() {
                return reject(format!(
                    "the acceptance checker refused the test commit {} but named no path",
                    &msha[..msha.len().min(12)]
                ));
            }
            Ok(paths.into_iter().collect())
        }
        _ => reject(format!(
            "the acceptance checker could not judge the test commit {}: {}",
            &msha[..msha.len().min(12)],
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Issue 1436: the paths the commits of `base..head` after their test commit change that the
/// acceptance check protects once a test commit is made and calls not approvable (rule 4, by the
/// checker's `--after-test-commit` mode), sorted. A path it calls approvable (a declared test, a
/// path the test commit changed, the checker itself) is not refused here: the person may accept
/// it at the merge (Issue 994). The checker runs in `repo` with git hooks off.
pub fn after_test_commit_refusals(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<String>, Reject> {
    let (key, value) = HOOKS_OFF.split_once('=').unwrap_or((HOOKS_OFF, ""));
    let out = Command::new("bash")
        .args([
            "-c",
            CHECKER,
            "acceptance-check",
            "--after-test-commit",
            base,
            head,
        ])
        .current_dir(repo)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", key)
        .env("GIT_CONFIG_VALUE_0", value)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run bash for the acceptance checker: {e}")))?;
    match out.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut refused = BTreeSet::new();
            let mut named = false;
            for l in stdout.lines() {
                if let Some(p) = l.strip_prefix("not-approvable ") {
                    refused.insert(p.to_string());
                    named = true;
                } else if l.starts_with("approvable ") {
                    named = true;
                }
            }
            if !named {
                return reject(format!(
                    "the acceptance checker refused the commits after the test commit of {} but \
                     named no path",
                    &head[..head.len().min(12)]
                ));
            }
            Ok(refused.into_iter().collect())
        }
        _ => reject(format!(
            "the acceptance checker could not judge the commits of {}: {}",
            &head[..head.len().min(12)],
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Every path the commit changes against its parent.
fn changed_by(repo: &Path, sha: &str) -> Result<BTreeSet<String>, Reject> {
    Ok(git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &format!("{sha}^"),
            sha,
        ],
    )?
    .split('\0')
    .filter(|p| !p.is_empty())
    .map(String::from)
    .collect())
}

/// The trees of every merge base of `base` and `head` (one in the ordinary case).
fn merge_base_trees(repo: &Path, base: &str, head: &str) -> Result<Vec<Tree>, Reject> {
    git(repo, &["merge-base", "--all", base, head])?
        .split_whitespace()
        .map(|b| tree(repo, b))
        .collect()
}

/// Issue 1609: the pull request's own change leaves `path` alone: `at_head`, head's entry of it,
/// is the entry of every merge base (`merge_base_trees`). What lands there is the base's.
fn left_by_pr(bases: &[Tree], path: &str, at_head: Option<&(String, String)>) -> bool {
    !bases.is_empty() && bases.iter().all(|t| t.get(path) == at_head)
}

/// Condition (a)'s exemption: the test commit left `path` as its parent had it (`pm`, `pp`), and
/// head's entry `ph` is the base's: as its tip holds it (`pb`), or untouched by the pull
/// request's own change (`left_by_pr`).
fn base_brought(
    path: &str,
    [pp, pm, ph, pb]: [Option<&(String, String)>; 4],
    bases: &[Tree],
) -> bool {
    pm == pp && (ph == pb || left_by_pr(bases, path, ph))
}

/// Condition (a): the protected entries are those of the manifest commit (the gate's routes call
/// `check_protected_held`; this form is the unit tests').
#[cfg(test)]
fn check_protected(
    repo: &Path,
    msha: &str,
    base: &str,
    head: &str,
    manifest: &[String],
) -> Result<Vec<Change>, Reject> {
    Ok(check_protected_held(
        repo,
        msha,
        base,
        head,
        manifest,
        &BTreeSet::new(),
        &BTreeSet::new(),
    )?
    .0)
}

/// How condition (a)'s refusal of changed protected paths starts.
const PROTECTED_CHANGED: &str = "protected paths changed after the test commit";

/// Condition (a) with its refusals for the paths of `held` held back (Issue 591: the `changed`
/// records of a head whose acceptance failed by construction); every other path as before.
/// Issue 1169: a changed path of `approved` (the paths the person's yes named in `edits_tests`)
/// that is a declared test the test commit held, not infrastructure, and a regular file at head is
/// lifted, and returned second; when any other path is refused, the refusal names them all.
/// Issue 1674: a protected path the test commit left as its parent had it is also changed when
/// head holds that content over the base's newer one, and test setup by name that a merge base
/// holds is read even when neither the test commit nor head holds it.
fn check_protected_held(
    repo: &Path,
    msha: &str,
    base: &str,
    head: &str,
    manifest: &[String],
    held: &BTreeSet<String>,
    approved: &BTreeSet<String>,
) -> Result<(Vec<Change>, Vec<String>), Reject> {
    let short = &msha[..12];
    if git(repo, &["rev-list", "--parents", "-n1", msha])?
        .split_whitespace()
        .count()
        != 2
    {
        return reject(format!(
            "manifest commit {short} must have exactly one parent"
        ));
    }
    let mtree = tree(repo, msha)?;
    for p in manifest {
        if !mtree.keys().any(|q| under(q, p)) {
            return reject(format!("manifest path {p:?} does not exist in {short}"));
        }
    }
    let undeclared = test_commit_refusals(repo, msha)?;
    if !undeclared.is_empty() {
        return reject(format!(
            "manifest commit {short} also changes undeclared paths {undeclared:?}: declare them with {TRAILER} (a build manifest with {BUILD_TRAILER}) or move them to a later commit"
        ));
    }
    // What the test commit changed (its declared paths and test helpers) stays as it left them.
    let touched = changed_by(repo, msha)?;
    let prot = |t: &Tree| -> Tree {
        t.iter()
            .filter(|(p, _)| is_protected(p, manifest) || touched.contains(*p))
            .map(|(p, e)| (p.clone(), e.clone()))
            .collect()
    };
    let pm = prot(&mtree);
    for (p, (mode, _)) in &pm {
        if mode == "120000" || mode == "160000" {
            return reject(format!("protected path {p:?} is a symlink or submodule"));
        }
    }
    let parent = format!("{msha}^");
    let ph = prot(&tree(repo, head)?);
    let (pp, pb) = (tree(repo, &parent)?, tree(repo, base)?);
    let bases = merge_base_trees(repo, base, head)?;
    let setup = bases.iter().flat_map(|t| t.keys()).filter(|p| is_infra(p));
    let keys: BTreeSet<&String> = pm.keys().chain(ph.keys()).chain(setup).collect();
    let changed: Vec<&str> = keys
        .into_iter()
        .filter(|p| {
            let entries = [pp.get(*p), pm.get(*p), ph.get(*p), pb.get(*p)];
            !base_brought(p, entries, &bases)
                && (pm.get(*p) != ph.get(*p) || pm.get(*p) == pp.get(*p))
        })
        .map(String::as_str)
        .collect();
    // Issue 513: a declared or test-commit path that head holds as git's clean merge of the test
    // commit and the base (no conflict on that path) is no change of the pull request's own; it is
    // named for the person (`merged_tests`). Infrastructure the test commit left alone is not.
    let mut merged = Vec::new();
    let changed: Vec<&str> = if changed.is_empty() {
        changed
    } else {
        let (mt, conflicted) = merge_tree(repo, msha, base)?;
        changed
            .into_iter()
            .filter(|p| {
                let own =
                    !is_infra(p) && (touched.contains(*p) || manifest.iter().any(|m| under(p, m)));
                if own && !conflicted.contains(*p) && ph.get(*p) == mt.get(*p) {
                    merged.push(Change {
                        path: p.to_string(),
                        ids: vec![
                            entry_id(pm.get(*p)),
                            entry_id(pb.get(*p)),
                            entry_id(ph.get(*p)),
                        ],
                    });
                    false
                } else {
                    true
                }
            })
            .collect()
    };
    let changed: Vec<&str> = changed.into_iter().filter(|p| !held.contains(*p)).collect();
    let lifted = |p: &str| {
        approved.contains(p)
            && manifest.iter().any(|m| under(p, m))
            && !is_infra(p)
            && pm.contains_key(p)
            && ph
                .get(p)
                .is_some_and(|(mode, _)| mode == "100644" || mode == "100755")
    };
    if changed.iter().any(|p| !lifted(p)) {
        return reject(format!(
            "{PROTECTED_CHANGED} {short}: {changed:?} (rebase so the test commit sits on the new base if the change came from base)"
        ));
    }
    Ok((merged, changed.into_iter().map(String::from).collect()))
}

/// The tree `git merge-tree --write-tree a b` writes, and the paths it left in conflict. A git
/// that fails otherwise is an error.
pub(super) fn merge_tree(
    repo: &Path,
    a: &str,
    b: &str,
) -> Result<(Tree, BTreeSet<String>), Reject> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            HOOKS_OFF,
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            a,
            b,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run git: {e}")))?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return reject(format!("git merge-tree failed for {a} {b}"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split('\0');
    let Some(id) = parts.next().filter(|t| !t.trim().is_empty()) else {
        return reject(format!("git merge-tree wrote no tree for {a} {b}"));
    };
    let conflicted = parts
        .take_while(|p| !p.is_empty())
        .map(String::from)
        .collect();
    Ok((tree(repo, id.trim())?, conflicted))
}

/// M is the PR's first own commit: its parent is in the base, every other commit comes after it.
pub fn check_first(repo: &Path, msha: &str, base: &str, head: &str) -> Result<(), Reject> {
    let parent = git(repo, &["rev-parse", &format!("{msha}^")])?
        .trim()
        .to_string();
    let own: BTreeSet<String> = git(repo, &["rev-list", &format!("{base}..{head}")])?
        .split_whitespace()
        .map(String::from)
        .collect();
    let after: BTreeSet<String> = git(
        repo,
        &["rev-list", "--ancestry-path", &format!("{msha}..{head}")],
    )?
    .split_whitespace()
    .map(String::from)
    .collect();
    let in_base = git_ok(repo, &["merge-base", "--is-ancestor", &parent, base]);
    if !in_base || own.iter().any(|c| !after.contains(c) && c != msha) {
        return reject(format!(
            "the test commit {} must be the first commit of the PR (its parent {} is not in the base, or a commit of the PR does not come after it): put the test commit first; merge only the base, after the test commit",
            &msha[..12],
            &parent[..parent.len().min(12)]
        ));
    }
    Ok(())
}

/// The check named in `.github/acceptance-check` or `.makiba/acceptance-check` (Issue 2330) at
/// base, or `None` when neither place holds the file. Issue 2001: makibad's push judges declared
/// tests locally only where the base names one.
pub fn repo_check(repo: &Path, base: &str) -> Result<Option<String>, Reject> {
    Ok(repo_check_from(repo, base)?.map(|(name, _)| name))
}

/// `repo_check` with the file that named the check (both, joined by " and ", when both name it).
/// Each place that holds the file must name exactly one check (its lines that are not blank,
/// trimmed); Issue 2330: a file that is there but cannot be read (git fails, not a regular file,
/// not UTF-8) is refused, never read as no check, and two places that name different checks are
/// refused.
pub fn repo_check_from(repo: &Path, base: &str) -> Result<Option<(String, String)>, Reject> {
    repo_check_from_with(repo, base, &super::design_approval::Door::none())
}

/// `repo_check` with the name set at the door (Issue 2394).
pub fn repo_check_with(
    repo: &Path,
    base: &str,
    door: &super::design_approval::Door,
) -> Result<Option<String>, Reject> {
    Ok(repo_check_from_with(repo, base, door)?.map(|(name, _)| name))
}

/// The names an acceptance check list holds: its lines that are not blank, trimmed. A file and
/// the door's value are read alike.
pub fn acceptance_names(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

/// `repo_check_from` with the name set at the door (Issue 2394) as a third place, named
/// `door:acceptance-check`. It reads as a file does: its lines that are not blank, trimmed, must be
/// exactly one (a name may hold spaces or start with `#`); a different name in another place
/// refuses.
pub fn repo_check_from_with(
    repo: &Path,
    base: &str,
    door: &super::design_approval::Door,
) -> Result<Option<(String, String)>, Reject> {
    let git = super::design_approval::git;
    let mut found: Vec<(String, &str)> = Vec::new();
    if let Some(text) = &door.acceptance {
        let place = super::design_approval::door_place(super::design_approval::DOOR_ACCEPTANCE);
        let names = acceptance_names(text);
        if names.len() != 1 {
            return reject(format!(
                "{place} must name exactly one check, found {names:?}"
            ));
        }
        found.push((names[0].to_string(), place));
    }
    for file in REPO_CHECKS {
        let unread = || reject(format!("{file} at base cannot be read"));
        let Some(entry) = git(repo, &["ls-tree", "-z", base, "--", file]) else {
            return unread();
        };
        if entry.is_empty() {
            continue;
        }
        if !entry.starts_with(b"100644 ") && !entry.starts_with(b"100755 ") {
            return unread();
        }
        let Some(text) = git(repo, &["cat-file", "blob", &format!("{base}:{file}")])
            .and_then(|t| String::from_utf8(t).ok())
        else {
            return unread();
        };
        let names = acceptance_names(&text);
        if names.len() != 1 {
            return reject(format!(
                "{file} at base must name exactly one check, found {names:?}"
            ));
        }
        found.push((names[0].to_string(), file));
    }
    match found.as_slice() {
        [] => Ok(None),
        [(name, _), rest @ ..] if rest.iter().all(|(n, _)| n == name) => Ok(Some((
            name.clone(),
            found
                .iter()
                .map(|(_, f)| *f)
                .collect::<Vec<_>>()
                .join(" and "),
        ))),
        _ => reject(format!(
            "{} at base name different checks: {:?}; they must name the same one",
            found
                .iter()
                .map(|(_, f)| *f)
                .collect::<Vec<_>>()
                .join(" and "),
            found.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
        )),
    }
}

/// sha256 of the declared paths and their (mode, blob) in the manifest commit, and of the other
/// paths it changed.
fn manifest_digest(repo: &Path, msha: &str, manifest: &[String]) -> Result<String, Reject> {
    let mtree = tree(repo, msha)?;
    let entries: Vec<Value> = mtree
        .iter()
        .filter(|(p, _)| manifest.iter().any(|m| under(p, m)))
        .map(|(p, (mode, obj))| json!([p, mode, obj]))
        .collect();
    let mut sorted = manifest.to_vec();
    sorted.sort();
    // The other paths the test commit changed (its test helpers, Issue 361) are pinned too, a
    // deleted one as null; a test commit that changes only declared paths keeps its old digest.
    let others: Vec<Value> = changed_by(repo, msha)?
        .into_iter()
        .filter(|p| !manifest.iter().any(|m| under(p, m)))
        .map(|p| match mtree.get(&p) {
            Some((mode, obj)) => json!([p, mode, obj]),
            None => json!([p, null]),
        })
        .collect();
    let text = if others.is_empty() {
        json!([sorted, entries]).to_string()
    } else {
        json!([sorted, entries, others]).to_string()
    };
    Ok(Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// A document: Markdown, or under `docs/`. Issue 2876: this and the path tests below are named so
/// that `test_first` answers a worker by the judgments the gate itself makes.
pub(super) fn is_doc(path: &str) -> bool {
    path.ends_with(".md") || path.starts_with("docs/")
}

/// `docs_only` of the paths of a change.
pub(super) fn only_docs(paths: &[&str]) -> bool {
    !paths.is_empty() && paths.iter().all(|p| is_doc(p))
}

/// `test_only` of the paths of a change.
pub(super) fn only_tests(paths: &[&str]) -> bool {
    let test = |p: &str| is_test(p) && !is_infra(p);
    paths.iter().any(|p| test(p)) && paths.iter().all(|p| test(p) || is_doc(p))
}

/// `lists_only` of the paths of a change.
pub(super) fn only_lists(paths: &[&str]) -> Option<Vec<&'static str>> {
    if !paths
        .iter()
        .all(|p| is_doc(p) || makiba_lists().contains(p))
    {
        return None;
    }
    let changed: Vec<&'static str> = makiba_lists()
        .into_iter()
        .filter(|l| paths.contains(l))
        .collect();
    (!changed.is_empty()).then_some(changed)
}

/// A path that no `Refactor-Only` change may touch (`leaves_github`).
pub(super) fn closed_to_refactor(path: &str) -> bool {
    under(path, ".github") || under(path, ".makiba")
}

/// Every path `base...head` changes is Markdown or under `docs/` (and there is at least one).
pub fn docs_only(repo: &Path, base: &str, head: &str) -> bool {
    // --no-renames: a rename lists its source, so code moved into docs/ is not docs-only.
    // ponytail: git quotes unusual names ("docs/\346..."), which fail the check -> refused.
    // --ignore-submodules=none (Issue 1103): a submodule moved beside a doc is listed even when
    // `.gitmodules` says `ignore = all`, so it is not docs-only.
    match git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-only",
            &format!("{base}...{head}"),
        ],
    ) {
        Ok(out) => only_docs(&out.lines().collect::<Vec<_>>()),
        Err(_) => false,
    }
}

/// The paths of the pull request's own change (from the merge base of `base` and `head`), as
/// `language_change` reads them: renames as both paths, names whole, and every submodule
/// revision change listed whatever a `.gitmodules` `ignore` setting says.
pub fn own_paths(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, Reject> {
    let mb = git(repo, &["merge-base", base, head])?;
    let out = git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-only",
            "-z",
            mb.trim(),
            head,
        ],
    )?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// Issue 1103: the pull request changes only tests. Its own change is not empty, touches at least
/// one test file (`is_test`, Issue 2259: under a folder `tests`, or a test by its language's own
/// name, anywhere) that is not test infrastructure, and every path is such a file, or is
/// Markdown or under `docs/` (the `docs_only` set). Any other path (code, a manifest, `scripts/`,
/// `tools/`, `.github/`, a root `pytest.ini`) is a change that is not test-only. A failed git is
/// not test-only. An existing test it changes or deletes is still an edited test.
pub fn test_only(repo: &Path, base: &str, head: &str) -> bool {
    own_paths(repo, base, head)
        .is_ok_and(|ps| only_tests(&ps.iter().map(String::as_str).collect::<Vec<_>>()))
}

/// The trailer a worker puts on a commit of a change that alters no behaviour (Issue 1103).
pub const REFACTOR: &str = "Refactor-Only";

/// Issue 1103: the `Refactor-Only` values of the own commits of `base..head`: the head's
/// first-parent line the base cannot reach, merges left out, each commit read alone (no walk to
/// its ancestors). `read` runs git with the given arguments where the caller reads (the gate's
/// clone, or the review's run repository), so both select the same commits. `None` when no
/// such commit carries the trailer.
pub fn refactor_values(
    read: &dyn Fn(&[&str]) -> Result<String, String>,
    base: &str,
    head: &str,
) -> Result<Option<String>, String> {
    let not_base = format!("^{base}");
    let list = read(&["rev-list", "--first-parent", "--no-merges", head, &not_base])?;
    let format = format!("--format=%(trailers:key={REFACTOR},valueonly,separator=%x0a)");
    let mut values = Vec::new();
    for sha in list.split_whitespace() {
        let text = read(&["log", "-1", "--no-walk", &format, sha])?;
        values.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string),
        );
    }
    Ok((!values.is_empty()).then(|| values.join("; ")))
}

/// `refactor_values` in the gate's clone; a failed git is not declared.
pub fn refactor_declared(repo: &Path, base: &str, head: &str) -> Option<String> {
    refactor_values(&|a| git(repo, a).map_err(|r| r.0), base, head)
        .ok()
        .flatten()
}

/// The signers file of the acceptance check (docs/acceptance-check.md); it has no `.makiba/` place.
pub const APPROVERS_FILE: &str = ".github/acceptance-approvers";

/// The `without_test` kind of a pull request whose own change is only makiba's lists (Issue 2331).
pub const LISTS_ONLY: &str = "lists_only";

/// Issue 2331: makiba's own lists, at each place makibad reads one from. Only makibad reads them:
/// no CI runs them.
pub fn makiba_lists() -> Vec<&'static str> {
    let mut out = Vec::new();
    out.extend(super::design_approval::TRUST_FILES);
    out.extend(super::design_approval::HOLD_FILES);
    out.extend(super::landing::CHECK_FILES);
    out.extend(super::serial::FOLDERS_FILES);
    out.extend(REPO_CHECKS);
    out.push(APPROVERS_FILE);
    out.extend(super::words_only::WORD_FILES);
    out
}

/// Issue 2331: the lists of `makiba_lists` the pull request's own change touches, in that order,
/// when every path it touches is one of them or is Markdown or under `docs/` (the `docs_only`
/// set), and at least one is a list. `None` otherwise, and when git fails.
pub fn lists_only(repo: &Path, base: &str, head: &str) -> Option<Vec<&'static str>> {
    let paths = own_paths(repo, base, head).ok()?;
    only_lists(&paths.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Issue 1103: the pull request's own change touches nothing under `.github/` (CI runs the pull
/// request's own workflow, so CI cannot show a change there to alter nothing), nor, Issue 2330,
/// under `.makiba/` (makiba's own lists, which only makibad reads: CI cannot show a change of them
/// to alter nothing either). A failed git is a touch.
pub fn leaves_github(repo: &Path, base: &str, head: &str) -> bool {
    own_paths(repo, base, head).is_ok_and(|ps| ps.iter().all(|p| !closed_to_refactor(p)))
}

/// The own changes of `a` and of `b` against `base` are byte-equal (Issue 263): what each adds to
/// the merge base it has with `base`, blob ids and modes included, no text conversion, renames or
/// hidden submodule change. A join commit of the base into `a`, or a rebase, keeps them; a failed
/// git (an id the clone does not hold) is not equal.
pub fn same_changes(repo: &Path, base: &str, a: &str, b: &str) -> bool {
    same_changes_in(repo, base, a, b, &[])
}

/// `same_changes` restricted to `paths` (each taken literally); no path is the whole tree. Issue
/// 663: the branch's own change to each test a `tests` stop named, against each head's merge base
/// with the base, so a change the base brought is not read as the branch's.
pub fn same_changes_in(repo: &Path, base: &str, a: &str, b: &str, paths: &[String]) -> bool {
    let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    let own = |x: &str| -> Option<String> {
        let mb = git(repo, &["merge-base", base, x]).ok()?;
        let mut args = vec![
            "diff",
            "--binary",
            "--no-textconv",
            "--no-ext-diff",
            "--no-renames",
            "--ignore-submodules=none",
            mb.trim(),
            x,
        ];
        if !specs.is_empty() {
            args.push("--");
            args.extend(specs.iter().map(String::as_str));
        }
        git(repo, &args).ok()
    };
    matches!((own(a), own(b)), (Some(x), Some(y)) if x == y)
}

/// Issue 663: the person's yes to a `tests` stop given at `approved` holds for `head` when
/// `approved` is an ancestor of `head` (checked here: `after_review` falls back to `base..head`
/// when it is not), every commit after it that the base does not hold is a clean merge of the
/// base, every test `edited` at `head` is among the approved `tests`, and the branch's own change
/// to each approved test is byte-equal at both heads. The Issue 513 lines are the caller's to
/// compare. A git that fails is "does not hold".
pub fn tests_carry(
    repo: &Path,
    base: &str,
    approved: &str,
    head: &str,
    tests: &[String],
    edited: &[String],
) -> bool {
    if approved == head
        || !git_ok(
            repo,
            &[
                "merge-base",
                "--is-ancestor",
                &format!("{approved}^{{commit}}"),
                head,
            ],
        )
    {
        return false;
    }
    if !matches!(after_review(repo, base, approved, head), Ok((_, not_merges)) if not_merges.is_empty())
    {
        return false;
    }
    edited.iter().all(|p| tests.contains(p))
        && (tests.is_empty() || same_changes_in(repo, base, approved, head, tests))
}

/// `ancestor` is a commit and an ancestor of `head` (or `head` itself) (Issue 857). A git that
/// fails, or a commit the clone lacks, is false.
pub fn descends(repo: &Path, ancestor: &str, head: &str) -> bool {
    git_ok(
        repo,
        &[
            "merge-base",
            "--is-ancestor",
            &format!("{ancestor}^{{commit}}"),
            head,
        ],
    )
}

/// The most merges of the base a signed acceptance approval carries over (Issue 1801), as the
/// checker's `carries` counts them.
pub const CARRY_STEPS: usize = 64;

/// Issue 1801: the person's signed acceptance approval of the failure set `set` at `signed`
/// carries to `head`, as scripts/acceptance-check.sh's `carries` judges it: walking `head`'s first
/// parents down to `signed`, at most `CARRY_STEPS` steps, every commit is a clean merge of the
/// base onto the next (`pushed_base_merge`), and every path of `set` (`changed <p>`, `ignored <p>
/// <n>`) and the checker has the same tree entry (mode, type, object; a folder's tree included)
/// at `signed` and at `head`. A git that fails is "does not carry".
pub fn acceptance_carries(
    repo: &Path,
    base: &str,
    signed: &str,
    head: &str,
    set: &[String],
) -> bool {
    let signed = signed.to_ascii_lowercase();
    if signed == head.to_ascii_lowercase() || !descends(repo, &signed, head) {
        return false;
    }
    let mut c = head.to_ascii_lowercase();
    let mut steps = 0;
    while c != signed {
        steps += 1;
        if steps > CARRY_STEPS {
            return false;
        }
        let Ok(line) = git(repo, &["rev-list", "--parents", "-n", "1", &c]) else {
            return false;
        };
        let ids: Vec<&str> = line.split_whitespace().collect();
        let [_, first, _] = ids[..] else {
            return false;
        };
        let first = first.to_string();
        if !pushed_base_merge(repo, base, &first, &c) {
            return false;
        }
        c = first;
    }
    let entry = |sha: &str, path: &str| -> Option<String> {
        let out = git(repo, &["ls-tree", "--full-tree", sha, "--", path]).ok()?;
        Some(
            out.lines()
                .next()
                .map(|l| l.split('\t').next().unwrap_or_default().to_string())
                .unwrap_or_default(),
        )
    };
    let checker = format!("changed {CHECKER_PATH}");
    set.iter()
        .map(String::as_str)
        .chain([checker.as_str()])
        .all(|r| {
            let path = r.split(' ').nth(1).unwrap_or_default();
            matches!((entry(&signed, path), entry(head, path)), (Some(a), Some(b)) if a == b)
        })
}

/// `head`'s only new commit over `prev` is a clean merge of the base (Issue 358, the fix budget):
/// `head` has two parents, `prev` and a commit of `base`, and its tree is the one git's own merge
/// of those two writes with no conflict (what `update` pushes). A merge that resolved a conflict
/// or carries any other edit is not; a failed git is not.
pub fn pushed_base_merge(repo: &Path, base: &str, prev: &str, head: &str) -> bool {
    let Ok(line) = git(repo, &["rev-list", "--parents", "-n", "1", head]) else {
        return false;
    };
    let ids: Vec<&str> = line.split_whitespace().collect();
    let [_, a, b] = ids[..] else {
        return false;
    };
    let other = match (a == prev, b == prev) {
        (true, false) => b,
        (false, true) => a,
        _ => return false,
    };
    if !git_ok(repo, &["merge-base", "--is-ancestor", other, base]) {
        return false;
    }
    let merged = git(repo, &["merge-tree", "--write-tree", prev, other]);
    let tree = git(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
    match (merged, tree) {
        (Ok(m), Ok(t)) => m.lines().next().map(str::trim) == Some(t.trim()),
        _ => false,
    }
}

/// `head` is a merge commit of the base onto `prev` (Issue 1194, the fix budget): two parents,
/// the first `prev` and the second a commit of `base`, whoever made it and whatever conflict it
/// resolved. A failed git is not.
pub fn merge_of_base_onto(repo: &Path, base: &str, prev: &str, head: &str) -> bool {
    let Ok(line) = git(repo, &["rev-list", "--parents", "-n", "1", head]) else {
        return false;
    };
    let ids: Vec<&str> = line.split_whitespace().collect();
    match ids[..] {
        [_, first, other] if first == prev => {
            git_ok(repo, &["merge-base", "--is-ancestor", other, base])
        }
        _ => false,
    }
}

/// Issue 1759: the person's approval of a landing given at `approved` carries to `head` when
/// `head` descends from `approved`, every commit after `approved` that the base does not hold is
/// a merge commit with a parent in `base`, and the branch's own change to the base is the same
/// patch at both heads: the same files, the same lines removed and added at the same places, with
/// the same context; only the blob ids of git's `index` lines may differ, as a file the base
/// changed elsewhere has a new blob at both ends. A git that fails is "does not carry".
pub fn approval_carries(repo: &Path, base: &str, approved: &str, head: &str) -> bool {
    if approved == head || !descends(repo, approved, head) {
        return false;
    }
    let Ok(list) = git(
        repo,
        &[
            "rev-list",
            "--parents",
            head,
            &format!("^{approved}"),
            &format!("^{base}"),
        ],
    ) else {
        return false;
    };
    let in_base = |p: &str| git_ok(repo, &["merge-base", "--is-ancestor", p, base]);
    let mut merges = 0;
    for line in list.lines() {
        let ids: Vec<&str> = line.split_whitespace().collect();
        let [_, p1, p2] = ids[..] else {
            return false;
        };
        if !in_base(p1) && !in_base(p2) {
            return false;
        }
        merges += 1;
    }
    let own = |x: &str| -> Option<Vec<u8>> {
        let mb = git(repo, &["merge-base", base, x]).ok()?;
        // The patch's bytes as git wrote them, with the context and the joining of hunks named
        // here, not taken from the configuration.
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                HOOKS_OFF,
                "diff",
                "--binary",
                "--no-color",
                "--no-textconv",
                "--no-ext-diff",
                "--no-renames",
                "--ignore-submodules=none",
                "--unified=3",
                "--inter-hunk-context=0",
                mb.trim(),
                x,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        // A header line `index <old>..<new>[ <mode>]` keeps all but its blob ids, so a mode the
        // base changed still differs; a line of the patch's content starts with ' ', '+' or '-',
        // and a line of a binary patch holds no space.
        let mut patch = Vec::with_capacity(out.stdout.len());
        for l in out.stdout.split_inclusive(|b| *b == b'\n') {
            match l.strip_prefix(b"index ") {
                Some(rest) if l.windows(2).any(|w| w == b"..") => {
                    let ids = rest
                        .iter()
                        .position(|b| *b == b' ' || *b == b'\n')
                        .unwrap_or(rest.len());
                    patch.extend_from_slice(b"index");
                    patch.extend_from_slice(&rest[ids..]);
                }
                _ => patch.extend_from_slice(l),
            }
        }
        Some(patch)
    };
    merges > 0 && matches!((own(approved), own(head)), (Some(a), Some(b)) if a == b)
}

/// The commits after the head `read` that a diff review read, up to `head` (Issue 344): `(all,
/// not_merges)`, oldest first. `all` is `read..head` less the commits of the base (which a
/// merge of the base brings), or `base..head` when `read` is not an ancestor of `head` (a rebase,
/// or a head the clone lacks). `not_merges` are those of `all` that
/// are not a clean merge of the base: a commit with two parents, one of them in `base`, whose tree
/// is the one `git merge-tree --write-tree` makes of its parents with no conflict. A git that fails
/// is an error, never "only merges".
pub fn after_review(
    repo: &Path,
    base: &str,
    read: &str,
    head: &str,
) -> Result<(Vec<String>, Vec<String>), Reject> {
    after(repo, base, read, head, false)
}

/// As `after_review`, the reading that carries a passed diff review (Issue 1849): a merge of the
/// base that resolved conflicts counts as a merge too when nothing else is in it: every path that
/// git merged by itself is as `git merge-tree --write-tree` made it, every conflicted path differs
/// from merge-tree's file only inside its conflict markers, and no differing path is under a
/// path the branch declares (`find_manifest`). A person's approval is never carried this way.
pub fn after_review_resolved(
    repo: &Path,
    base: &str,
    read: &str,
    head: &str,
) -> Result<(Vec<String>, Vec<String>), Reject> {
    after(repo, base, read, head, true)
}

fn after(
    repo: &Path,
    base: &str,
    read: &str,
    head: &str,
    resolved: bool,
) -> Result<(Vec<String>, Vec<String>), Reject> {
    let declared = if resolved {
        Some(
            find_manifest(repo, base, head)?
                .map(|(_, paths)| paths)
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let range = if git_ok(
        repo,
        &[
            "merge-base",
            "--is-ancestor",
            &format!("{read}^{{commit}}"),
            head,
        ],
    ) {
        format!("^{read}")
    } else {
        format!("^{base}")
    };
    let mut all = Vec::new();
    let mut not_merges = Vec::new();
    for line in git(
        repo,
        &[
            "rev-list",
            "--reverse",
            "--parents",
            head,
            &range,
            &format!("^{base}"),
        ],
    )?
    .lines()
    {
        let ids: Vec<&str> = line.split_whitespace().collect();
        let Some((c, parents)) = ids.split_first() else {
            continue;
        };
        all.push(c.to_string());
        if !clean_base_merge(repo, base, c, parents, declared.as_deref())? {
            not_merges.push(c.to_string());
        }
    }
    Ok((all, not_merges))
}

/// Commit `c` with `parents` merges the base in and resolves nothing (see `after_review`); with
/// `declared` given, or resolves only its conflicts (see `after_review_resolved`).
fn clean_base_merge(
    repo: &Path,
    base: &str,
    c: &str,
    parents: &[&str],
    declared: Option<&[String]>,
) -> Result<bool, Reject> {
    let [p1, p2] = parents else {
        return Ok(false);
    };
    let in_base = |p: &str| git_ok(repo, &["merge-base", "--is-ancestor", p, base]);
    if !in_base(p1) && !in_base(p2) {
        return Ok(false);
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", HOOKS_OFF, "merge-tree", "--write-tree", p1, p2])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run git: {e}")))?;
    match out.status.code() {
        Some(0) => {}
        // A conflict: the commit resolved one.
        Some(1) => {
            return match declared {
                Some(declared) => resolves_only(repo, p1, p2, c, declared),
                None => Ok(false),
            };
        }
        _ => return reject(format!("git merge-tree failed for {p1} {p2}")),
    }
    let made = String::from_utf8_lossy(&out.stdout);
    let tree = git(repo, &["rev-parse", &format!("{c}^{{tree}}")])?;
    Ok(made.lines().next().map(str::trim) == Some(tree.trim()))
}

/// Issue 1849: the merge `c` of `p1` and `p2`, which git cannot merge by itself, holds nothing but
/// the resolution of their conflicts: (1) every path where `c`'s tree differs from the tree
/// `git merge-tree --write-tree` makes is one merge-tree names in conflict; (2) every path it names
/// in conflict, whether `c` changed it or not, is under no path of `declared`, is a file at both
/// trees with the same mode, held no marker-like line at either parent, holds none at `c`, and
/// keeps merge-tree's version outside its conflict regions (`inside_markers`). A conflict with no
/// markers (a file deleted on one side, a binary, a rename) is not resolved this way.
fn resolves_only(
    repo: &Path,
    p1: &str,
    p2: &str,
    c: &str,
    declared: &[String],
) -> Result<bool, Reject> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            HOOKS_OFF,
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
        ])
        .args([p1, p2])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run git: {e}")))?;
    if out.status.code() != Some(1) {
        return reject(format!("git merge-tree failed for {p1} {p2}"));
    }
    // The tree, then the conflicted names up to an empty field, then the messages.
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split('\0');
    let made = fields.next().unwrap_or_default().trim().to_string();
    let conflicted: Vec<&str> = fields.take_while(|f| !f.is_empty()).collect();
    if made.is_empty() {
        return reject(format!("git merge-tree wrote no tree for {p1} {p2}"));
    }
    let changed = git(
        repo,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            // A submodule set `ignore = all` must not hide its own change.
            "--ignore-submodules=none",
            &made,
            &format!("{c}^{{tree}}"),
        ],
    )?;
    // (1) Every path git merged by itself is as merge-tree wrote it.
    if changed
        .split('\0')
        .any(|p| !p.is_empty() && !conflicted.contains(&p))
    {
        return Ok(false);
    }
    // (2) Every conflicted path, changed by the merge commit or not, is a text conflict inside
    // git's own markers, resolved and kept as merge-tree wrote it outside them.
    let resolved_tree = format!("{c}^{{tree}}");
    for path in &conflicted {
        if declared.iter().any(|d| under(path, d)) {
            return Ok(false);
        }
        let entry = |t: &str| -> Result<Option<(String, String)>, Reject> {
            let line = git(
                repo,
                &["ls-tree", "-z", t, "--", &format!(":(literal){path}")],
            )?;
            let meta = line.split('\t').next().unwrap_or_default();
            let f: Vec<&str> = meta.split_whitespace().collect();
            Ok(match f[..] {
                [mode, "blob", id] => Some((mode.to_string(), id.to_string())),
                _ => None,
            })
        };
        let (Some((m1, b1)), Some((m2, b2))) = (entry(&made)?, entry(&resolved_tree)?) else {
            return Ok(false);
        };
        if m1 != m2 {
            return Ok(false);
        }
        // A marker-like line a parent already held would read as git's own: not this way.
        for p in [p1, p2] {
            if let Some((_, b)) = entry(p)?
                && has_marker_line(&blob(repo, &b)?)
            {
                return Ok(false);
            }
        }
        let resolved = blob(repo, &b2)?;
        if has_marker_line(&resolved) || !inside_markers(&blob(repo, &b1)?, &resolved) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A line that starts as a conflict marker of git's (`<<<<<<<` or `>>>>>>>`).
fn has_marker_line(bytes: &[u8]) -> bool {
    bytes
        .split(|b| *b == b'\n')
        .any(|l| l.starts_with(b"<<<<<<<") || l.starts_with(b">>>>>>>"))
}

/// `resolved` keeps every line of `made` outside its conflict regions (`<<<<<<<` to `>>>>>>>`,
/// markers included), byte for byte and in order, and holds anything in place of each region
/// (Issue 1849). A `made` with no closed region, or with a region left open, is not.
fn inside_markers(made: &[u8], resolved: &[u8]) -> bool {
    // The lines outside the regions: before the first, between two, after the last.
    let mut outside: Vec<Vec<&[u8]>> = vec![Vec::new()];
    let mut open = false;
    for line in made.split_inclusive(|b| *b == b'\n') {
        if !open && line.starts_with(b"<<<<<<<") {
            open = true;
        } else if open && line.starts_with(b">>>>>>>") {
            open = false;
            outside.push(Vec::new());
        } else if !open {
            outside.last_mut().expect("never empty").push(line);
        }
    }
    if open || outside.len() < 2 {
        return false;
    }
    let lines: Vec<&[u8]> = resolved.split_inclusive(|b| *b == b'\n').collect();
    let (first, last) = (&outside[0], &outside[outside.len() - 1]);
    if first.len() + last.len() > lines.len()
        || lines[..first.len()] != first[..]
        || lines[lines.len() - last.len()..] != last[..]
    {
        return false;
    }
    // Each segment between two regions, in order, between the two ends.
    let end = lines.len() - last.len();
    let mut at = first.len();
    for seg in &outside[1..outside.len() - 1] {
        let found = (at..=end.saturating_sub(seg.len()))
            .find(|&i| i + seg.len() <= end && lines[i..i + seg.len()] == seg[..]);
        match found {
            Some(i) => at = i + seg.len(),
            None => return false,
        }
    }
    true
}

/// The bytes of blob `id`.
fn blob(repo: &Path, id: &str) -> Result<Vec<u8>, Reject> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", HOOKS_OFF, "cat-file", "blob", id])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Reject(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return reject(format!("git cat-file failed for {id}"));
    }
    Ok(out.stdout)
}

// ---- GitHub --------------------------------------------------------------------------------------

/// One JSON value per line of `gh api --paginate <path> --jq <jq>`. A failed read is tried again
/// (Issue 512) and, if it still fails, is `Fault::Unavailable`; an answer that is not JSON is
/// `Fault::Refused`.
pub fn gh_lines_read(program: &str, path: &str, jq: &str) -> Result<Vec<Value>, Fault> {
    let what = format!("cannot read {path} from GitHub");
    let args = [
        "api",
        "--paginate",
        path,
        "--jq",
        jq,
        "--hostname",
        "github.com",
    ];
    let out = with_tries(|| gh_try(program, &args, &what))?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| Fault::Refused(format!("{what}: {e}"))))
        .collect()
}

/// `gh_lines_read`, either fault as a `Reject`.
pub fn gh_lines(program: &str, path: &str, jq: &str) -> Result<Vec<Value>, Reject> {
    gh_lines_read(program, path, jq).map_err(Reject::from)
}

/// A check run's (app, check name, workflow).
pub type CheckKey = (i64, String, i64);

/// (check suite, workflow, base SHAs) of the latest `pull_request` run per workflow at `sha`.
#[derive(Default)]
pub struct Ci {
    program: String,
    runs: BTreeMap<String, Vec<(i64, i64, Vec<String>)>>,
    /// A read of GitHub that still failed after its tries (Issue 512): the refusal it caused is
    /// not one on the pull request.
    unavailable: Option<String>,
}

impl Ci {
    pub fn new(program: &str) -> Ci {
        Ci {
            program: program.to_string(),
            ..Default::default()
        }
    }

    /// The message of a read of GitHub that still failed after its tries, if one did.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// `gh_lines_read`, keeping a read that stayed unavailable.
    fn lines(&mut self, path: &str, jq: &str) -> Result<Vec<Value>, Reject> {
        gh_lines_read(&self.program, path, jq).map_err(|f| {
            if let Fault::Unavailable(why) = &f {
                self.unavailable = Some(why.clone());
            }
            Reject::from(f)
        })
    }

    /// The latest run per workflow; a latest run that names no base is dropped, not replaced.
    pub fn pr_runs(
        &mut self,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<(i64, i64, Vec<String>)>, Reject> {
        if let Some(r) = self.runs.get(sha) {
            return Ok(r.clone());
        }
        let mut latest: BTreeMap<i64, Value> = BTreeMap::new();
        for r in self.lines(
            &format!("repos/{repo}/actions/runs?head_sha={sha}&event=pull_request&per_page=100"),
            ".workflow_runs[] | {wf: .workflow_id, suite: .check_suite_id, created: .created_at, bases: [.pull_requests[].base.sha]}",
        )? {
            let wf = r["wf"].as_i64().unwrap_or_default();
            let newer = latest
                .get(&wf)
                .is_none_or(|old| r["created"].as_str() > old["created"].as_str());
            if newer {
                latest.insert(wf, r);
            }
        }
        let out: Vec<(i64, i64, Vec<String>)> = latest
            .into_values()
            .map(|r| {
                let bases = r["bases"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|b| b.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                (
                    r["suite"].as_i64().unwrap_or_default(),
                    r["wf"].as_i64().unwrap_or_default(),
                    bases,
                )
            })
            .filter(|(_, _, b): &(i64, i64, Vec<String>)| !b.is_empty())
            .collect();
        self.runs.insert(sha.to_string(), out.clone());
        Ok(out)
    }

    /// (app, check name, workflow) -> conclusion of the latest completed run at `sha`, among the
    /// checks of the runs `pr_runs` selected.
    pub fn check_runs(
        &mut self,
        repo: &str,
        sha: &str,
    ) -> Result<BTreeMap<(i64, String, i64), String>, Reject> {
        Ok(self
            .check_run_ids(repo, sha)?
            .into_iter()
            .map(|(k, (c, _))| (k, c))
            .collect())
    }

    /// `check_runs` with the id of each latest run (Issue 591: the id is the Actions job's, as
    /// prwatch reads a failed job's log by it, Issue 327).
    pub fn check_run_ids(
        &mut self,
        repo: &str,
        sha: &str,
    ) -> Result<BTreeMap<CheckKey, (String, i64)>, Reject> {
        let workflow: BTreeMap<i64, i64> = self
            .pr_runs(repo, sha)?
            .into_iter()
            .map(|(suite, wf, _)| (suite, wf))
            .collect();
        let mut latest: BTreeMap<(i64, String, i64), (String, String, i64)> = BTreeMap::new();
        // filter=all: the default keeps one run per name, and a push run can hide the PR's.
        for r in self.lines(
            &format!("repos/{repo}/commits/{sha}/check-runs?filter=all&per_page=100"),
            ".check_runs[] | {app: .app.id, name, conclusion, completed_at, suite: .check_suite.id, id}",
        )? {
            let suite = r["suite"].as_i64().unwrap_or(-1);
            let (Some(wf), Some(done)) = (workflow.get(&suite), r["completed_at"].as_str()) else {
                continue;
            };
            let key = (
                r["app"].as_i64().unwrap_or_default(),
                r["name"].as_str().unwrap_or_default().to_string(),
                *wf,
            );
            if latest.get(&key).is_none_or(|(at, _, _)| done > at.as_str()) {
                let c = r["conclusion"].as_str().unwrap_or_default().to_string();
                let id = r["id"].as_i64().unwrap_or(-1);
                latest.insert(key, (done.to_string(), c, id));
            }
        }
        Ok(latest
            .into_iter()
            .map(|(k, (_, c, id))| (k, (c, id)))
            .collect())
    }

    /// The base SHAs the runs `pr_runs` selected were made against.
    pub fn run_bases(&mut self, repo: &str, sha: &str) -> Result<BTreeSet<String>, Reject> {
        Ok(self
            .pr_runs(repo, sha)?
            .into_iter()
            .flat_map(|(_, _, b)| b)
            .collect())
    }

    /// The log of the Actions job `id` (Issue 591), read as prwatch reads a failed job's log
    /// (Issue 327) but whole: a log longer than `LOG_KEEP` is refused, never read in part.
    pub fn job_log(&mut self, repo: &str, id: i64) -> Result<String, Reject> {
        let what = format!("cannot read repos/{repo}/actions/jobs/{id}/logs from GitHub");
        let program = self.program.clone();
        let read = with_tries(|| {
            let never = AtomicBool::new(false);
            match gh::job_log_tail(&program, repo, id, &never, LOG_KEEP) {
                Ok(r) => Try::Done(Ok(r)),
                Err(e) => match gh_failure(&program, e) {
                    (why, true) => Try::Again(format!("{what}: {why}")),
                    (why, false) => Try::Done(Err(Fault::Unavailable(format!("{what}: {why}")))),
                },
            }
        });
        let (raw, cut) = match read {
            Ok(r) => r,
            Err(f) => {
                if let Fault::Unavailable(why) = &f {
                    self.unavailable = Some(why.clone());
                }
                return Err(Reject::from(f));
            }
        };
        if cut {
            return reject(format!(
                "the acceptance job's log {id} is longer than 4 MiB: not read"
            ));
        }
        String::from_utf8(raw)
            .map_err(|_| Reject(format!("the acceptance job's log {id} is not UTF-8")))
    }

    /// Everything CI shows at `head`, as prwatch reads it (Issue 591): every check run and
    /// commit status, and whether a workflow run of it has not finished.
    pub fn head_surface(&mut self, repo: &str, head: &str) -> Result<(Vec<Value>, bool), Reject> {
        let mut all = self.lines(
            &format!("repos/{repo}/commits/{head}/check-runs?per_page=100"),
            ".check_runs[] | {name, status, conclusion, id, app: .app.slug}",
        )?;
        all.extend(self.lines(
            &format!("repos/{repo}/commits/{head}/status?per_page=100"),
            ".statuses[] | {context, state}",
        )?);
        let going = self
            .lines(
                &format!("repos/{repo}/actions/runs?head_sha={head}&per_page=100"),
                ".workflow_runs[] | {status}",
            )?
            .iter()
            .any(|r| super::prwatch::run_unfinished(r["status"].as_str().unwrap_or("")));
        Ok((all, going))
    }

    /// Issue 1539: the workflow file of each workflow run of `sha` (GitHub's `path`; empty when
    /// it names none, which is no file's).
    fn run_paths(&mut self, repo: &str, sha: &str) -> Result<Vec<String>, Reject> {
        Ok(self
            .lines(
                &format!("repos/{repo}/actions/runs?head_sha={sha}&per_page=100"),
                ".workflow_runs[] | {path}",
            )?
            .iter()
            .map(|r| r["path"].as_str().unwrap_or_default().to_string())
            .collect())
    }
}

/// The most of a job's log the gate reads (prwatch's `LOG_KEEP`, Issue 327).
const LOG_KEEP: usize = 4 << 20;

// ---- the verdict ---------------------------------------------------------------------------------

/// What the gate found; `result` is `passed`, `rejected`, `no_manifest`, `unavailable`, `no_ci`
/// (Issue 1530: a repository without CI, `without_ci`) or `no_ci_publish` (Issue 1539: one whose
/// workflows only publish).
#[derive(Debug, Default, Clone)]
pub struct Verdict {
    pub result: String,
    pub reason: String,
    /// Issue 2394: the lists the person set at the door for the pull request's project, read once
    /// by the door that runs the gate; every list the gate reads takes it as a third place.
    pub door: super::design_approval::Door,
    /// Issue 1539: the workflows of a `no_ci_publish` verdict, each as `<path> at <id>`.
    pub publishes: Vec<String>,
    pub base: String,
    pub head: String,
    pub manifest_commit: Option<String>,
    pub paths: Vec<String>,
    pub manifest_digest: Option<String>,
    /// Issue 2401: the build manifests the test commit declares (`build_declared`), filled only
    /// once condition (a) has run the acceptance check's rule 2 on the test commit without a
    /// refusal; the door shows them.
    pub build: Vec<String>,
    /// The tests that were there before the test commit, are not declared and differ at head, and
    /// (Issue 1233) the declared tests that were there before it and that it changed
    /// (`edited_tests`); the door decides what they mean under the mode.
    pub edited_tests: Vec<String>,
    /// Issue 2410: for each of `edited_tests`, the words that say what changed in it
    /// (`edited_test_lines`): `<path>: <what>`.
    pub edited_lines: Vec<(String, String)>,
    /// Issue 513 (docs/design/helper-fix.md, option D): test helpers changed after the test commit
    /// (ids at the test commit and at head), declared paths the base merged in cleanly (ids at the
    /// test commit, the base and head), and helpers the base changed after the test commit's
    /// parent (ids there and at the base). The door asks the person's key for the first two and
    /// shows the third (Issue 1499).
    pub helpers_changed: Vec<Change>,
    pub merged_tests: Vec<Change>,
    pub base_helpers: Vec<Change>,
    /// `git diff --stat` of those asked for (test commit to head), for the pending merge entry's
    /// text.
    pub helper_stats: Vec<String>,
    /// The merge order (Issue 331); the door decides what it means under the mode.
    pub merge_order: MergeOrder,
    /// The language check's files the PR's own changes touch (Issue 339); the door decides.
    pub language_change: Vec<LanguageEntry>,
    /// Issue 591: the failure set of a head whose acceptance check failed by construction
    /// (`evaluate_failed`), each record `changed <path>` or `ignored <path> <n>`, sorted bytewise;
    /// empty on every other path.
    pub acceptance_failures: Vec<String>,
    /// Issue 592: the `acceptance_approved` event and its pending entry a head is judged on
    /// (`evaluate_approved`): the landing on the person's signed approval of
    /// `acceptance_failures`; `None` on every other path.
    pub approved_in: Option<(i64, i64)>,
    /// Issue 2395: the pull request's project is under `repository_mode` `limits`, read with the
    /// gate's rows: a failed head lands on the person's approval that makibad checked itself
    /// (`approval_signed_by`), and the ask that would sign one says so.
    pub limits: bool,
    /// `owner/name` as GitHub spells it in the pull request's url (`github_repo_of`), which the
    /// approval text names; `None` when the url does not name the pull request.
    pub github_repo: Option<String>,
    /// Issue 663: the person's yes to a `tests` stop of an earlier head that holds for this one
    /// (`tests_carry`): the pending entry's id and the head it was given at; `None` otherwise.
    pub tests_carried: Option<(i64, String)>,
    /// Issue 1759: the person's approval of a landing at an earlier head that carries to this one
    /// (`approval_carries`): the approved merge entry's id and the head it was approved at;
    /// `None` otherwise.
    pub merge_carried: Option<(i64, String)>,
    /// Issue 843: the pending entries the person answered yes that name, in `edits_tests`, every
    /// existing test this head edits (design-tests-approval.md); `None` otherwise.
    pub tests_designed: Option<Vec<i64>>,
    /// Issue 1169: the declared tests changed after the test commit that condition (a) did not
    /// refuse, because the person's yes named them in `edits_tests`, and the ids of those entries
    /// (`evaluate_designed`); `None` otherwise.
    pub declared_designed: Option<(Vec<String>, Vec<i64>)>,
    /// Issue 730: the refusal of a head whose CI passed is the owner's lift (`evaluate_approved`):
    /// only the person merges it, in the GitHub web UI. The door records it on the
    /// `acceptance_gate` row, and the belt reads it there instead of the reason text.
    pub owner_lift: bool,
    /// Issue 1447: the refusal is condition (a)'s protected paths changed after the test commit
    /// (`evaluate_designed`); the door asks the person to merge the head by hand.
    pub protected_path: bool,
    /// Issue 2657: the refusal is that a workflow run or a check at head has not finished
    /// (`evaluate_failed`). The door asks nobody about it yet, and makibad asks again. It stays
    /// when the door finds that the ledger changed while the gate ran (`ask_again`): that refusal
    /// too is answered by asking again.
    pub ci_unfinished: bool,
    /// Issue 1103: a `no_manifest` pull request that lands under `acceptance` without a failing
    /// test: `test_only`, or `refactor_only` (declared and checked by the passed diff review of
    /// the head). Set by the door; `None` on every other path.
    pub without_test: Option<&'static str>,
    /// Issue 1535: every edited test and changed helper of this head is an everyday test file
    /// (`everyday_only`), and no declared test is held as a merge of the base's; the door decides
    /// what it means under the project's phase.
    pub everyday: bool,
    /// Issue 1535: the pull request's own change touches the list of safety tests: the file it
    /// changes (Issue 2330: of `design_approval::TRUST_FILES`).
    pub list_changed: Option<&'static str>,
    /// Issue 2900: each file of `design_approval::HOLD_FILES` the pull request's own change
    /// touches, whatever else it changes; the door names each under either mode.
    pub hold_changed: Vec<&'static str>,
    /// Issue 2053: it drops a test `src/lines.rs` names, which takes it off that list.
    pub names_dropped: bool,
    /// Issue 2331: the lists a pull request whose own change is only makiba's lists changes
    /// (`gate::lists_only`), whatever its result; empty for any other. Set by the door, which
    /// names each under `acceptance`.
    pub makiba_lists: Vec<&'static str>,
}

/// A path the gate names for the person's key, with the object ids it was judged from, in the
/// order of its list (`none` for a missing entry).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Change {
    pub path: String,
    pub ids: Vec<String>,
}

fn entry_id(e: Option<&(String, String)>) -> String {
    match e {
        None => "none".into(),
        Some((mode, obj)) if mode == "100644" => obj.clone(),
        Some((mode, obj)) => format!("{obj} (mode {mode})"),
    }
}

/// A support file of the tests: the acceptance checker's `is_test_file && ! is_native` in
/// `scripts/acceptance-check.sh`: under `tests/`, neither `tests/<name>.rs`, `tests/<name>/main.rs`
/// nor (Issue 2273) a file whose name is a language-native test name (`is_native_test_name`, which
/// holds `test_*.py`): `tests/b.test.ts` and `tests/a_test.go` are tests, not support files. A
/// helper (the class of `tests/fixtures/test_classes.tsv`, the checker's `is_helper`) is such a
/// file under `tests/common/` or `tests/fixtures/` (Issue 2293: this was named `is_helper`, which
/// the checker names only those).
pub fn is_support_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    is_test_file(path) && !is_native_test_name(name)
}

/// A file under `tests/` the acceptance checker runs as no test (its `is_test_file`, the same
/// name, Issue 2293): neither `tests/<name>.rs`, `tests/<name>/main.rs` nor a `test_*.py`. A test
/// of another language (`tests/b.test.ts`) is one; so is every helper.
pub fn is_test_file(path: &str) -> bool {
    let Some(r) = path.strip_prefix("tests/") else {
        return false;
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    let py = name.starts_with("test_") && name.ends_with(".py");
    let rs = match r.matches('/').count() {
        0 => r.ends_with(".rs"),
        1 => r.ends_with("/main.rs"),
        _ => false,
    };
    !py && !rs
}

/// A test helper the route of Issue 513 covers: a helper that is not test infrastructure.
fn route_helper(path: &str) -> bool {
    is_support_file(path) && !is_infra(path)
}

/// Issue 513: the helpers the pull request changed after its test commit `msha`
/// (`helpers_changed`) and the test files the base changed after the test commit's parent
/// (`base_helpers`). `base_helpers` counts every file under `tests/` that the checker runs as no
/// test (`is_test_file`): the declared test may load a test of another language
/// (`tests/a.test.js`) as it loads a helper, so Issue 2273, which makes such a file a test and
/// not a helper, leaves it in. Left out: infrastructure and paths the test commit changed; for
/// `helpers_changed` also declared paths, a helper head holds as the base does and (Issue 1609)
/// one the pull request's own change leaves alone (`left_by_pr`). Issue 1674: `helpers_changed`
/// reads the merge bases too, so a helper put back to the test commit's content over the base's
/// newer one, and one the base added that the pull request deleted, are listed; a declared path
/// covers only what the test commit or head holds.
pub fn helper_changes(
    repo: &Path,
    base: &str,
    head: &str,
    msha: &str,
    manifest: &[String],
) -> Result<(Vec<Change>, Vec<Change>), Reject> {
    let touched = changed_by(repo, msha)?;
    let parent = git(repo, &["rev-parse", &format!("{msha}^")])?;
    let (tp, tm, th, tb) = (
        tree(repo, parent.trim())?,
        tree(repo, msha)?,
        tree(repo, head)?,
        tree(repo, base)?,
    );
    let mine = |p: &str| route_helper(p) && !touched.contains(p);
    let bases = merge_base_trees(repo, base, head)?;
    let keys: BTreeSet<&String> = tm
        .keys()
        .chain(th.keys())
        .chain(bases.iter().flat_map(|t| t.keys()))
        .collect();
    let declared = |p: &str| {
        manifest.iter().any(|m| under(p, m)) && (tm.contains_key(p) || th.contains_key(p))
    };
    let changed: Vec<Change> = keys
        .into_iter()
        .filter(|p| mine(p) && !declared(p))
        .filter(|p| th.get(*p) != tb.get(*p))
        .filter(|p| !left_by_pr(&bases, p, th.get(*p)))
        .map(|p| Change {
            path: p.clone(),
            ids: vec![entry_id(tm.get(p)), entry_id(th.get(p))],
        })
        .collect();
    let keys: BTreeSet<&String> = tp.keys().chain(tb.keys()).collect();
    let based: Vec<Change> = keys
        .into_iter()
        .filter(|p| {
            is_test_file(p) && !is_infra(p) && !touched.contains(*p) && tp.get(*p) != tb.get(*p)
        })
        .map(|p| Change {
            path: p.clone(),
            ids: vec![entry_id(tp.get(p)), entry_id(tb.get(p))],
        })
        .collect();
    Ok((changed, based))
}

/// `git diff --stat from to -- paths` under a heading line naming the range; nothing for no path.
pub fn diff_stat(
    repo: &Path,
    from: &str,
    to: &str,
    paths: &[&Change],
) -> Result<Vec<String>, Reject> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["diff", "--no-renames", "--stat=200", from, to, "--"];
    args.extend(paths.iter().map(|c| c.path.as_str()));
    let out = git(repo, &args)?;
    let id = |rev: &str| -> Result<String, Reject> {
        let full = git(repo, &["rev-parse", &format!("{rev}^{{commit}}")])?;
        Ok(full.trim().chars().take(12).collect())
    };
    let mut lines = vec![format!("git diff --stat {}..{}:", id(from)?, id(to)?)];
    lines.extend(out.lines().map(|l| l.trim_end().to_string()));
    Ok(lines)
}

/// Issue 1694: whether the Rust source `text` holds a test item.
pub(super) fn holds_tests(text: &str) -> bool {
    !test_items(text).is_empty()
}

/// The extensions of a JavaScript or TypeScript test named `<stem>.test.<ext>` or
/// `<stem>.spec.<ext>` (Issue 2259).
const NATIVE_TEST_EXTS: &[&str] = &["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts"];

/// The names of a folder that holds tests (Issue 2278): the one list setup proposes for the trust
/// list (`setup::test_folders`) and `is_test` gives a reach to, each name its own: every file
/// under `tests` or `__tests__`, a source file under the top-level `test`, a `*_spec.rb` under
/// `spec`.
pub(crate) const TEST_FOLDERS: &[&str] = &["tests", "test", "spec", "__tests__"];

/// The extensions of a source file that is a test under the top-level folder `test` (Issue
/// 2278): JavaScript and TypeScript (`NATIVE_TEST_EXTS`), Python, Go and Ruby.
const TEST_SOURCE_EXTS: &[&str] = &[
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "py", "go", "rb",
];

/// Whether `path` is a test file: what the gate reports when a pull request edits it without
/// declaring it, what a test-only change touches (`test_only`), and what design approval
/// (`existing_test`, `held_test`) and the review's held mark count as a test. The gate's one rule,
/// checked row by row against `tests/fixtures/test_classes.tsv` by tests/test_classes_2293.rs
/// (Issue 2293; the acceptance checker's `is_test`, the same rule since Issue 2308, by which it
/// takes a declared path for a test, is held to the same table by
/// tests/test_acceptance_classes_2293.py): a file under a folder `tests`, or (Issue
/// 2259) one kept where its language keeps tests, anywhere in the tree: under a folder `__tests__`,
/// or named `*_test.go`,
/// `<stem>.test.<ext>` or `<stem>.spec.<ext>` (`ext` one of `NATIVE_TEST_EXTS`, the name's last
/// `.` part), `test_*.py` or `*_test.py`. Issue 2278: also a source file (`ext` one of
/// `TEST_SOURCE_EXTS`) under the top-level folder `test` (Mocha's place), at any depth below it,
/// and a file named `*_spec.rb` under a folder `spec` anywhere (RSpec's). Anything else under a
/// folder `test` or `spec` is plain: product code in a nested `cmd/test/`, data and config files,
/// a `spec/a.js`. Case is matched exactly. Unit tests in a Rust source file are read by
/// `unit_tests_edited` (Issue 694).
pub fn is_test(path: &str) -> bool {
    if path.starts_with("tests/") || path.contains("/tests/") {
        return true;
    }
    if path.starts_with("__tests__/") || path.contains("/__tests__/") {
        return true;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    // `split` yields at least one part: the file's own name.
    let name = parts.pop().unwrap_or(path);
    let source = name
        .rsplit_once('.')
        .is_some_and(|(_, ext)| TEST_SOURCE_EXTS.contains(&ext));
    if source && parts.first() == Some(&"test") {
        return true;
    }
    if name.ends_with("_spec.rb") && parts.contains(&"spec") {
        return true;
    }
    is_native_test_name(name)
}

/// Whether the file name `name` (no folder) is a language-native test name (Issue 2259): `*_test.go`,
/// `<stem>.test.<ext>` or `<stem>.spec.<ext>` (`ext` one of `NATIVE_TEST_EXTS`, the name's last
/// `.` part), `test_*.py` or `*_test.py`. Case is matched exactly. `is_test` and `is_support_file`
/// read it; `is_native` of `scripts/acceptance-check.sh` holds the same rule (Issue 2273), and both
/// are checked against the `native` column of `tests/fixtures/test_classes.tsv` (Issue 2293).
pub fn is_native_test_name(name: &str) -> bool {
    let js = name.rsplit_once('.').is_some_and(|(stem, ext)| {
        NATIVE_TEST_EXTS.contains(&ext) && (stem.ends_with(".test") || stem.ends_with(".spec"))
    });
    let py = name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py"));
    js || py || name.ends_with("_test.go")
}

/// Issue 694, Issue 928: the pull request's own diff of the Rust source file `path` (from `mb`,
/// the merge base of the base and the head, to `head`) removes or rewrites a line (a `-` line)
/// inside a test item of the file at `mb` (`test_items`). Lines only added (a new unit test) are
/// not, nor is a change to production lines alone, nor a file with no test item at `mb`. A test
/// module kept in a file of its own (`#[cfg(test)] mod tests;` names it, its file is not read) is
/// not seen. A git that fails is an error.
/// Issue 2260: a removed line is let pass when one of the test items holding it is moved
/// unchanged: its key (`test_item_key`) is among `moved` (`moved_test_items`), so head holds it,
/// indentation outside literals aside, in some `.rs` file as often as the merge base does. A line
/// of any other test item still counts. When the file is not UTF-8, no item of it is moved.
/// Issue 2410: the answer is the lines of the merge base's file that count (`None`: none does);
/// an unreadable hunk header is an empty list.
fn unit_tests_edited(
    repo: &Path,
    mb: &str,
    old: &(String, String),
    head: &str,
    path: &str,
    moved: &BTreeSet<ItemKey>,
) -> Result<Option<Vec<usize>>, Reject> {
    let text = git(repo, &["cat-file", "blob", &old.1])?;
    let items = test_items(&text);
    if items.is_empty() {
        return Ok(None);
    }
    // The items read from the strict text only: `git` decodes lossily, and two blobs that differ
    // in a byte that is not UTF-8 must never share a key.
    let strict = blob_text(repo, &old.1).filter(|t| *t == text);
    let unchanged: Vec<(usize, usize)> = items
        .iter()
        .copied()
        .filter(|&(s, e)| {
            strict
                .as_deref()
                .and_then(|t| test_item_key(t, s, e))
                .is_some_and(|k| moved.contains(&k))
        })
        .collect();
    let spec = format!(":(literal){path}");
    let diff = git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--text",
            "--no-color",
            "-U0",
            "--inter-hunk-context=0",
            mb,
            head,
            "--",
            &spec,
        ],
    )?;
    // Walk the hunks: `@@ -start[,count] ...` sets the old file's line; a `-` line removes it, a
    // context line (` `, or empty under `diff.suppressBlankEmpty`) passes it, and a `+` line or a
    // `\ No newline` mark does not move it. The lines before the first hunk are the file's header.
    // An unreadable hunk header counts as a removal there: never let it pass unseen.
    let mut line: Option<usize> = None;
    let mut hits = Vec::new();
    for l in diff.lines() {
        if let Some(h) = l.strip_prefix("@@ -") {
            match h.split([',', ' ']).next().map(str::parse::<usize>) {
                Some(Ok(s)) => line = Some(s),
                _ => return Ok(Some(Vec::new())),
            }
            continue;
        }
        let Some(n) = line.as_mut() else {
            continue;
        };
        if l.starts_with('-') {
            let within = |list: &[(usize, usize)]| list.iter().any(|(s, e)| (*s..=*e).contains(n));
            // Inside a test item, and inside none that is moved unchanged.
            if within(&items) && !within(&unchanged) {
                hits.push(*n);
            }
            *n += 1;
        } else if !l.starts_with('+') && !l.starts_with('\\') {
            *n += 1;
        }
    }
    Ok((!hits.is_empty()).then_some(hits))
}

// ---- what a pull request did to an existing test (Issue 2410) ----------------------------------

/// The lines of a pull request's own diff of one file (`own_diff`): the merge base's lines it
/// removes (or rewrites), head's lines it adds, and whether a hunk header could not be read.
#[derive(Debug, Default)]
struct DiffLines {
    removed: Vec<usize>,
    added: Vec<usize>,
    unreadable: bool,
}

/// Issue 2410: `git diff -U0` of `path` from `mb` to `head`, in the exact form the gate reads
/// (no colour, no external diff or text conversion, no joined hunks, whatever the configuration
/// says), walked hunk by hunk: `@@ -a[,b] +c[,d] @@` sets the old and the new line; a `-` line is
/// a removed one, a `+` line an added one, a `\ No newline` mark neither. Only the lines are
/// counted, never the hunk ranges; a header that cannot be read makes `unreadable`.
fn own_diff(repo: &Path, mb: &str, head: &str, path: &str) -> Result<DiffLines, Reject> {
    let spec = format!(":(literal){path}");
    let diff = git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--text",
            "--no-color",
            "-U0",
            "--inter-hunk-context=0",
            mb,
            head,
            "--",
            &spec,
        ],
    )?;
    let mut out = DiffLines::default();
    let mut at: Option<(usize, usize)> = None;
    let start = |s: &str| s.split([',', ' ']).next().map(str::parse::<usize>);
    for l in diff.lines() {
        if let Some(h) = l.strip_prefix("@@ -") {
            let new = h.split_once(" +").map(|(_, n)| n);
            match (start(h), new.map(start)) {
                (Some(Ok(o)), Some(Some(Ok(n)))) => at = Some((o, n)),
                _ => {
                    out.unreadable = true;
                    return Ok(out);
                }
            }
            continue;
        }
        let Some((o, n)) = at.as_mut() else {
            continue;
        };
        if l.starts_with('-') {
            out.removed.push(*o);
            *o += 1;
        } else if l.starts_with('+') {
            out.added.push(*n);
            *n += 1;
        } else if !l.starts_with('\\') {
            *o += 1;
            *n += 1;
        }
    }
    Ok(out)
}

/// `line 9`, or `lines 9-11, 40` for several: runs of lines joined, at most 20 runs and then how
/// many more.
fn line_runs(lines: &[usize]) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &l in lines {
        match runs.last_mut() {
            Some((_, e)) if *e + 1 == l => *e = l,
            _ => runs.push((l, l)),
        }
    }
    let shown: Vec<String> = runs
        .iter()
        .take(20)
        .map(|&(s, e)| {
            if s == e {
                s.to_string()
            } else {
                format!("{s}-{e}")
            }
        })
        .collect();
    let mut text = shown.join(", ");
    if runs.len() > 20 {
        text.push_str(&format!(" and {} more", runs.len() - 20));
    }
    if lines.len() == 1 {
        format!("line {text}")
    } else {
        format!("lines {text}")
    }
}

/// Issue 2410: what the pull request's own change did to the existing test `path`, read against
/// each merge base `own` (its id and tree) of the base and `head` (`th`, head's tree): `None`
/// when, against every one, it only adds new items (`only_new_items`) to a Rust source file, a
/// regular file of one mode at both ends whose diff (`own_diff`) has no removed line; else the
/// words of the first merge base it is more against.
fn test_file_change(
    repo: &Path,
    own: &[(String, Tree)],
    th: &Tree,
    head: &str,
    path: &str,
) -> Result<Option<String>, Reject> {
    let regular = |e: &(String, String)| e.0 == "100644" || e.0 == "100755";
    if own.is_empty() {
        return Ok(Some(
            "no merge base with the base, so its change is not read as added lines".into(),
        ));
    }
    for (mb, at) in own {
        let (old, new) = match (at.get(path), th.get(path)) {
            (_, None) => return Ok(Some("deleted or moved".into())),
            (None, Some(_)) => {
                return Ok(Some(
                    "not held by a merge base with the base, so its change is not read as added lines"
                        .into(),
                ));
            }
            (Some(o), Some(n)) => (o, n),
        };
        if !regular(old) || !regular(new) || old.0 != new.0 {
            return Ok(Some(
                "no longer a regular file of the same mode (its mode changed)".into(),
            ));
        }
        if old.1 == new.1 {
            continue;
        }
        let d = own_diff(repo, mb, head, path)?;
        if d.unreadable {
            return Ok(Some("its diff could not be read".into()));
        }
        if !d.removed.is_empty() {
            return Ok(Some(format!(
                "{} removed or changed",
                line_runs(&d.removed)
            )));
        }
        let added = line_runs(&d.added);
        if !path.ends_with(".rs") {
            return Ok(Some(format!(
                "only lines added ({added}); a file the gate does not read item by item"
            )));
        }
        let (Some(a), Some(b)) = (blob_text(repo, &old.1), blob_text(repo, &new.1)) else {
            return Ok(Some(format!(
                "only lines added ({added}), but the file is not UTF-8"
            )));
        };
        if let Err(why) = only_new_items(&a, &b) {
            return Ok(Some(format!("only lines added ({added}), but {why}")));
        }
    }
    Ok(None)
}

/// The Rust source `text` parsed by syn as a file, with the text its spans count from: a byte
/// order mark and a shebang line are cut first, as `syn::parse_file` cuts them, so that each
/// span's `byte_range` is a range of the text returned. `None` when it does not parse, or holds a
/// frontmatter block.
fn parse_rust(text: &str) -> Option<(Option<&str>, &str, syn::File)> {
    let mut body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut shebang = None;
    if body.starts_with("#!") && !body[2..].trim_start().starts_with('[') {
        let end = body.find('\n').unwrap_or(body.len());
        shebang = Some(&body[..end]);
        body = &body[end..];
    }
    let file: syn::File = syn::parse_str(body).ok()?;
    file.frontmatter.is_none().then_some((shebang, body, file))
}

/// The source text of `node` in `body` (the text it was parsed from): from its first token,
/// outer attributes and doc comments included, to its last; `""` for a node with no tokens.
fn span_text<'b, T: syn::spanned::Spanned>(body: &'b str, node: &T) -> Option<&'b str> {
    body.get(node.span().byte_range())
}

/// Every identifier among the tokens of `body`, inside macro calls too, without a raw `r#`.
fn identifiers(body: &str) -> BTreeSet<String> {
    use proc_macro2::{TokenStream, TokenTree};
    fn walk(s: TokenStream, out: &mut BTreeSet<String>) {
        for tt in s {
            match tt {
                TokenTree::Ident(i) => {
                    let s = i.to_string();
                    out.insert(s.strip_prefix("r#").unwrap_or(&s).to_string());
                }
                TokenTree::Group(g) => walk(g.stream(), out),
                _ => {}
            }
        }
    }
    let mut out = BTreeSet::new();
    if let Ok(s) = body.parse::<TokenStream>() {
        walk(s, &mut out);
    }
    out
}

/// How an item is named in the gate's words: `fn first`, `mod tests`, `an impl`.
fn item_name(item: &syn::Item) -> String {
    use syn::Item as I;
    match item {
        I::Fn(x) => format!("fn {}", x.sig.ident),
        I::Const(x) => format!("const {}", x.ident),
        I::Static(x) => format!("static {}", x.ident),
        I::Struct(x) => format!("struct {}", x.ident),
        I::Enum(x) => format!("enum {}", x.ident),
        I::Type(x) => format!("type {}", x.ident),
        I::Mod(x) => format!("mod {}", x.ident),
        I::Trait(x) => format!("trait {}", x.ident),
        I::Union(x) => format!("union {}", x.ident),
        I::Impl(_) => "an impl".into(),
        I::Use(_) => "a use".into(),
        I::Macro(_) => "a macro item".into(),
        _ => "an item".into(),
    }
}

/// The words of a new item that may change what the old items' names or methods mean.
const NEW_KIND: &str = "they add a use, impl, trait, extern, union or macro item (or a module kept in another file), which can change what the existing tests' names or methods mean";

/// Issue 2410: `new` holds the items of `old`, each in its place and byte for byte the same (no
/// line added inside one), and adds only items `new_item` lets through; the file's shebang and
/// inner attributes are the same. Else the words of why not.
fn only_new_items(old: &str, new: &str) -> Result<(), String> {
    let (Some((os, ob, of)), Some((ns, nb, nf))) = (parse_rust(old), parse_rust(new)) else {
        return Err("the file does not parse".into());
    };
    let attrs = |b: &str, f: &syn::File| -> Option<Vec<String>> {
        f.attrs
            .iter()
            .map(|a| span_text(b, a).map(String::from))
            .collect()
    };
    let (oa, na) = (attrs(ob, &of), attrs(nb, &nf));
    if os != ns || oa.is_none() || oa != na {
        return Err("they change the file's inner attributes".into());
    }
    let names = identifiers(ob);
    same_items(ob, nb, &of.items, &nf.items, &names)
}

/// The old items `old` (of `ob`) come through in `new` (of `nb`) in order, each byte for byte the
/// same, or (an inline module whose head is the same) gaining items by this same rule; every
/// other item of `new` passes `new_item`.
fn same_items(
    ob: &str,
    nb: &str,
    old: &[syn::Item],
    new: &[syn::Item],
    names: &BTreeSet<String>,
) -> Result<(), String> {
    let mut j = 0;
    for o in old {
        let ot = span_text(ob, o);
        loop {
            let Some(n) = new.get(j) else {
                return Err(format!("they change the existing item {}", item_name(o)));
            };
            j += 1;
            if ot.is_some() && span_text(nb, n) == ot {
                break;
            }
            if let (syn::Item::Mod(om), syn::Item::Mod(nm)) = (o, n)
                && let (Some((_, oi)), Some((_, ni))) = (&om.content, &nm.content)
                && same_mod_head(ob, nb, om, nm)
            {
                same_items(ob, nb, oi, ni, names)?;
                break;
            }
            if item_name(n) == item_name(o) {
                return Err(format!("they change the existing item {}", item_name(o)));
            }
            new_item(n, names)?;
        }
    }
    for n in &new[j..] {
        new_item(n, names)?;
    }
    Ok(())
}

/// Two inline modules of one head: the same attributes (outer and inner), visibility, `unsafe`
/// and name.
fn same_mod_head(ob: &str, nb: &str, o: &syn::ItemMod, n: &syn::ItemMod) -> bool {
    let attrs = |b: &str, m: &syn::ItemMod| -> Option<Vec<String>> {
        m.attrs
            .iter()
            .map(|a| span_text(b, a).map(String::from))
            .collect()
    };
    let (oa, na) = (attrs(ob, o), attrs(nb, n));
    oa.is_some()
        && oa == na
        && span_text(ob, &o.vis) == span_text(nb, &n.vis)
        && o.unsafety.is_some() == n.unsafety.is_some()
        && o.ident == n.ident
}

/// A new item that cannot change what an old one means: a `fn`, `const`, `static`, `struct`,
/// `enum`, `type` or inline `mod` (whose items are again such), named by no identifier of the old
/// file (`names`), holding at no depth (a function body, an initializer, a block) an `impl`, a
/// `trait`, an `extern` block or crate, or a macro item or `macro_rules!`.
fn new_item(item: &syn::Item, names: &BTreeSet<String>) -> Result<(), String> {
    use syn::Item as I;
    use syn::visit::{self, Visit};
    let ident = match item {
        I::Fn(x) => &x.sig.ident,
        I::Const(x) => &x.ident,
        I::Static(x) => &x.ident,
        I::Struct(x) => &x.ident,
        I::Enum(x) => &x.ident,
        I::Type(x) => &x.ident,
        I::Mod(x) if x.content.is_some() => &x.ident,
        _ => return Err(NEW_KIND.into()),
    };
    let name = ident.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name);
    if names.contains(name) {
        return Err(format!(
            "they add an item named {name}, a name the file already used"
        ));
    }
    if let I::Mod(m) = item
        && let Some((_, items)) = &m.content
    {
        for i in items {
            new_item(i, names)?;
        }
        return Ok(());
    }
    /// Whether a nested item or statement macro that may reach outside is found.
    struct Deep(bool);
    impl<'a> Visit<'a> for Deep {
        fn visit_item(&mut self, i: &'a syn::Item) {
            use syn::Item as I;
            match i {
                I::Impl(_)
                | I::Trait(_)
                | I::TraitAlias(_)
                | I::ForeignMod(_)
                | I::ExternCrate(_)
                | I::Macro(_)
                | I::Verbatim(_) => self.0 = true,
                _ => visit::visit_item(self, i),
            }
        }
        fn visit_stmt_macro(&mut self, s: &'a syn::StmtMacro) {
            if s.mac.path.is_ident("macro_rules") {
                self.0 = true;
            }
            visit::visit_stmt_macro(self, s);
        }
    }
    let mut deep = Deep(false);
    deep.visit_item(item);
    if deep.0 {
        return Err(NEW_KIND.into());
    }
    Ok(())
}

/// Issue 2260: what a test item is compared by when it moves: its text, and its tokens when the
/// text tokenizes (`test_item_key`).
type ItemKey = (String, Option<String>);

/// Issue 2260: the key of the test item on lines `s..=e` (1-based, inclusive, as `test_items`
/// gives them) of `text`: the lines joined with `\n`, with the longest run of spaces and tabs that
/// begins every non-blank line taken off each line (a line of blanks alone made empty), and the
/// item's tokens as `proc_macro2` prints them. Leading whitespace means something in Rust only
/// inside a literal over several lines, and the tokens keep each literal's source text exactly,
/// so two items of one key differ at most in the indentation of lines outside every literal.
/// Text that does not tokenize is keyed by its lines as they are, with no tokens: only the same
/// bytes match it. `None` for an item `test_items` read by its last fallback (to the end of the
/// file, `usize::MAX`) or a range outside the text: such an item is never moved.
fn test_item_key(text: &str, s: usize, e: usize) -> Option<ItemKey> {
    let lines: Vec<&str> = text.lines().collect();
    if s == 0 || e < s || e > lines.len() {
        return None;
    }
    let item = &lines[s - 1..e];
    let raw = item.join("\n");
    let Ok(tokens) = raw.parse::<proc_macro2::TokenStream>() else {
        return Some((raw, None));
    };
    let blank = |l: &str| l.trim_matches([' ', '\t']).is_empty();
    let indent = |l: &'_ str| -> usize { l.len() - l.trim_start_matches([' ', '\t']).len() };
    let mut common: Option<&str> = None;
    for l in item.iter().filter(|l| !blank(l)) {
        let lead = &l[..indent(l)];
        common = Some(match common {
            None => lead,
            Some(c) => {
                let n = c
                    .bytes()
                    .zip(lead.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &c[..n]
            }
        });
    }
    let cut = common.map_or(0, str::len);
    let dedented: Vec<&str> = item
        .iter()
        .map(|l| if blank(l) { "" } else { &l[cut..] })
        .collect();
    Some((dedented.join("\n"), Some(tokens.to_string())))
}

/// Issue 2260: the keys (`test_item_key`) of the test items that head holds at least as often as
/// the merge base does, among the regular `.rs` files whose entry differs between `at_mb` and
/// `at_head` (a file that is the same on both sides adds the same count to each, so this is the
/// count over every `.rs` file). Each blob is read as strict UTF-8 (`blob_text`). A file at the
/// merge base that cannot be read so makes no item moved (an empty set); one at head holds no
/// item there.
fn moved_test_items(repo: &Path, at_mb: &Tree, at_head: &Tree) -> BTreeSet<ItemKey> {
    let regular = |e: &&(String, String)| e.0 == "100644" || e.0 == "100755";
    let paths: BTreeSet<&String> = at_mb
        .keys()
        .chain(at_head.keys())
        .filter(|p| p.ends_with(".rs") && at_mb.get(*p) != at_head.get(*p))
        .collect();
    let mut counts: BTreeMap<ItemKey, (usize, usize)> = BTreeMap::new();
    for p in paths {
        for (at_base, side) in [(true, at_mb), (false, at_head)] {
            let Some(entry) = side.get(p).filter(regular) else {
                continue;
            };
            let Some(text) = blob_text(repo, &entry.1) else {
                if at_base {
                    return BTreeSet::new();
                }
                continue;
            };
            for (s, e) in test_items(&text) {
                if let Some(k) = test_item_key(&text, s, e) {
                    let c = counts.entry(k).or_default();
                    if at_base {
                        c.0 += 1;
                    } else {
                        c.1 += 1;
                    }
                }
            }
        }
    }
    counts
        .into_iter()
        .filter(|(_, (m, h))| *m > 0 && h >= m)
        .map(|(k, _)| k)
        .collect()
}

/// The start of a test item: the outer attribute that begins `text` (after blanks; it may go on
/// over several lines) is a test attribute. Issue 928: `#[cfg(test)]` and `#[test]`. Issue 965:
/// also an attribute whose path's last segment ends in `test` (`#[tokio::test]`, `#[rstest]`),
/// a `#[cfg(..)]` whose predicate holds the identifier `test` (`all(test, ..)`, `any(test, ..)`),
/// and a `#[cfg_attr(..)]` whose condition (its first argument) holds it. The predicate is read
/// token by token (`AttrTokens`): an identifier whole, Unicode letters included (`test_utils`
/// is not `test`), a string literal skipped, raw and prefixed ones too (`feature = "test"`), a
/// comment skipped, and a `test` inside `not(..)` not counted (production-only code). Text it
/// cannot read is no test attribute. An inner attribute (`#![..]`) is not one.
fn test_attribute(text: &str) -> bool {
    use AttrToken::{Punct, Word};
    let mut tokens = AttrTokens { s: text, i: 0 };
    if tokens.next() != Some(Punct('#')) || tokens.next() != Some(Punct('[')) {
        return false;
    }
    // The path: identifiers joined by `::`, with an optional leading `::`.
    let mut segments: Vec<&str> = Vec::new();
    let mut tok = tokens.next();
    while let Some(Word(_) | Punct(':')) = tok {
        if let Some(Word(w)) = tok {
            segments.push(w);
        }
        tok = tokens.next();
    }
    let Some(last) = segments.last() else {
        return false;
    };
    if last.ends_with("test") {
        return true;
    }
    let first_argument_only = match segments.as_slice() {
        ["cfg"] => false,
        ["cfg_attr"] => true,
        _ => return false,
    };
    if tok != Some(Punct('(')) {
        return false;
    }
    // The predicate: each open `(` with whether it is a `not(`.
    let mut parens = vec![false];
    let mut last_word = "";
    for tok in tokens {
        match tok {
            Word(w) => {
                if w == "test" && !parens.contains(&true) {
                    return true;
                }
                last_word = w;
                continue;
            }
            Punct('(') => parens.push(last_word == "not"),
            Punct(')') => {
                parens.pop();
                if parens.is_empty() {
                    return false;
                }
            }
            Punct(',') if first_argument_only && parens.len() == 1 => return false,
            Punct(']') => return false,
            _ => {}
        }
        last_word = "";
    }
    false
}

/// A token of an attribute, as `AttrTokens` reads it.
#[derive(Debug, PartialEq)]
enum AttrToken<'a> {
    /// An identifier (or a number), every non-ASCII character that is not whitespace included
    /// (a Unicode letter or combining mark), a raw one without its `r#`.
    Word(&'a str),
    /// A string literal: plain, byte, C or raw.
    Literal,
    /// Any other character.
    Punct(char),
}

/// The tokens of `s` from byte `i` on, for `test_attribute`: blanks and comments (line ones and
/// nested block ones) are skipped. It ends at the end of the text, or inside a comment or a
/// string that does not close.
struct AttrTokens<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Iterator for AttrTokens<'a> {
    type Item = AttrToken<'a>;

    fn next(&mut self) -> Option<AttrToken<'a>> {
        // Rust's whitespace: `char::is_whitespace` and the two direction marks.
        let blank = |c: char| c.is_whitespace() || c == '\u{200E}' || c == '\u{200F}';
        // Rust's punctuation is all ASCII, so outside strings and comments any other character
        // that is not whitespace belongs to an identifier (a combining mark among them).
        let word = |c: char| c.is_alphanumeric() || c == '_' || (!c.is_ascii() && !blank(c));
        loop {
            let rest = &self.s[self.i..];
            let c = rest.chars().next()?;
            if blank(c) {
                self.i += c.len_utf8();
                continue;
            }
            if rest.starts_with("//") {
                self.i += rest.find('\n').unwrap_or(rest.len());
                continue;
            }
            if rest.starts_with("/*") {
                let (mut nest, mut j) = (0usize, 0usize);
                loop {
                    let r = &rest[j..];
                    if r.starts_with("/*") {
                        nest += 1;
                        j += 2;
                    } else if r.starts_with("*/") {
                        nest -= 1;
                        j += 2;
                        if nest == 0 {
                            break;
                        }
                    } else {
                        j += r.chars().next()?.len_utf8();
                    }
                }
                self.i += j;
                continue;
            }
            if word(c) {
                let len = rest.find(|c: char| !word(c)).unwrap_or(rest.len());
                let (w, after) = rest.split_at(len);
                // A raw identifier: `r#` and a word, read as that word (`r#test` is `test`).
                if w == "r"
                    && let Some(id) = after.strip_prefix('#')
                {
                    let n = id.find(|c: char| !word(c)).unwrap_or(id.len());
                    if n > 0 {
                        self.i += len + 1 + n;
                        return Some(AttrToken::Word(&id[..n]));
                    }
                }
                // A raw string: `r`, `br` or `cr`, then `#`s, then `"`, closed by `"` and as
                // many `#`s; nothing in it is an escape.
                if matches!(w, "r" | "br" | "cr") {
                    let hashes = after.len() - after.trim_start_matches('#').len();
                    if after[hashes..].starts_with('"') {
                        let close = format!("\"{}", "#".repeat(hashes));
                        let end = after[hashes + 1..].find(&close)?;
                        self.i += len + hashes + 1 + end + close.len();
                        return Some(AttrToken::Literal);
                    }
                }
                self.i += len;
                // `b"..."` and `c"..."`: the prefix of the string read next.
                if matches!(w, "b" | "c") && after.starts_with('"') {
                    continue;
                }
                return Some(AttrToken::Word(w));
            }
            if c == '"' {
                let mut j = 1;
                loop {
                    let ch = rest[j..].chars().next()?;
                    j += ch.len_utf8();
                    if ch == '"' {
                        break;
                    }
                    if ch == '\\' {
                        j += rest[j..].chars().next()?.len_utf8();
                    }
                }
                self.i += j;
                return Some(AttrToken::Literal);
            }
            self.i += c.len_utf8();
            return Some(AttrToken::Punct(c));
        }
    }
}

/// Issue 928: the test items of the Rust source `text`, each as its first and last line (1-based,
/// inclusive): an item whose outer test attribute (`test_attribute`: `#[cfg(test)]`, `#[test]`,
/// and since Issue 965 `#[tokio::test]`, `#[cfg(all(test, ..))]` and the like) begins a line of code,
/// from that line to its last token before what ends it: its `;` at the attribute's nesting
/// depth, a line at that depth that begins another item (an attribute, or `pub`, `fn`, `mod`,
/// `impl` and the like) while the item's last token so far is a `}` at that depth (Issue 971: a
/// `{ }` inside its header or initializer followed by more tokens does not count), the bracket
/// that closes the block holding it, or the end of the file. A `}` alone ends nothing
/// (`const X: i32 = { 1 }` may go on with `+ 1;`). It starts at the first line of the run of outer
/// attributes it closes, one split over several lines too (Issue 972: a `#[should_panic(` whose
/// `expected = ...` sits on a line of its own), and is widened upward over the attribute and
/// comment lines (`#[`, `//`) right above that (a `#[should_panic]` over a `#[test]`). Comments, string
/// literals (raw, byte and C ones too) and character literals are skipped, so a bracket inside
/// them moves nothing. When the lexing ends inside a comment or a string, or its brackets do not
/// pair, the file is read as before Issue 928, every line from its first such attribute on.
/// Issue 973: the file is first parsed (`parsed_test_items`); the lexing above is the rule only
/// where the parsing gives no answer.
fn test_items(text: &str) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(items) = parsed_test_items(text).or_else(|| lex_test_items(text)) else {
        // Issue 965: a line whose first non-blank is `#`, read with the text after it, so an
        // attribute over several lines is seen and a blank line above it is no start.
        let mut offset = 0;
        for (n, l) in text.split_inclusive('\n').enumerate() {
            let blank = l.len() - l.trim_start().len();
            if l.trim_start().starts_with('#') && test_attribute(&text[offset + blank..]) {
                return vec![(n + 1, usize::MAX)];
            }
            offset += l.len();
        }
        return Vec::new();
    };
    items
        .into_iter()
        .map(|(mut s, e)| {
            while s > 1 {
                let above = lines.get(s - 2).map_or("", |l| l.trim_start());
                if !(above.starts_with("#[") || above.starts_with("//")) {
                    break;
                }
                s -= 1;
            }
            (s, e)
        })
        .collect()
}

/// Issue 973: the test items of the Rust source `text` read by a parser (syn), each as its first
/// and last line: an item (at any depth: in a module, a block, an `impl`, a trait or an `extern`
/// block), a field, a variant, a `let` statement, a statement macro or a match arm with an outer
/// test attribute, from its first attribute to its last token. An attribute is a test attribute
/// when `test_attribute` reads it so from its `#` on: the one predicate of the lexing, read on
/// the attribute wherever it stands, so one after another on its line counts too. `None`, so
/// that the lexing is the rule, when the text does not parse, or when a test attribute among its
/// tokens (inside a macro's body, on an expression) lies outside every item found: no part of the
/// file is read by the parser then.
fn parsed_test_items(text: &str) -> Option<Vec<(usize, usize)>> {
    use proc_macro2::{LineColumn, Span, TokenStream, TokenTree};
    use syn::spanned::Spanned;
    use syn::visit::{self, Visit};

    /// The attribute whose `#` begins at `span` is a test attribute. A doc comment is an
    /// attribute whose span begins at the comment, not at a `#`: never a test attribute.
    fn test_at(body: &str, span: Span) -> bool {
        body.get(span.byte_range().start..)
            .is_some_and(|at| at.starts_with('#') && test_attribute(at))
    }
    /// Where each outer test attribute among `stream`'s tokens begins (its line and column), at
    /// any depth: every `#` whose text `test_attribute` reads as one, whatever token follows it
    /// (a doc comment between the `#` and its `[` is tokens of an attribute of its own, which
    /// `test_attribute` skips as a comment).
    fn attribute_places(body: &str, stream: TokenStream, out: &mut Vec<LineColumn>) {
        for tt in stream {
            if let TokenTree::Punct(p) = &tt
                && p.as_char() == '#'
                && test_at(body, p.span())
            {
                out.push(p.span().start());
            }
            if let TokenTree::Group(g) = tt {
                attribute_places(body, g.stream(), out);
            }
        }
    }
    /// The text read, and the test items found in it, each from its first token to its last
    /// (line and column).
    struct Walk<'b> {
        body: &'b str,
        items: Vec<(LineColumn, LineColumn)>,
    }
    impl Walk<'_> {
        /// Record `node` when `attrs` hold an outer test attribute; else read on inside it.
        fn take<T: Spanned>(&mut self, attrs: &[syn::Attribute], node: &T) -> bool {
            if attrs
                .iter()
                .any(|a| matches!(a.style, syn::AttrStyle::Outer) && test_at(self.body, a.span()))
            {
                let s = node.span();
                self.items.push((s.start(), s.end()));
                return true;
            }
            false
        }
    }
    impl<'a> Visit<'a> for Walk<'_> {
        fn visit_item(&mut self, i: &'a syn::Item) {
            use syn::Item as I;
            let attrs: &[syn::Attribute] = match i {
                I::Const(x) => &x.attrs,
                I::Enum(x) => &x.attrs,
                I::ExternCrate(x) => &x.attrs,
                I::Fn(x) => &x.attrs,
                I::ForeignMod(x) => &x.attrs,
                I::Impl(x) => &x.attrs,
                I::Macro(x) => &x.attrs,
                I::Mod(x) => &x.attrs,
                I::Static(x) => &x.attrs,
                I::Struct(x) => &x.attrs,
                I::Trait(x) => &x.attrs,
                I::TraitAlias(x) => &x.attrs,
                I::Type(x) => &x.attrs,
                I::Union(x) => &x.attrs,
                I::Use(x) => &x.attrs,
                _ => &[],
            };
            if !self.take(attrs, i) {
                visit::visit_item(self, i);
            }
        }
        fn visit_impl_item(&mut self, i: &'a syn::ImplItem) {
            use syn::ImplItem as I;
            let attrs: &[syn::Attribute] = match i {
                I::Const(x) => &x.attrs,
                I::Fn(x) => &x.attrs,
                I::Type(x) => &x.attrs,
                I::Macro(x) => &x.attrs,
                _ => &[],
            };
            if !self.take(attrs, i) {
                visit::visit_impl_item(self, i);
            }
        }
        fn visit_trait_item(&mut self, i: &'a syn::TraitItem) {
            use syn::TraitItem as I;
            let attrs: &[syn::Attribute] = match i {
                I::Const(x) => &x.attrs,
                I::Fn(x) => &x.attrs,
                I::Type(x) => &x.attrs,
                I::Macro(x) => &x.attrs,
                _ => &[],
            };
            if !self.take(attrs, i) {
                visit::visit_trait_item(self, i);
            }
        }
        fn visit_foreign_item(&mut self, i: &'a syn::ForeignItem) {
            use syn::ForeignItem as I;
            let attrs: &[syn::Attribute] = match i {
                I::Fn(x) => &x.attrs,
                I::Static(x) => &x.attrs,
                I::Type(x) => &x.attrs,
                I::Macro(x) => &x.attrs,
                _ => &[],
            };
            if !self.take(attrs, i) {
                visit::visit_foreign_item(self, i);
            }
        }
        fn visit_field(&mut self, i: &'a syn::Field) {
            if !self.take(&i.attrs, i) {
                visit::visit_field(self, i);
            }
        }
        fn visit_variant(&mut self, i: &'a syn::Variant) {
            if !self.take(&i.attrs, i) {
                visit::visit_variant(self, i);
            }
        }
        fn visit_local(&mut self, i: &'a syn::Local) {
            if !self.take(&i.attrs, i) {
                visit::visit_local(self, i);
            }
        }
        fn visit_stmt_macro(&mut self, i: &'a syn::StmtMacro) {
            if !self.take(&i.attrs, i) {
                visit::visit_stmt_macro(self, i);
            }
        }
        fn visit_arm(&mut self, i: &'a syn::Arm) {
            if !self.take(&i.attrs, i) {
                visit::visit_arm(self, i);
            }
        }
    }

    let read = || {
        // A leading BOM, and a shebang line (`#!` not followed by `[`), are no tokens: blank them
        // with as many bytes, so lines and byte offsets keep their places.
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        let shebang = body.starts_with("#!") && !body[2..].trim_start().starts_with('[');
        let body = if shebang {
            let end = body.find('\n').unwrap_or(body.len());
            format!("{}{}", " ".repeat(end), &body[end..])
        } else {
            body.to_string()
        };
        let tokens: TokenStream = body.parse().ok()?;
        let file: syn::File = syn::parse2(tokens.clone()).ok()?;
        let mut walk = Walk {
            body: &body,
            items: Vec::new(),
        };
        walk.visit_file(&file);
        // By line and column: an attribute on the line where a test item ends, but after it (a
        // macro's body there), lies outside it.
        let mut places = Vec::new();
        attribute_places(&body, tokens, &mut places);
        let items = walk.items;
        places
            .iter()
            .all(|p| items.iter().any(|(s, e)| s <= p && p <= e))
            .then(|| items.iter().map(|(s, e)| (s.line, e.line)).collect())
    };
    let out = read();
    // The spans of each parse stay in a table of this thread until it is cleared.
    proc_macro2::extra::invalidate_current_thread_spans();
    out
}

/// The words that begin an item at the start of a line: while a test item's last token at its
/// depth is a `}`, such a line at that depth is the next item.
fn item_start(rest: &str) -> bool {
    const WORDS: [&str; 16] = [
        "pub",
        "fn",
        "struct",
        "enum",
        "union",
        "impl",
        "mod",
        "use",
        "const",
        "static",
        "type",
        "trait",
        "unsafe",
        "async",
        "extern",
        "macro_rules",
    ];
    if rest.starts_with("#[") || rest.starts_with("#!") {
        return true;
    }
    WORDS.iter().any(|w| {
        rest.strip_prefix(w)
            .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// A test item being read by `lex_test_items`.
struct TestItem {
    /// Its first line.
    start: usize,
    /// The nesting depth of its attribute.
    depth: usize,
    /// Its last token at its depth so far is a `}` (Issue 971): otherwise a line that begins with
    /// an item's word is a line of its own header or initializer (`pub(crate)` over `fn t() {`,
    /// `impl Fn()> {` after `Wrapper<{ N },`), not the next item.
    closed: bool,
    /// The line of its last token.
    last: usize,
}

/// The lexing of `test_items`: `None` when it ends inside a comment or a string, or a closing
/// bracket does not pair with the last open one, or an opening one is not closed.
fn lex_test_items(text: &str) -> Option<Vec<(usize, usize)>> {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out = Vec::new();
    let mut open: Option<TestItem> = None;
    // The open brackets, and the depth inside an attribute's `[` while one is read.
    let mut stack: Vec<u8> = Vec::new();
    let mut attr: Option<usize> = None;
    let mut hash = false;
    // Issue 972: the line of the first `#[` of the run of outer attributes just read, when that
    // `#[` begins a line of code.
    let mut run: Option<usize> = None;
    let (mut i, mut line, mut code_on_line) = (0usize, 1usize, false);
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            code_on_line = false;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // A comment is no token: it neither starts a line of code nor ends an item.
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let mut nest = 0usize;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    nest += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    nest -= 1;
                    i += 2;
                    if nest == 0 {
                        break;
                    }
                } else {
                    line += usize::from(b[i] == b'\n');
                    i += 1;
                }
            }
            if nest != 0 {
                return None;
            }
            continue;
        }
        let depth = stack.len();
        // Issue 972: a token of an outer attribute (its `#[`, or any token inside its brackets)
        // keeps the run of attributes; any other token ends it.
        let opens_attr = c == b'#' && b.get(i + 1) == Some(&b'[');
        if !(attr.is_some() || opens_attr || (c == b'[' && hash)) {
            run = None;
        } else if opens_attr && attr.is_none() && run.is_none() && !code_on_line {
            run = Some(line);
        }
        if !code_on_line {
            if let Some(item) = &open
                && item.closed
                && depth == item.depth
                && item_start(&text[i..])
            {
                out.push((item.start, item.last));
                open = None;
            }
            if open.is_none() && test_attribute(&text[i..]) {
                open = Some(TestItem {
                    start: run.unwrap_or(line),
                    depth,
                    closed: false,
                    last: line,
                });
            }
        }
        code_on_line = true;
        let first = line;
        match c {
            b'r' | b'b' | b'c' if i == 0 || !ident(b[i - 1]) => {
                // A raw string: `r`, `br` or `cr`, then `#`s, then `"`; else an identifier.
                let mut j = i + 1;
                if c != b'r' && b.get(j) == Some(&b'r') {
                    j += 1;
                }
                let hashes = b[j..].iter().take_while(|&&h| h == b'#').count();
                if (c == b'r' || j > i + 1) && b.get(j + hashes) == Some(&b'"') {
                    let mut k = j + hashes + 1;
                    while k < b.len() {
                        let closing = b[k + 1..].iter().take_while(|&&h| h == b'#').count();
                        if b[k] == b'"' && closing >= hashes {
                            break;
                        }
                        line += usize::from(b[k] == b'\n');
                        k += 1;
                    }
                    if k >= b.len() {
                        return None;
                    }
                    i = k + 1 + hashes;
                } else {
                    while i < b.len() && ident(b[i]) {
                        i += 1;
                    }
                }
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    line += usize::from(b.get(i) == Some(&b'\n'));
                    i += 1;
                }
                if i >= b.len() {
                    return None;
                }
                i += 1;
            }
            b'\'' => {
                // A character literal (`'x'`, `'\n'`, `'\u{..}'`) or a lifetime (`'a`).
                if b.get(i + 1) == Some(&b'\\') {
                    i += 3;
                    while i < b.len() && b[i] != b'\'' && b[i] != b'\n' {
                        i += 1;
                    }
                    i += 1;
                } else {
                    let width = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += if b.get(i + 1 + width) == Some(&b'\'') {
                        2 + width
                    } else {
                        1
                    };
                }
            }
            b'{' | b'(' | b'[' => {
                if c == b'[' && hash && attr.is_none() {
                    attr = Some(depth + 1);
                }
                stack.push(c);
                i += 1;
            }
            b'}' | b')' | b']' => {
                let want = match c {
                    b'}' => b'{',
                    b')' => b'(',
                    _ => b'[',
                };
                if stack.pop() != Some(want) {
                    return None;
                }
                if attr.is_some_and(|a| stack.len() < a) {
                    attr = None;
                }
                if let Some(item) = &open
                    && stack.len() < item.depth
                {
                    // The block holding the item closed: the item ended before this bracket.
                    out.push((item.start, item.last));
                    open = None;
                }
                i += 1;
            }
            _ => i += 1,
        }
        hash = c == b'#' || (hash && c == b'!');
        if let Some(item) = open.as_mut() {
            item.last = line.max(first);
            // Issue 971: closed only while the item's last token at its depth is a `}`.
            if depth == item.depth || stack.len() == item.depth {
                item.closed = c == b'}';
            }
            if c == b';' && depth == item.depth && attr.is_none() {
                out.push((item.start, item.last));
                open = None;
            }
        }
    }
    if !stack.is_empty() {
        return None;
    }
    if let Some(item) = open {
        out.push((item.start, item.last));
    }
    Some(out)
}

/// The tests a pull request edited after its test commit (Issue 282, belt.md section 5 line 5):
/// every test file `is_test` names that exists at `P` and is changed or gone at `head`, where
/// `P` is the parent of the test commit `msha`, or the merge base of `base` and `head` when no
/// test is declared. Issue 1622: also every such file a merge base of `base` and `head` holds and
/// `head` changed or lost, so that one put back to `P`'s content over the base's newer one, and
/// one the base added after `P`, count too. Left out: the declared paths (a path under one that
/// neither the test commit nor `head` holds is not covered by it) and every other path the test commit changed,
/// such as a helper it extended (condition (a) holds them; Issue 361), a file `head`
/// holds exactly as `base` does (the base brought that change, as in `check_protected`) and
/// (Issue 1609) a file the pull request's own change leaves alone (`left_by_pr`: the base changed
/// it again after the branch took it in). A new test is not an edited one. A moved test is reported at the path it left. With a test commit, a
/// test helper that is not infrastructure is left out too (Issue 513: `helper_changes`).
/// Issue 694: a Rust source file outside `tests/` that those filters keep is an edited test, named
/// by its path, when the pull request's own diff of it removes or rewrites a line inside a test
/// item of the file at the merge base (`unit_tests_edited`, Issue 928: `test_items`). Known
/// limits: a test module in a file of its own, an inner `#![cfg(test)]`, and an item under a test
/// attribute `test_attribute` does not read (Issue 965: such as `#[cfg(not(not(test)))]`), are
/// not seen.
/// Issue 1233 (design-tests-approval.md section 8): with a test commit, a declared path that `P`
/// holds, whose entry the test commit changes, that `head` does not hold as `base` does and that
/// the pull request's own change does not leave alone, is an edited test too, as a whole file; a
/// declared file the test commit adds is not.
/// Issue 2410: a file of either list that the pull request's own change (against each merge base)
/// only adds new items to is no edited test (`test_file_change`); a Rust source file outside the test
/// places that the Issue 694 rule reads keeps that rule. The paths of `edited_test_lines`.
pub fn edited_tests(
    repo: &Path,
    base: &str,
    head: &str,
    msha: Option<&str>,
    manifest: &[String],
) -> Result<Vec<String>, Reject> {
    Ok(edited_test_lines(repo, base, head, msha, manifest)?
        .into_iter()
        .map(|(p, _)| p)
        .collect())
}

/// Issue 2410: `edited_tests` with, for each path, the words of what changed in it
/// (`<path>: <what>`): the lines of the merge base it removed or changed, that it was deleted or
/// its mode changed, or why lines only added still count (`test_file_change`); for a Rust source file
/// read by the Issue 694 rule, the lines removed or changed inside a test item.
pub fn edited_test_lines(
    repo: &Path,
    base: &str,
    head: &str,
    msha: Option<&str>,
    manifest: &[String],
) -> Result<Vec<(String, String)>, Reject> {
    let (before, by_test_commit) = match msha {
        Some(m) => (
            git(repo, &["rev-parse", &format!("{m}^")])?,
            changed_by(repo, m)?,
        ),
        None => (git(repo, &["merge-base", base, head])?, BTreeSet::new()),
    };
    let (tp, th, tb) = (
        tree(repo, before.trim())?,
        tree(repo, head)?,
        tree(repo, base)?,
    );
    // Issue 2410: each merge base with its tree, which the pull request's own change is read
    // against.
    let own: Vec<(String, Tree)> = git(repo, &["merge-base", "--all", base, head])?
        .split_whitespace()
        .map(|b| Ok((b.to_string(), tree(repo, b)?)))
        .collect::<Result<_, Reject>>()?;
    let bases: Vec<Tree> = own.iter().map(|(_, t)| t.clone()).collect();
    let tm = match msha {
        Some(m) => tree(repo, m)?,
        None => Tree::new(),
    };
    // Condition (a) reads what the test commit and head hold under a declared path, no more.
    let declared = |p: &str| {
        manifest.iter().any(|m| under(p, m)) && (tm.contains_key(p) || th.contains_key(p))
    };
    // Issue 513: with a test commit, a test helper is no edited test (`helper_changes` reads it).
    let helper_route = msha.is_some();
    // Issue 1622: the merge bases' entries are read beside `P`'s.
    let kept: BTreeSet<&String> = tp
        .iter()
        .chain(bases.iter().flatten())
        .filter(|(p, _)| is_test(p) || p.ends_with(".rs"))
        .filter(|(p, _)| !(helper_route && is_test(p) && route_helper(p)))
        .filter(|(p, _)| !declared(p) && !by_test_commit.contains(*p))
        .filter(|(p, e)| th.get(*p) != Some(*e) && th.get(*p) != tb.get(*p))
        .filter(|(p, _)| !left_by_pr(&bases, p, th.get(*p)))
        .map(|(p, _)| p)
        .collect();
    // Issue 694: a Rust source file is read against the merge base, the pull request's own diff.
    let mut mb_tree: Option<(String, Tree, BTreeSet<ItemKey>)> = None;
    let mut out = Vec::new();
    for p in kept {
        if !is_test(p) {
            if mb_tree.is_none() {
                let mb = git(repo, &["merge-base", base, head])?.trim().to_string();
                let t = tree(repo, &mb)?;
                // Issue 2260: the test items head holds unchanged, read once.
                let moved = moved_test_items(repo, &t, &th);
                mb_tree = Some((mb, t, moved));
            }
            let Some((mb, at_mb, moved)) = mb_tree.as_ref() else {
                continue;
            };
            let Some(old) = at_mb.get(p) else {
                continue;
            };
            let Some(lines) = unit_tests_edited(repo, mb, old, head, p, moved)? else {
                continue;
            };
            let what = if lines.is_empty() {
                "its diff could not be read".to_string()
            } else {
                format!(
                    "{} removed or changed inside a test item",
                    line_runs(&lines)
                )
            };
            out.push((p.clone(), format!("{p}: {what}")));
            continue;
        }
        // Issue 2410: lines only added, as new items, are no edit.
        if let Some(what) = test_file_change(repo, &own, &th, head, p)? {
            out.push((p.clone(), format!("{p}: {what}")));
        }
    }
    // Issue 1233: a declared path the test commit's parent held and the test commit itself
    // changed (edited, rewritten or deleted) is an existing test edited, as a whole file, unless
    // head holds it as the base does. A declared file the test commit adds is not. Issue 2410:
    // nor is one the pull request's own change only adds new items to.
    if msha.is_some() {
        let declared_edits: Vec<&String> = tp
            .iter()
            .filter(|(p, _)| manifest.iter().any(|d| under(p, d)))
            .filter(|(p, e)| tm.get(*p) != Some(*e) && th.get(*p) != tb.get(*p))
            .filter(|(p, _)| !left_by_pr(&bases, p, th.get(*p)))
            .map(|(p, _)| p)
            .collect();
        for p in declared_edits {
            if out.iter().any(|(q, _)| q == p) {
                continue;
            }
            if let Some(what) = test_file_change(repo, &own, &th, head, p)? {
                out.push((p.clone(), format!("{p}: {what}")));
            }
        }
        out.sort();
        out.dedup_by(|a, b| a.0 == b.0);
    }
    Ok(out)
}

// ---- the release bump (Issue 1757) -------------------------------------------------------------

/// The release-version test whose bump to the next release is no question to the person.
pub const RELEASE_TEST: &str = "tests/release_version.rs";

/// A blob's bytes as UTF-8; `None` when git fails or the bytes are not UTF-8.
fn blob_text(repo: &Path, id: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", HOOKS_OFF, "cat-file", "blob", id])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// `N.N.N`, ASCII digits only.
fn plain_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The value of the one line of `lines` that is exactly `<prefix>"<v>";`, with its index.
fn const_line(lines: &[&str], prefix: &str) -> Option<(usize, String)> {
    let mut found = lines.iter().enumerate().filter_map(|(i, l)| {
        l.strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('"'))
            .and_then(|r| r.strip_suffix("\";"))
            .map(|v| (i, v.to_string()))
    });
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

/// The release-version test split into its head block of `//!` lines and the rest, with the
/// RELEASE and PREVIOUS values and their lines in the rest. `None` unless each const line is
/// there once, its value is `N.N.N`, and no other line of the rest before either const holds `"`
/// or `/*` (so neither can be inside a string or a block comment).
struct ReleaseText<'a> {
    head: Vec<&'a str>,
    rest: Vec<&'a str>,
    at: [usize; 2],
    release: String,
    previous: String,
}

fn release_text(text: &str) -> Option<ReleaseText<'_>> {
    let lines: Vec<&str> = text.split('\n').collect();
    let n = lines.iter().take_while(|l| l.starts_with("//!")).count();
    let (head, rest) = (lines[..n].to_vec(), lines[n..].to_vec());
    let (r, release) = const_line(&rest, "const RELEASE: &str = ")?;
    let (p, previous) = const_line(&rest, "const PREVIOUS: &str = ")?;
    let last = r.max(p);
    let open = rest[..last]
        .iter()
        .enumerate()
        .any(|(i, l)| i != r && i != p && (l.contains('"') || l.contains("/*")));
    (plain_version(&release) && plain_version(&previous) && !open).then_some(ReleaseText {
        head,
        rest,
        at: [r, p],
        release,
        previous,
    })
}

/// `line` with every `a` and `b` replaced in one pass by `a2` and `b2` (no replacement is read
/// again, so two moves cannot chain).
fn move_versions(line: &str, a: &str, a2: &str, b: &str, b2: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        if rest.starts_with(a) {
            out.push_str(a2);
            rest = &rest[a.len()..];
        } else if rest.starts_with(b) {
            out.push_str(b2);
            rest = &rest[b.len()..];
        } else {
            let c = rest.chars().next().unwrap_or_default();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Whether the pull request's own change of `RELEASE_TEST` (from the merge base of `base` and
/// `head` to `head`) only moves it to the next release (Issue 1757): RELEASE becomes the version
/// of Cargo.toml at head (its first line `version = "..."`, as scripts/check-tag.sh reads it),
/// PREVIOUS becomes the RELEASE it pinned before, the versions move in its head block of `//!`
/// lines and nowhere else, and every other line stays byte for byte. Both are regular UTF-8
/// files. A read that fails is "no": the person is asked as before.
pub fn release_bump(repo: &Path, base: &str, head: &str) -> bool {
    let Ok(mb) = git(repo, &["merge-base", base, head]) else {
        return false;
    };
    let (Ok(at_mb), Ok(at_head)) = (tree(repo, mb.trim()), tree(repo, head)) else {
        return false;
    };
    let text = |t: &Tree, p: &str| {
        t.get(p)
            .filter(|(mode, _)| mode == "100644")
            .and_then(|(_, id)| blob_text(repo, id))
    };
    let (Some(old), Some(new), Some(cargo)) = (
        text(&at_mb, RELEASE_TEST),
        text(&at_head, RELEASE_TEST),
        text(&at_head, "Cargo.toml"),
    ) else {
        return false;
    };
    let version = cargo.split('\n').find_map(|l| {
        l.strip_prefix("version = \"")
            .and_then(|r| r.strip_suffix('"'))
    });
    let (Some(o), Some(n), Some(version)) = (release_text(&old), release_text(&new), version)
    else {
        return false;
    };
    n.release == version
        && n.previous == o.release
        && n.release != o.release
        && o.head.len() == n.head.len()
        && o.rest.len() == n.rest.len()
        && o.at == n.at
        && o.head
            .iter()
            .zip(&n.head)
            .all(|(a, b)| move_versions(a, &o.release, &n.release, &o.previous, &n.previous) == *b)
        && o.rest
            .iter()
            .zip(&n.rest)
            .enumerate()
            .all(|(i, (a, b))| o.at.contains(&i) || a == b)
}

// ---- everyday test files (Issue 1535) ----------------------------------------------------------

/// The names that say a test guards safety, as the start of a name; so does `hook` anywhere in it.
const SAFETY_PREFIXES: [&str; 6] = [
    "gate_",
    "acceptance_",
    "test_acceptance",
    "merge_",
    "role_settings",
    "secretary_surface",
];

/// Whether the name of `path`'s file, or of the folder directly under a `tests` folder that holds
/// it (a test target that is a folder), says it guards safety. By name, so that a new such test is
/// covered before anyone lists it.
fn named_for_safety(path: &str) -> bool {
    let guards = |n: &str| SAFETY_PREFIXES.iter().any(|p| n.starts_with(p)) || n.contains("hook");
    let parts: Vec<&str> = path.split('/').collect();
    parts.last().is_some_and(|n| guards(n))
        || parts.windows(2).any(|w| w[0] == "tests" && guards(w[1]))
}

/// What a new task of a project in phase early is told (Issue 1548): `everyday_only`'s definition
/// and what the door's lift asks beside it, as one line. The names come from the constants the
/// judgement reads; a change to a condition changes this text too.
pub(super) fn everyday_words() -> String {
    format!(
        "This project is in phase early: you need not ask before you edit an everyday test file. \
For everyday test files only, this takes the place of a line above that tells you to stop and ask \
before changing an existing test; a line above that names the file itself still holds, and for \
every other test file you ask as before. {definition} Such an edit goes on, \
noted, only when your last diff review passed with no Blocker and no Major, CI checked the \
change, and no declared test of yours was changed by a merge of the base; otherwise the person is \
asked at the landing. {AFTER_EVERYDAY}",
        definition = everyday_definition(),
    )
}

/// What a new task of any other project is told (Issue 1694): the edit that a diff review by
/// another model's reader found to check the same.
pub fn same_checks_words() -> String {
    format!(
        "You need not ask before an edit of an existing everyday test file that leaves what it \
checks as it was: every case, assertion and expected value that ran before still runs and is at \
least as strict, fixtures included. A changed expected value or word is asked as before. For such \
edits only, this takes the place of a line above that tells you to stop and ask before changing an \
existing test; a line above that names the file itself still holds. {definition} Such an edit \
goes on, noted, only when your last diff review passed with no Blocker and no Major, was read by \
the other model's program (not a fresh session of your own model), was asked without a note (and \
your commits hold no `{refactor}` trailer) and answered `SAME-CHECKS: yes`, CI checked the \
change, you changed no test helper after the test commit, and no declared test of yours was \
changed by a merge of the base; otherwise the person is asked at the landing. {AFTER_EVERYDAY}",
        definition = everyday_definition(),
        refactor = REFACTOR,
    )
}

/// What ends both of the paragraphs above.
const AFTER_EVERYDAY: &str = "If makibad itself approved your design, the push still refuses an \
edit of an existing test its design review did not find to keep the same checks: ask as before. What your rules say about your commits, and about what \
stays unchanged after the test commit, is as it was.";

/// `everyday_only`'s definition, as the briefs say it.
fn everyday_definition() -> String {
    use super::design_approval::{BUILT_IN, MAKIBA_DIR, TRUST_FILES};
    let names = |l: &[&str]| format!("`{}`", l.join("`, `"));
    let [github_list, makiba_list] = TRUST_FILES;
    format!(
        "A test file (for unit tests inside a source file: that \
source file) is everyday only when all of this holds: at least one of `{github_list}` and \
`{makiba_list}` is on your base and, for each one there, every line of it can be read and no line \
of it covers the path, and `{lines}` on your base, where there \
is one, names no test by that path; the path is none of, and under none of, \
{built_in}; it is not test setup (named {setup}, or starting {setup_prefixes}); neither its name \
nor that of the folder directly under `tests/` that holds it starts with {safety}, or holds \
`hook`; your change keeps it a regular file (a removed, moved or renamed \
test is not everyday); and your pull request changes nothing under `.github/` or `{MAKIBA_DIR}`. \
If one test file you would ask about is not everyday, the person is asked about all of them.",
        lines = super::design_approval::LINES_FILE,
        built_in = names(BUILT_IN),
        setup = names(INFRA_NAMES),
        setup_prefixes = names(INFRA_PREFIXES),
        safety = names(&SAFETY_PREFIXES),
    )
}

/// The path half of `everyday_only`: `path` is covered by no line of the trust `list` nor by a
/// built-in trust boundary, is no test setup by name, and its name does not say it guards safety.
/// Issue 1758: a design approved by makibad and its push judge a test file by the same rule.
pub(crate) fn everyday_path(path: &str, list: &[String]) -> bool {
    !super::design_approval::touches(path, list, &|_| false)
        && !is_infra(path)
        && !named_for_safety(path)
}

/// Whether every path of `asked` (not empty) is an everyday test file of this pull request
/// (docs/design/phase.md): `base` holds a readable list of safety tests that does not cover it
/// (nor does a built-in trust boundary), its name does not say it guards safety
/// (`named_for_safety`), it is no test setup by name, `head` still holds it as a regular file, and
/// the pull request changes nothing under `.github/` nor, Issue 2330, under `.makiba/` (the lists
/// the judgement is read from). A read that fails is "no": the person is asked as before.
pub fn everyday_only(repo: &Path, base: &str, head: &str, asked: &[&str]) -> bool {
    everyday_only_with(
        repo,
        base,
        head,
        asked,
        &super::design_approval::Door::none(),
    )
}

/// `everyday_only` with the trust list set at the door (Issue 2394) as a third place.
pub fn everyday_only_with(
    repo: &Path,
    base: &str,
    head: &str,
    asked: &[&str],
    door: &super::design_approval::Door,
) -> bool {
    if asked.is_empty() {
        return false;
    }
    let Some(list) = super::design_approval::trust_list_with(repo, base, door) else {
        return false;
    };
    let (Ok(own), Ok(at_head)) = (own_paths(repo, base, head), tree(repo, head)) else {
        return false;
    };
    !own.iter()
        .any(|p| p.starts_with(".github/") || p.starts_with(super::design_approval::MAKIBA_DIR))
        && asked.iter().all(|p| {
            everyday_path(p, &list)
                && at_head
                    .get(*p)
                    .is_some_and(|(mode, _)| mode.starts_with("100"))
        })
}

// ---- the language check (Issue 339) -----------------------------------------------------------

/// The files of the language check: its exceptions, and its checker, whose scope is not read
/// (any change to it counts; a reading of the Python would be a hand parse of a safety rule).
pub const LANGUAGE_CHECK: [&str; 2] = ["tools/language-allowlist.txt", "tools/check_language.py"];

/// One file of `LANGUAGE_CHECK` the PR's own changes touch, as `git ls-tree` reads it at head:
/// `None` for both when the PR deletes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageEntry {
    pub path: String,
    pub mode: Option<String>,
    pub oid: Option<String>,
}

impl LanguageEntry {
    /// A regular file (or a deletion): only such a change can be approved by the person's word.
    pub fn approvable(&self) -> bool {
        self.mode
            .as_deref()
            .is_none_or(|m| m == "100644" || m == "100755")
    }

    /// `<path> at <mode> <oid>`, or `<path> deleted`: the words of the person's question.
    pub fn words(&self) -> String {
        match (&self.mode, &self.oid) {
            (Some(m), Some(o)) => format!("{} at {m} {o}", self.path),
            _ => format!("{} deleted", self.path),
        }
    }
}

/// The files of `LANGUAGE_CHECK` the PR's own changes (from the merge base of `base` and `head`
/// to `head`, as `check_paths` reads them) touch, the path itself or under it, in that order.
/// A change only the base made is not the PR's.
pub fn language_change(repo: &Path, base: &str, head: &str) -> Result<Vec<LanguageEntry>, Reject> {
    let mb = git(repo, &["merge-base", base, head])?;
    let changed = git(
        repo,
        &["diff", "--no-renames", "--name-only", "-z", mb.trim(), head],
    )?;
    let mut out = Vec::new();
    for c in LANGUAGE_CHECK {
        if !changed.split('\0').any(|p| !p.is_empty() && under(p, c)) {
            continue;
        }
        let line = git(repo, &["ls-tree", "-z", head, "--", c])?;
        let line = line.trim_end_matches('\0');
        let (mode, oid) = match line.split_once('\t') {
            None if line.is_empty() => (None, None),
            None => return reject(format!("git ls-tree {c}: cannot read {line:?}")),
            Some((meta, _)) => {
                let words: Vec<&str> = meta.split(' ').collect();
                let [mode, _, oid] = words[..] else {
                    return reject(format!("git ls-tree {c}: cannot read {line:?}"));
                };
                (Some(mode.to_string()), Some(oid.to_string()))
            }
        };
        out.push(LanguageEntry {
            path: c.to_string(),
            mode,
            oid,
        });
    }
    Ok(out)
}

// ---- the merge order (Issue 331) ---------------------------------------------------------------

/// The paths the PR's own changes (from the merge base of `base` and `head` to `head`) touch that
/// may add or tighten a check over the tests: the project's check paths at `base`
/// (`landing::CheckPaths`, Issue 2275; never the head's list, which the PR itself may change);
/// empty: it is not check-adding. A deleted file adds no check (Issue 1663), unless it was under
/// `tests/common/`: a helper taken away can fail an open declared test that uses it. A move is a
/// deletion and an addition.
pub fn check_paths(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, Reject> {
    check_paths_with(repo, base, head, &super::design_approval::Door::none())
}

/// `check_paths` with the check paths set at the door (Issue 2394) as a third place.
pub fn check_paths_with(
    repo: &Path,
    base: &str,
    head: &str,
    door: &super::design_approval::Door,
) -> Result<Vec<String>, Reject> {
    let list = super::landing::CheckPaths::at_with(repo, base, door);
    let mb = git(repo, &["merge-base", base, head])?;
    let out = git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-status",
            "-z",
            mb.trim(),
            head,
        ],
    )?;
    let mut fields = out.split('\0');
    let mut paths = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        if list.covers(path) && (status != "D" || path.starts_with("tests/common/")) {
            paths.push(path.to_string());
        }
    }
    Ok(paths)
}

/// An open pull request whose test commit holds a check-adding one.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub pr: i64,
    pub task: String,
    pub test_commit: String,
    pub declared: Vec<String>,
    /// Its own changes touch `landing::CHECKS` too, not the acceptance checker alone
    /// (`landing::holds_open_tests`): the two hold each other.
    pub check_adding: bool,
}

/// What the merge order found (docs/design/merge-order.md 3.2): empty `paths`, not check-adding.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MergeOrder {
    pub paths: Vec<String>,
    pub waits_for: Vec<Waiting>,
    /// `(pr, task, why)` of an open pull request that could not be read: it holds as one waiting.
    pub not_read: Vec<(i64, String, String)>,
    /// The orders the person set (Issue 338) whose pull request or Issue has not landed.
    pub after: Vec<After>,
    /// Each read of GitHub for another pull request that still failed after its tries (Issue 512),
    /// one per entry of `not_read` that failed so. With nothing in `waits_for` and every entry of
    /// `not_read` such a read, the order is not known, and the gate answers `unavailable` when no
    /// rule on the content refused the pull request; a read refused on what it answered holds.
    pub unavailable: Vec<String>,
    /// Issue 2246: the open pull requests left out of `waits_for` because this change was sent
    /// first by their own push's refusal (`SentFirst`), each still at its test commit alone.
    pub sent_first: Vec<i64>,
}

/// Issue 2246: the newest push refusal of an open pull request's task for protected paths changed
/// after its test commit (Issue 1436, the `check_change_first` record): `(task, test commit,
/// refused paths)`.
pub type SentFirst = (String, String, Vec<String>);

impl MergeOrder {
    /// Why the order is not known (Issue 512): every pull request that holds it could not be read
    /// from GitHub, and none is known to hold it.
    pub fn not_known(&self) -> Option<String> {
        (self.waits_for.is_empty()
            && !self.unavailable.is_empty()
            && self.unavailable.len() == self.not_read.len())
        .then(|| self.unavailable.join("; "))
    }
}

impl MergeOrder {
    /// The hold of Issue 331 (open test commits wait for a check-adding pull request).
    pub fn holds(&self) -> bool {
        !self.waits_for.is_empty() || !self.not_read.is_empty()
    }

    /// An order the person set holds (Issue 338).
    pub fn person_holds(&self) -> bool {
        !self.after.is_empty()
    }
}

/// A merge order the person set (Issue 338): the pull request merges only after `after`
/// (`pr` or `issue`) `number` has landed. `project` is the order's project for an Issue.
#[derive(Debug, Clone, PartialEq)]
pub struct After {
    pub event_id: i64,
    pub after: String,
    pub number: i64,
    pub project: Option<String>,
    pub reason: String,
    pub by: String,
    pub landed: bool,
}

impl After {
    /// `Issue <n>` or `pull request #<n>`.
    pub fn named(&self) -> String {
        if self.after == "issue" {
            format!("Issue {}", self.number)
        } else {
            format!("pull request #{}", self.number)
        }
    }
}

/// Whether an order's B has landed, from the ledger only (docs/design/merge-order.md 6.2): for a
/// pull request, a `pr_merged` of it (repository in any case) of any run; for an Issue, a
/// `pr_merged` of the order's repository (any case) on a run of the order's project whose
/// `issue_refs` names `<project>#<n>`, of that run's current pull request (a merge of one it has
/// replaced since does not count).
pub fn order_landed(
    c: &rusqlite::Connection,
    repo: &str,
    after: &str,
    number: i64,
    project: Option<&str>,
) -> rusqlite::Result<bool> {
    if after == "pr" {
        return c.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_merged'
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2)",
            rusqlite::params![repo, number],
            |r| r.get(0),
        );
    }
    let Some(project) = project else {
        return Ok(false);
    };
    c.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
               JOIN projects p ON p.id = r.project_id
               WHERE e.kind = 'pr_merged' AND p.slug = ?1
                 AND lower(json_extract(e.payload_json, '$.repo')) = lower(?3)
                 AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(r.issue_refs)
                                                     THEN r.issue_refs ELSE '[]' END) j
                             WHERE j.value = ?2)
                 AND {})",
            super::belt::is_current_pr_sql(
                "r",
                "json_extract(e.payload_json, '$.repo')",
                "json_extract(e.payload_json, '$.pr')"
            )
        ),
        rusqlite::params![project, super::belt::issue_ref(project, number), repo],
        |r| r.get(0),
    )
}

/// The merge orders the person set on `repo#pr` (Issue 338): every `merge_order_set` of it
/// (repository in any case), in event order, the first one per `(after, number)`, each with
/// whether its B has landed. Ledger only: no git, no `gh`.
pub fn person_orders(
    c: &rusqlite::Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Vec<After>> {
    let mut st = c.prepare(
        "SELECT id, payload_json FROM events WHERE kind = 'merge_order_set'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
         ORDER BY id",
    )?;
    let rows: Vec<(i64, String)> = st
        .query_map(rusqlite::params![repo, pr], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out: Vec<After> = Vec::new();
    for (id, text) in rows {
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        let (Some(after), Some(number)) = (v["after"].as_str(), v["number"].as_i64()) else {
            continue;
        };
        if out.iter().any(|o| o.after == after && o.number == number) {
            continue;
        }
        let project = v["project"].as_str().map(String::from);
        let landed = order_landed(c, repo, after, number, project.as_deref())?;
        out.push(After {
            event_id: id,
            after: after.to_string(),
            number,
            project,
            reason: v["reason"].as_str().unwrap_or_default().to_string(),
            by: v["by"].as_str().unwrap_or_default().to_string(),
            landed,
        });
    }
    Ok(out)
}

/// The merge order of the PR at `head` on `base` (both in `clone`, `base` the tip of
/// `base_branch`): its check paths and, when it has any, each other open pull request
/// `(task, pr)` of `repo` into the same branch with a test commit. Each other pull request's base
/// branch is read with `gh pr view` (`program`); one into another branch is not named, since the
/// check does not reach it there. Its head and base are fetched as the gate fetches its own, and
/// its test commit and check paths are read against its own fetched base. No project code runs.
/// A pull request whose only check path is the acceptance checker waits for none and reads no
/// other pull request (`landing::holds_open_tests`, Issue 1419); its paths are still returned.
/// Issue 2246: one whose push was refused for paths this one changes, after the test commit it
/// still holds alone (`sent_first`, `at_test_commit_alone`), is left out (`MergeOrder::sent_first`):
/// this change is the pull request of its own that refusal sent first.
#[allow(clippy::too_many_arguments)]
pub fn merge_order(
    program: &str,
    clone: &Path,
    repo: &str,
    base: &str,
    base_branch: &str,
    head: &str,
    others: &[(String, i64)],
    sent_first: &[SentFirst],
) -> Result<MergeOrder, Reject> {
    merge_order_with(
        program,
        clone,
        repo,
        base,
        base_branch,
        head,
        others,
        sent_first,
        &super::design_approval::Door::none(),
    )
}

/// `merge_order` with the check paths set at the door (Issue 2394), for this project's pull
/// requests alike.
#[allow(clippy::too_many_arguments)]
pub fn merge_order_with(
    program: &str,
    clone: &Path,
    repo: &str,
    base: &str,
    base_branch: &str,
    head: &str,
    others: &[(String, i64)],
    sent_first: &[SentFirst],
    door: &super::design_approval::Door,
) -> Result<MergeOrder, Reject> {
    let mut m = MergeOrder {
        paths: check_paths_with(clone, base, head, door)?,
        ..Default::default()
    };
    if !super::landing::holds_open_tests(&m.paths) {
        return Ok(m);
    }
    for (task, pr) in others {
        let read = pr_view_read(program, repo, *pr).and_then(|(_, branch, api_head)| {
            if branch != base_branch {
                return Ok(None);
            }
            let (b, mut h) = fetch_read(clone, repo, *pr, &branch)?;
            // Issue 2360: a pull ref behind the head GitHub's API names is read at that head when
            // the head branch is at it too. Issue 2363: otherwise the pull ref is stale and is not
            // read; the pull request is recorded as not read, which holds the order.
            if h != api_head {
                if let Err(lag) =
                    past_lagging_pull_ref(clone, program, repo, *pr, &api_head, &h, None)
                {
                    return Err(Fault::Refused(format!(
                        "its pull ref is not at the head GitHub's API names: {}",
                        lag.names(&api_head)
                    )));
                }
                h = api_head;
            }
            Ok(Some((find_manifest(clone, &b, &h)?, b, h)))
        });
        match read {
            Ok(Some((Some((test_commit, _)), b, h)))
                if sent_first.iter().any(|(t, c, paths)| {
                    t == task && *c == test_commit && paths.iter().any(|p| m.paths.contains(p))
                }) && at_test_commit_alone(clone, &b, &h, &test_commit) =>
            {
                m.sent_first.push(*pr);
            }
            Ok(Some((Some((test_commit, declared)), b, h))) => m.waits_for.push(Waiting {
                pr: *pr,
                task: task.clone(),
                test_commit,
                declared,
                check_adding: check_paths_with(clone, &b, &h, door)
                    .is_ok_and(|p| super::landing::holds_open_tests(&p)),
            }),
            Ok(_) => {}
            Err(Fault::Refused(why)) => m.not_read.push((*pr, task.clone(), why)),
            Err(Fault::Unavailable(why)) => {
                m.unavailable.push(format!("#{pr}: {why}"));
                m.not_read.push((*pr, task.clone(), why));
            }
        }
    }
    Ok(m)
}

/// Issue 2246: an open pull request at `h` on its base `b` still holds its test commit `m` alone:
/// every commit after `m` is a clean merge of the base (`after_review`: an empty commit, a fix and
/// its revert, or a merge with a change of its own are not), and its own change against its merge
/// base is `m`'s alone: each path it changes is one `m` changed, as `m` left it. A git that fails
/// answers no, so the pull request holds as before.
fn at_test_commit_alone(clone: &Path, b: &str, h: &str, m: &str) -> bool {
    let only_merges = matches!(
        after_review(clone, b, m, h),
        Ok((_, not_merges)) if not_merges.is_empty()
    );
    if !only_merges {
        return false;
    }
    let names = |args: &[&str]| -> Option<BTreeSet<String>> {
        let out = git(clone, args).ok()?;
        Some(
            out.split('\0')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect(),
        )
    };
    let Some(mb) = git(clone, &["merge-base", b, h]).ok() else {
        return false;
    };
    let Some(own) = names(&["diff", "--no-renames", "--name-only", "-z", mb.trim(), h]) else {
        return false;
    };
    let Some(of_m) = names(&[
        "diff-tree",
        "-r",
        "--root",
        "--no-commit-id",
        "--no-renames",
        "--name-only",
        "-z",
        m,
    ]) else {
        return false;
    };
    if !own.is_subset(&of_m) {
        return false;
    }
    if own.is_empty() {
        return true;
    }
    let mut args = vec![
        "diff".to_string(),
        "--quiet".to_string(),
        m.to_string(),
        h.to_string(),
        "--".to_string(),
    ];
    args.extend(own.iter().map(|p| format!(":(literal){p}")));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git_ok(clone, &args)
}

/// The first earlier verdict for the PR that saw a manifest: its commit, paths and digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub id: i64,
    pub commit: String,
    pub paths: Value,
    pub digest: String,
}

/// What the gate needs from `state.db`: whether a failed `ci_completed` is recorded at a commit.
pub type FailedAt<'a> = &'a dyn Fn(&str) -> Result<bool, Reject>;

/// The git and CI checks of the gate, `base` and `head` being commit ids in `repo`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    failed_at: FailedAt,
    v: &mut Verdict,
) -> Result<(), Reject> {
    evaluate_designed(repo, base, head, slug, pin, ci, failed_at, &[], v)
}

/// `evaluate`, with the person's yes to entries of the task that name paths in `edits_tests`
/// (`designed`: id, paths). Issue 1169 (design-tests-approval.md section 7): condition (a) does
/// not refuse the task's own declared test those entries name (`check_protected_held`); the
/// paths lifted and the entries that named them are `v.declared_designed`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_designed(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    failed_at: FailedAt,
    designed: &[(i64, Vec<String>)],
    v: &mut Verdict,
) -> Result<(), Reject> {
    evaluate_unproven(
        repo,
        base,
        head,
        slug,
        pin,
        ci,
        failed_at,
        &|_| false,
        designed,
        v,
    )
}

/// Issue 2329: the verdict of a test commit whose CI did not fail and that may go on without the
/// test-first proof (`door::unproven_heads`). Never `passed`: the door lets it through under both
/// merge approval modes with a warning, so that only the person's key lands it.
pub const CI_NOT_FAILED: &str = "ci_not_failed";

/// `evaluate_designed`, with `unproven`: whether a test commit's CI did not fail and it may go on
/// without the test-first proof (Issue 2329). Where the gate would refuse for no failed CI run at
/// the test commit, or would pass by the repository's own acceptance check while no failed run is
/// recorded there, such a test commit gives `ci_not_failed` instead. Conditions (a) and the
/// commit order are judged first as ever, and a failed run at the test commit, when one is
/// recorded, is judged as ever.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_unproven(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    failed_at: FailedAt,
    unproven: &dyn Fn(&str) -> bool,
    designed: &[(i64, Vec<String>)],
    v: &mut Verdict,
) -> Result<(), Reject> {
    let not_failed = |v: &mut Verdict, msha: &str, also: &str| {
        v.result = CI_NOT_FAILED.into();
        v.reason = format!(
            "CI did not fail at the test commit {}: the test was not shown to fail first{also}",
            &msha[..msha.len().min(12)]
        );
    };
    let Some((msha, manifest)) = manifest_of(repo, base, head, pin, v)? else {
        v.result = "no_manifest".into();
        v.reason = format!("no commit in base..head has an {TRAILER} trailer");
        return Ok(());
    };
    let approved: BTreeSet<String> = designed.iter().flat_map(|(_, l)| l.clone()).collect();
    let (merged, lifted) = check_protected_held(
        repo,
        &msha,
        base,
        head,
        &manifest,
        &BTreeSet::new(),
        &approved,
    )
    .inspect_err(|e| v.protected_path = e.0.starts_with(PROTECTED_CHANGED))?;
    v.merged_tests = merged;
    // Issue 2401: condition (a) ran rule 2 on the test commit, so its build values are judged.
    v.build = build_declared(repo, &msha)?;
    if !lifted.is_empty() {
        let ids: Vec<i64> = designed
            .iter()
            .filter(|(_, l)| lifted.iter().any(|p| l.contains(p)))
            .map(|(id, _)| *id)
            .collect();
        v.declared_designed = Some((lifted, ids));
    }
    check_first(repo, &msha, base, head)?;
    let check = repo_check_from_with(repo, base, &v.door)?;
    // The job behind the name is the base's: neither the PR nor an older branch point may swap in
    // another one.
    if let Some((check, named_in)) = &check
        && workflows(repo, base)? == workflows(repo, head)?
    {
        let at_head: Vec<String> = ci
            .check_runs(slug, head)?
            .into_iter()
            .filter(|(k, _)| &k.1 == check)
            .map(|(_, c)| c)
            .collect();
        if !at_head.is_empty() && at_head.iter().all(|c| c == "success") {
            if unproven(&msha) && !failed_at(&msha)? {
                not_failed(
                    v,
                    &msha,
                    &format!(
                        " (the repository's acceptance check {check:?} succeeded at head {})",
                        &head[..12]
                    ),
                );
                return Ok(());
            }
            v.result = "passed".into();
            v.reason = format!(
                "the repository's acceptance check {check:?} ({named_in} at base) succeeded at head {}",
                &head[..12]
            );
            return Ok(());
        }
    }
    if !failed_at(&msha)? {
        if unproven(&msha) {
            not_failed(v, &msha, "");
            return Ok(());
        }
        return reject(format!(
            "no failed CI run recorded at the test commit {}: push the test commit alone first, record it with the pr tool and let CI fail on it",
            &msha[..12]
        ));
    }
    let (at_m, at_head) = (ci.check_runs(slug, &msha)?, ci.check_runs(slug, head)?);
    let flipped: Vec<&(i64, String, i64)> = at_m
        .iter()
        .filter(|(k, c)| *c == "failure" && at_head.get(*k).map(String::as_str) == Some("success"))
        .map(|(k, _)| k)
        .collect();
    if flipped.is_empty() {
        return reject(format!(
            "no CI job failed at the test commit and succeeded at head (test commit: {at_m:?}, head: {at_head:?})"
        ));
    }
    let (bases_m, bases_head) = (ci.run_bases(slug, &msha)?, ci.run_bases(slug, head)?);
    if bases_m.len() != 1 || bases_m != bases_head {
        return reject(format!(
            "the CI runs at the test commit and at head are not on one known base (different bases or unknown: {bases_m:?} vs {bases_head:?}): push the test commit alone again on the current base"
        ));
    }
    let jobs: Vec<&str> = flipped.iter().map(|k| k.1.as_str()).collect();
    v.result = "passed".into();
    v.reason = format!(
        "CI job(s) {} failed at the test commit {} and succeeded at head, on base {}",
        jobs.join(", "),
        &msha[..12],
        &bases_m.iter().next().map_or("", |b| &b[..b.len().min(12)])
    );
    Ok(())
}

/// What `without_ci` found.
pub enum WithoutCi {
    /// The first condition that does not hold.
    No(String),
    /// No workflow, and nothing on GitHub (Issue 1530).
    Plain,
    /// Issue 1539: every workflow starts only once a change is in (`publishes_on_push`): each as
    /// `<path> at <id>`.
    Publishing(Vec<String>),
}

/// Issue 1530: the conditions of a repository without CI that git and GitHub answer, in the
/// order of the design: the head holds `.github/workflows/` as the base (fetched now) does, and
/// each file there starts only on a push to `branch` and by hand (`publishes_on_push`, Issue
/// 1539); GitHub shows no check run, status or unfinished workflow run at the head, and at the
/// base's tip nothing (no workflow) or only GitHub Actions' check runs and runs of those files,
/// finished or not; no required check (`required`, read from `state.db`, says why when there is
/// one); and no commit of the branch declares a test, nor did an earlier verdict pin one (`pin`).
/// A read of GitHub that failed is an error with `ci.unavailable` set.
#[allow(clippy::too_many_arguments)]
pub fn without_ci(
    repo: &Path,
    base: &str,
    head: &str,
    branch: &str,
    slug: &str,
    required: Option<String>,
    pin: Option<&Pin>,
    ci: &mut Ci,
) -> Result<WithoutCi, Reject> {
    let files = workflows(repo, base)?;
    if workflows(repo, head)? != files {
        return Ok(WithoutCi::No(format!(
            "the head does not hold the files under {WORKFLOWS} as the base does"
        )));
    }
    let mut publishing = Vec::new();
    for (path, (mode, id)) in &files {
        let workflow = path
            .strip_prefix(WORKFLOWS)
            .is_some_and(|n| !n.contains('/') && (n.ends_with(".yml") || n.ends_with(".yaml")));
        if !workflow
            || !["100644", "100755"].contains(&mode.as_str())
            || !publishes_on_push(&git(repo, &["cat-file", "blob", id])?, branch)
        {
            return Ok(WithoutCi::No(format!(
                "{path} may check a change before it lands"
            )));
        }
        publishing.push(format!("{path} at {}", &id[..id.len().min(12)]));
    }
    let (surface, going) = ci.head_surface(slug, head)?;
    if going || !surface.is_empty() {
        return Ok(WithoutCi::No(
            "GitHub shows a check, a status or an unfinished workflow run at the head".into(),
        ));
    }
    let (surface, going) = ci.head_surface(slug, base)?;
    let shown = if files.is_empty() {
        going || !surface.is_empty()
    } else {
        // A commit status has no app.
        surface
            .iter()
            .any(|e| e["app"].as_str() != Some("github-actions"))
            || ci
                .run_paths(slug, base)?
                .iter()
                .any(|p| !files.contains_key(p))
    };
    if shown {
        return Ok(WithoutCi::No(
            "GitHub shows a check, a status or an unfinished workflow run at the base's tip".into(),
        ));
    }
    if let Some(why) = required {
        return Ok(WithoutCi::No(why));
    }
    if find_manifest(repo, base, head)?.is_some() {
        return Ok(WithoutCi::No(
            "a commit of the branch declares a test".into(),
        ));
    }
    if let Some(p) = pin {
        return Ok(WithoutCi::No(format!(
            "an earlier verdict pinned a test commit ({})",
            &p.commit[..p.commit.len().min(12)]
        )));
    }
    Ok(if publishing.is_empty() {
        WithoutCi::Plain
    } else {
        WithoutCi::Publishing(publishing)
    })
}

/// Issue 1539: whether a workflow's `on:` has the one accepted form, a push to `branch` alone
/// and, optionally, `workflow_dispatch`. No YAML is parsed: after blank and comment-only lines
/// are dropped, every line at column 0 is a plain `key:`, exactly one of them has the key `on`
/// and is `on:`, and its block matches line for line. Anything else is not read, and so may check
/// a change.
pub(super) fn publishes_on_push(text: &str, branch: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
    // Other line breaks of YAML, and what was not UTF-8.
    if branch.is_empty()
        || !branch.chars().all(plain)
        || text.contains(['\u{85}', '\u{2028}', '\u{2029}', '\u{fffd}'])
    {
        return false;
    }
    let mut lines = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.contains('\r') {
            return false;
        }
        let word = line.trim_start();
        if !word.is_empty() && !word.starts_with('#') {
            lines.push(line.trim_end_matches(' '));
        }
    }
    let key = |l: &str| -> Option<String> {
        let (key, rest) = l.split_once(':')?;
        let named = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
        (named && (rest.is_empty() || rest.starts_with(' '))).then(|| key.to_string())
    };
    let mut on = Vec::new();
    for (i, l) in lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.starts_with(' '))
    {
        match key(l) {
            Some(k) if k == "on" => on.push(i),
            Some(_) => {}
            None => return false,
        }
    }
    let [at] = on.as_slice() else {
        return false;
    };
    if lines[*at] != "on:" {
        return false;
    }
    let indent = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let names = |v: &str| v == branch || v == format!("\"{branch}\"") || v == format!("'{branch}'");
    let block: Vec<&str> = lines[at + 1..]
        .iter()
        .take_while(|l| l.starts_with(' '))
        .copied()
        .collect();
    let Some(first) = block.first().map(|l| indent(l)) else {
        return false;
    };
    let (mut push, mut by_hand, mut i) = (false, false, 0);
    while let Some(l) = block.get(i) {
        if indent(l) != first {
            return false;
        }
        match &l[first..] {
            "workflow_dispatch:" if !by_hand => {
                by_hand = true;
                i += 1;
            }
            "push:" if !push => {
                push = true;
                let Some(filter) = block.get(i + 1).filter(|f| indent(f) > first) else {
                    return false;
                };
                let depth = indent(filter);
                match filter[depth..].strip_prefix("branches:") {
                    Some("") => {
                        let item = block.get(i + 2).filter(|v| indent(v) >= depth);
                        if !item
                            .is_some_and(|v| v[indent(v)..].strip_prefix("- ").is_some_and(names))
                        {
                            return false;
                        }
                        i += 3;
                    }
                    Some(list) => {
                        let one = list.strip_prefix(" [").and_then(|v| v.strip_suffix(']'));
                        if !one.is_some_and(names) {
                            return false;
                        }
                        i += 2;
                    }
                    None => return false,
                }
            }
            _ => return false,
        }
    }
    push
}

/// The entries of `.github/workflows/` at `sha`.
fn workflows(repo: &Path, sha: &str) -> Result<Tree, Reject> {
    Ok(tree(repo, sha)?
        .into_iter()
        .filter(|(p, _)| p.starts_with(WORKFLOWS))
        .collect())
}

/// The text of each line the acceptance checker printed in a downloaded job log, after
/// `acceptance-check: ` (Issue 591, 4.1): a byte order mark at the start and a `\r` at a line's
/// end are dropped, each line loses exactly one leading runner timestamp (RFC 3339, ending in
/// `Z`) and the one space after it, and a line without one is not read. Only a line that then
/// starts with `acceptance-check: ` at column 0 is the checker's: an indented line is the output
/// of a test.
pub(crate) fn checker_lines(log: &str) -> impl Iterator<Item = &str> {
    let log = log.strip_prefix('\u{feff}').unwrap_or(log);
    log.split('\n').filter_map(|raw| {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let (stamp, rest) = line.split_once(' ')?;
        if !stamp.ends_with('Z') || super::prwatch::parse_time(stamp).is_none() {
            return None;
        }
        rest.strip_prefix("acceptance-check: ")
    })
}

/// The test commit and its declared paths, recorded in `v` with their digest and held to the
/// pin; `None` when no commit declares a test and the PR has no pin.
fn manifest_of(
    repo: &Path,
    base: &str,
    head: &str,
    pin: Option<&Pin>,
    v: &mut Verdict,
) -> Result<Option<(String, Vec<String>)>, Reject> {
    if let Some(sha) = build_outside(repo, base, head)? {
        return reject(build_outside_words(&sha));
    }
    let Some((msha, manifest)) = find_manifest(repo, base, head)? else {
        if let Some(p) = pin {
            return reject(format!(
                "no commit declares {TRAILER} any more, but this PR had one ({}) when the gate first saw it: the test commit was removed - ask the person",
                &p.commit[..p.commit.len().min(12)]
            ));
        }
        return Ok(None);
    };
    let digest = manifest_digest(repo, &msha, &manifest)?;
    v.manifest_commit = Some(msha.clone());
    v.paths = manifest.clone();
    v.manifest_digest = Some(digest.clone());
    if let Some(p) = pin
        && p.digest != digest
    {
        return reject(format!(
            "the test commit was rewritten since the gate first saw it ({} -> {}, paths {} -> {:?}) - ask the person",
            &p.commit[..p.commit.len().min(12)],
            &msha[..12],
            p.paths,
            manifest
        ));
    }
    Ok(Some((msha, manifest)))
}

// ---- a head whose acceptance failed by construction (Issue 591) --------------------------------

/// The acceptance checker, whose change after the test commit is an approvable kind (c).
const CHECKER_PATH: &str = "scripts/acceptance-check.sh";

/// One token of a record: bytes 0x21 to 0x7e only (docs/design/acceptance-approval.md 4.1).
fn plain_token(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The failure set the acceptance checker printed in a downloaded job log (4.1, 4.4 (1)), sorted
/// bytewise and unique. A byte order mark at the start and a `\r` at a line's end are dropped;
/// each line loses exactly one leading runner timestamp (RFC 3339, ending in `Z`) and the one
/// space after it, and a line without one is not read. Only a line that then starts with
/// `acceptance-check: ` at column 0 is the checker's: an indented line is the output of a test.
/// `acceptance-check: not approvable`, a malformed `approvable` record or no record refuses; a
/// line that starts with `approvable` and is not exactly `approvable changed <t>` or `approvable
/// ignored <t> <digits>` is malformed, the bare `approvable` included (Issue 648).
pub fn acceptance_records(log: &str) -> Result<Vec<String>, Reject> {
    let mut set = BTreeSet::new();
    for text in checker_lines(log) {
        if text == "not approvable" {
            return reject(
                "the acceptance check failed for a reason that is not approvable (acceptance-check: not approvable): the owner's lift",
            );
        }
        let Some(rest) = text.strip_prefix("approvable") else {
            continue;
        };
        // A line that starts with `approvable` is a record or malformed, the bare form included
        // (Issue 648): the checker prints no display text of that form.
        let Some(record) = rest.strip_prefix(' ') else {
            return reject(format!(
                "a malformed approvable record in the acceptance job's log: {text:?}"
            ));
        };
        let words: Vec<&str> = record.split(' ').collect();
        let ok = match words.as_slice() {
            ["changed", p] => plain_token(p),
            ["ignored", p, n] => {
                plain_token(p) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            }
            _ => false,
        };
        if !ok {
            return reject(format!(
                "a malformed approvable record in the acceptance job's log: {record:?}"
            ));
        }
        set.insert(record.to_string());
    }
    if set.is_empty() {
        return reject("no approvable record in the acceptance job's log");
    }
    Ok(set.into_iter().collect())
}

/// A Cargo test target's file as the checker's `rs_name` reads it: `tests/<name>.rs` or
/// `tests/<name>/main.rs`.
fn is_cargo_target(p: &str) -> bool {
    let Some(r) = p.strip_prefix("tests/") else {
        return false;
    };
    let name = r.strip_suffix("/main.rs").or_else(|| r.strip_suffix(".rs"));
    name.is_some_and(|n| !n.is_empty() && !n.contains('/'))
}

/// Whether the declared path `p` names a Cargo test target in the test commit's tree `t`, as the
/// checker's `classify` reads it there: a file that is a target, or a folder whose `main.rs` is
/// one (the checker then names the folder in its `ignored` record).
fn declares_cargo_target(t: &Tree, p: &str) -> bool {
    let file = |q: &str| t.get(q).is_some_and(|(mode, _)| mode.starts_with("100"));
    let main = format!("{p}/main.rs");
    (file(p) && is_cargo_target(p)) || (file(&main) && is_cargo_target(&main))
}

/// The first of the pull request's checks (`Ci::check_run_ids`), other than `check`, whose latest
/// completed run did not pass by prwatch's buckets (success, skipped and neutral pass), named
/// with its conclusion.
fn other_failed(runs: &BTreeMap<CheckKey, (String, i64)>, check: &str) -> Option<String> {
    runs.iter()
        .find(|(k, (c, _))| {
            let entry = json!({"status": "completed", "conclusion": c});
            k.1 != check && !matches!(super::prwatch::bucket(&entry), "pass" | "skipping")
        })
        .map(|(k, (c, _))| format!("{:?} ({c})", k.1))
}

/// The warning the answer carries for a head whose acceptance failed by construction.
pub fn acceptance_warning(set: &[String]) -> String {
    format!("acceptance fails by construction: {}", set.join("; "))
}

/// Whether `path` changed after the test commit `msha` as the PR's own change: it differs between
/// the test commit and head, and not only as the base changed it (`base_brought`).
fn own_change(repo: &Path, msha: &str, base: &str, head: &str, path: &str) -> Result<bool, Reject> {
    let at = |sha: &str| -> Result<Option<(String, String)>, Reject> {
        Ok(tree(repo, sha)?.remove(path))
    };
    let (pm, ph) = (at(msha)?, at(head)?);
    let (pp, pb) = (at(&format!("{msha}^"))?, at(base)?);
    let bases = merge_base_trees(repo, base, head)?;
    let entries = [pp.as_ref(), pm.as_ref(), ph.as_ref(), pb.as_ref()];
    Ok(pm != ph && !base_brought(path, entries, &bases))
}

/// Whether the check `e` of a head's surface (`Ci::head_surface`) has not finished.
fn unfinished_check(e: &Value) -> bool {
    super::prwatch::bucket(e) == "pending"
}

/// Issue 2657: whether every workflow run and check of `head` has finished, as `evaluate_failed`
/// reads them; `None` when GitHub could not be read.
pub(super) fn ci_finished(program: &str, slug: &str, head: &str) -> Option<bool> {
    let (surface, going) = Ci::new(program).head_surface(slug, head).ok()?;
    Some(!going && !surface.iter().any(unfinished_check))
}

/// The gate for a head whose repository's acceptance check failed (Issue 591,
/// docs/design/acceptance-approval.md 4.4 (1)): it allows only when that check is the one thing
/// that failed at head, nothing under `.github/` differs from the base, and the failed job's log
/// holds only approvable records, each valid by section 5 as git shows it. Condition (a) runs
/// with its refusals for exactly the `changed` records' paths held back; condition (b) is not
/// judged, so neither of its routes can stand in for the failed check. The set is
/// `v.acceptance_failures`; the person decides the landing on its warning.
pub fn evaluate_failed(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    v: &mut Verdict,
) -> Result<(), Reject> {
    let Some((msha, manifest)) = manifest_of(repo, base, head, pin, v)? else {
        return reject(format!(
            "a head whose acceptance check failed has no test commit ({TRAILER}), so no failure there is by construction: the owner's lift"
        ));
    };
    check_first(repo, &msha, base, head)?;
    let Some((check, named_in)) = repo_check_from_with(repo, base, &v.door)? else {
        return reject(format!(
            "the base names no acceptance check ({}): a failed one is not judged",
            REPO_CHECKS.join(", ")
        ));
    };
    let h12 = &head[..head.len().min(12)];
    let (surface, going) = ci.head_surface(slug, head)?;
    if going {
        v.ci_unfinished = true;
        return reject(format!(
            "a workflow run at head {h12} has not finished: ask again once CI has finished"
        ));
    }
    let name_of = |e: &Value| {
        e["name"]
            .as_str()
            .or(e["context"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    // Issue 2657: before any check that failed, whatever the order GitHub lists them in.
    if let Some(e) = surface.iter().find(|e| unfinished_check(e)) {
        v.ci_unfinished = true;
        return reject(format!(
            "the check {:?} at head {h12} has not finished: ask again once CI has finished",
            name_of(e)
        ));
    }
    let mut failed = 0;
    for e in &surface {
        let name = name_of(e);
        match (name == check, super::prwatch::bucket(e)) {
            (true, "fail") => failed += 1,
            (true, _) => {
                return reject(format!(
                    "the repository's acceptance check {check:?} did not fail at head {h12} (a run of it did not fail)"
                ));
            }
            (false, "pass" | "skipping") => {}
            (false, _) => {
                return reject(format!(
                    "another check than the acceptance check failed at head {h12}: {name:?}"
                ));
            }
        }
    }
    // The head surface reads GitHub's latest run per name, where a push run can hide a pull
    // request's: the pull request's own runs (filter=all, as condition (b) reads them) are judged
    // too. A run of them still going is a workflow run not finished, refused above.
    let selected = ci.check_run_ids(slug, head)?;
    if let Some(other) = other_failed(&selected, &check) {
        return reject(format!(
            "another check than the acceptance check failed at head {h12} in this pull request's workflow runs: {other}"
        ));
    }
    let runs: Vec<(String, i64)> = selected
        .into_iter()
        .filter(|(k, _)| k.1 == check)
        .map(|(_, r)| r)
        .collect();
    if failed == 0 || runs.is_empty() || runs.iter().any(|(c, id)| c != "failure" || *id < 0) {
        return reject(format!(
            "the repository's acceptance check {check:?} did not fail at head {h12} in this pull request's workflow runs"
        ));
    }
    let github = |sha: &str| -> Result<Tree, Reject> {
        Ok(tree(repo, sha)?
            .into_iter()
            .filter(|(p, _)| under(p, ".github"))
            .collect())
    };
    if github(base)? != github(head)? {
        return reject(format!(
            "a path under .github/ differs between the base and head {h12}: a head whose acceptance failed is judged only with .github/ as the base holds it (the workflow runs the verification): the owner's lift"
        ));
    }
    let mut set: Option<Vec<String>> = None;
    for (_, id) in &runs {
        let records = acceptance_records(&ci.job_log(slug, *id)?)?;
        if set.as_ref().is_some_and(|s| *s != records) {
            return reject(format!(
                "the failed runs of the acceptance check {check:?} at head {h12} name different failure sets"
            ));
        }
        set = Some(records);
    }
    let set = set.unwrap_or_default();
    let held = approvable_held(repo, &msha, base, head, &manifest, &set)?;
    v.merged_tests =
        check_protected_held(repo, &msha, base, head, &manifest, &held, &BTreeSet::new())?.0;
    v.build = build_declared(repo, &msha)?;
    v.result = "passed".into();
    v.reason = format!(
        "the repository's acceptance check {check:?} ({named_in} at base) failed at head {h12} by construction ({} approvable record(s)); condition (b) is not judged on this path",
        set.len()
    );
    v.acceptance_failures = set;
    Ok(())
}

/// Each record of `set` checked by section 5 of docs/design/acceptance-approval.md as git shows
/// it (the test commit `msha` and its declared paths `manifest`), and the checker's own change
/// named by a record: the paths of the `changed` records, whose condition (a) refusals are held
/// back. Shared by `evaluate_failed` and `evaluate_approved`.
fn approvable_held(
    repo: &Path,
    msha: &str,
    base: &str,
    head: &str,
    manifest: &[String],
    set: &[String],
) -> Result<BTreeSet<String>, Reject> {
    let touched = changed_by(repo, msha)?;
    let mtree = tree(repo, msha)?;
    let declared = |p: &str| manifest.iter().any(|m| under(p, m));
    let mut held = BTreeSet::new();
    for record in set {
        let words: Vec<&str> = record.split(' ').collect();
        let ok = match words.as_slice() {
            ["changed", p] => {
                *p == CHECKER_PATH
                    || ((declared(p) || touched.contains(*p))
                        && !under(p, ".github")
                        && !is_infra(p))
            }
            ["ignored", p, _] => {
                manifest.iter().any(|m| m == p) && declares_cargo_target(&mtree, p)
            }
            _ => false,
        };
        if !ok {
            return reject(format!(
                "the acceptance job's log names a record not approvable: {record:?} (checked in this order: a `changed` of {CHECKER_PATH} is approvable; another `changed` path under .github/ or of test infrastructure never is; any other `changed` path is only when the test commit declares or changed it; `ignored` only for a declared Cargo test target)"
            ));
        }
        if let ["changed", p] = words.as_slice() {
            held.insert(p.to_string());
        }
    }
    if !held.contains(CHECKER_PATH) && own_change(repo, msha, base, head, CHECKER_PATH)? {
        return reject(format!(
            "{CHECKER_PATH} changed after the test commit, but the acceptance job's log names no record of it"
        ));
    }
    Ok(held)
}

/// The gate for a head with a passed CI on which the person signed an acceptance approval (Issue
/// 592, docs/design/acceptance-approval.md 4.4 (3)): the approval `approved` (its
/// `acceptance_approved` event and pending entry) of the failure set `set`, the newest of the head.
/// It allows only by condition (b)'s first route (the base names the check, and every run of it
/// at head succeeded; the fallback of (b) is not tried), with nothing under `.github/` differing
/// from the base, every record of the set valid again by section 5, and condition (a)'s refusals
/// held back for exactly the set's `changed` paths. The door then lets the request land on that
/// one approval, or asks the person again.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_approved(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    set: &[String],
    approved: (i64, i64),
    v: &mut Verdict,
) -> Result<(), Reject> {
    let Some((msha, manifest)) = manifest_of(repo, base, head, pin, v)? else {
        v.owner_lift = true;
        return reject(format!(
            "the head the person approved has no test commit ({TRAILER}) any more: the owner's lift"
        ));
    };
    check_first(repo, &msha, base, head)?;
    let Some((check, named_in)) = repo_check_from_with(repo, base, &v.door)? else {
        return reject(format!(
            "the base names no acceptance check ({}), so the approved head cannot land on it",
            REPO_CHECKS.join(", ")
        ));
    };
    let h12 = &head[..head.len().min(12)];
    let github = |sha: &str| -> Result<Tree, Reject> {
        Ok(tree(repo, sha)?
            .into_iter()
            .filter(|(p, _)| under(p, ".github"))
            .collect())
    };
    if github(base)? != github(head)? {
        v.owner_lift = true;
        return reject(format!(
            "a path under .github/ differs between the base and head {h12}: a head landing on an acceptance approval is judged only with .github/ as the base holds it: the owner's lift"
        ));
    }
    let held = approvable_held(repo, &msha, base, head, &manifest, set)?;
    v.merged_tests =
        check_protected_held(repo, &msha, base, head, &manifest, &held, &BTreeSet::new())
            .inspect_err(|e| v.protected_path = e.0.starts_with(PROTECTED_CHANGED))?
            .0;
    v.build = build_declared(repo, &msha)?;
    let at_head: Vec<String> = ci
        .check_runs(slug, head)?
        .into_iter()
        .filter(|(k, _)| k.1 == check)
        .map(|(_, c)| c)
        .collect();
    if at_head.is_empty() || at_head.iter().any(|c| c != "success") {
        return reject(format!(
            "the repository's acceptance check {check:?} did not succeed at head {h12} ({at_head:?}): a head landing on an acceptance approval needs that check itself to pass (rerun it once the approval comment is posted)"
        ));
    }
    v.result = "passed".into();
    v.reason = format!(
        "the repository's acceptance check {check:?} ({named_in} at base) succeeded at head {h12} on the person's acceptance approval in pending {}",
        approved.1
    );
    v.acceptance_failures = set.to_vec();
    v.approved_in = Some(approved);
    Ok(())
}

/// The SHA-256 of a failure set as the approval names it (4.2): its records joined by `\n` with a
/// final `\n`.
pub fn failures_digest(set: &[String]) -> String {
    let joined: String = set.iter().map(|r| format!("{r}\n")).collect();
    Sha256::digest(joined.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The approval text the person signs (docs/design/acceptance-approval.md 4.2), byte for byte as
/// the acceptance checker rebuilds it: `repo` is GitHub's own spelling of `owner/name`.
pub fn approval_text(repo: &str, pr: i64, head: &str, set: &[String], pending: i64) -> String {
    let records: String = set.iter().map(|r| format!("{r}\n")).collect();
    format!(
        "makiba-acceptance-approval v1\nrepo {repo}\npr {pr}\nhead {head}\nfailures {}\npending {pending}\n{records}",
        failures_digest(set)
    )
}

/// Issue 2395: why makibad did not take a signed acceptance approval under `repository_mode`
/// `limits`. Each kind has fixed words: no path of the key and no output of `ssh-keygen` reaches
/// a reason, the ledger or a pending entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSigned {
    /// No file at the approval key's path.
    Missing,
    /// `ssh-keygen -y` could not give the key's public line.
    Unreadable,
    /// `ssh-keygen -Y verify` did not accept the signature, or could not run.
    NotBy,
}

impl NotSigned {
    pub fn words(self) -> &'static str {
        match self {
            NotSigned::Missing => "the person's approval key is missing",
            NotSigned::Unreadable => "the person's approval key cannot be read",
            NotSigned::NotBy => "its signature is not by the person's approval key",
        }
    }
}

/// Issue 2395: the allowed-signers line of the person's approval key (`cli::approval_key_path`),
/// read now with `ssh-keygen -y` in makibad's own process.
pub fn person_signer() -> Result<String, NotSigned> {
    let path = crate::cli::approval_key_path();
    if !path.exists() {
        return Err(NotSigned::Missing);
    }
    crate::cli::approval_signer_line(&path).map_err(|_| NotSigned::Unreadable)
}

/// Issue 2395: whether `signature` (an armored SSH signature) signs `text` in the namespace
/// `makiba-acceptance-approval` by the key of the allowed-signers line `signer`, as the
/// acceptance checker verifies it in CI: `ssh-keygen -Y verify -I makiba-owner`. Any failure,
/// of the pipes, of the run or of the verification, is `NotBy`: nothing but exit 0 is taken.
///
/// No file is written: the allowed-signers line and the signature reach `ssh-keygen` through two
/// pipes it inherits as its descriptors 3 and 4 (`-f /dev/fd/3 -s /dev/fd/4`), filled and closed
/// by makibad before the start, and the text through its standard input. No path names them, so
/// no other process can prepare or swap what is verified. Both stay far under a pipe's buffer:
/// an input past `PIPE_MOST` is not checked.
pub fn approval_signed_by(signer: &str, text: &str, signature: &str) -> Result<(), NotSigned> {
    use std::io::Write as _;
    use std::os::fd::{AsRawFd as _, OwnedFd};
    use std::os::unix::process::CommandExt as _;
    /// The most bytes put into either pipe before `ssh-keygen` starts (a pipe holds 4096 at least).
    const PIPE_MOST: usize = 4096;
    let no = |_| NotSigned::NotBy;
    let signers = format!("{signer}\n");
    let sig = if signature.ends_with('\n') {
        signature.to_string()
    } else {
        format!("{signature}\n")
    };
    if signers.len() > PIPE_MOST || sig.len() > PIPE_MOST {
        return Err(NotSigned::NotBy);
    }
    // A pipe (std's, closed on exec on every platform, macOS included); its read end, once its
    // write end wrote `body` and was closed.
    let filled = |body: &str| -> std::io::Result<OwnedFd> {
        let (read, mut write) = std::io::pipe()?;
        write.write_all(body.as_bytes())?;
        drop(write);
        Ok(OwnedFd::from(read))
    };
    let signers_in = filled(&signers).map_err(no)?;
    let sig_in = filled(&sig).map_err(no)?;
    let (a, b) = (signers_in.as_raw_fd(), sig_in.as_raw_fd());
    let mut cmd = Command::new("ssh-keygen");
    cmd.args([
        "-Y",
        "verify",
        "-f",
        "/dev/fd/3",
        "-I",
        "makiba-owner",
        "-n",
        crate::cli::APPROVAL_NAMESPACE,
        "-s",
        "/dev/fd/4",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    // SAFETY: fcntl(2) and dup2(2) are async-signal-safe and touch no memory of the parent. Each
    // read end is first copied above 4 (closed on exec), so that neither copy into 3 and 4
    // overwrites the other; dup2's copies are not closed on exec.
    unsafe {
        cmd.pre_exec(move || {
            let a2 = libc::fcntl(a, libc::F_DUPFD_CLOEXEC, 5);
            let b2 = libc::fcntl(b, libc::F_DUPFD_CLOEXEC, 5);
            if a2 == -1 || b2 == -1 || libc::dup2(a2, 3) == -1 || libc::dup2(b2, 4) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let spawned = cmd.spawn();
    drop((signers_in, sig_in));
    let mut child = spawned.map_err(no)?;
    let written = child.stdin.take().map(|mut i| i.write_all(text.as_bytes()));
    let status = child.wait().map_err(no)?;
    if status.success() && matches!(written, Some(Ok(()))) {
        Ok(())
    } else {
        Err(NotSigned::NotBy)
    }
}

/// Issue 2395: under `repository_mode` `limits`, whether the `acceptance_approved` payload `a` of
/// head `head` is taken for the failure set `set` that failed there: it approved exactly `set`,
/// its comment is the approval text makibad rebuilds (`github`'s spelling, `pr`, `head`, `set`,
/// its pending entry) then `---` and a signature, and that signature is by the person's approval
/// key read now. Its pending entry, or the words of why it is not taken.
pub fn limits_approval(
    github: &str,
    pr: i64,
    head: &str,
    set: &[String],
    a: &Value,
) -> Result<i64, String> {
    let pending = a["pending_id"].as_i64().unwrap_or_default();
    let approved: Vec<&str> = a["set"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if approved != set.iter().map(String::as_str).collect::<Vec<_>>() {
        return Err("it approved another failure set".into());
    }
    let text = approval_text(github, pr, head, set, pending);
    let signature = a["comment"]
        .as_str()
        .and_then(|c| c.strip_prefix(text.as_str()))
        .and_then(|rest| rest.strip_prefix("---\n"))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            format!(
                "its comment is not the approval text of head {} with a signature",
                &head[..head.len().min(12)]
            )
        })?;
    let signer = person_signer().map_err(|e| e.words().to_string())?;
    approval_signed_by(&signer, &text, signature).map_err(|e| e.words().to_string())?;
    Ok(pending)
}

/// `owner/name` as GitHub spells it in a pull request's url
/// (`https://github.com/<owner>/<name>/pull/<n>`), when it names `repo` (in any case) and `pr`.
pub fn github_repo_of(url: &str, repo: &str, pr: i64) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (named, n) = rest.rsplit_once("/pull/")?;
    (n == pr.to_string() && named.split('/').count() == 2 && named.eq_ignore_ascii_case(repo))
        .then(|| named.to_string())
}

// ---- the PR ------------------------------------------------------------------------------------

/// `gh pr view` of the PR: (url, base branch, head). A failed read is tried again (Issue 512) and,
/// if it still fails, is `Fault::Unavailable`; an answer that is not what was asked is
/// `Fault::Refused`.
pub fn pr_view_read(program: &str, repo: &str, pr: i64) -> Result<(String, String, String), Fault> {
    let (url, base, head, _) = view_fields(program, repo, pr, false, None)?;
    Ok((url, base, head))
}

/// `pr_view_read` with the PR's head branch too (`headRefName`, Issue 1189): what the `pr` verb
/// reads. The merge gate's read keeps its fields.
pub fn pr_view_branch_read(
    program: &str,
    repo: &str,
    pr: i64,
) -> Result<(String, String, String, String), Fault> {
    let (url, base, head, branch) = view_fields(program, repo, pr, true, None)?;
    Ok((url, base, head, branch.unwrap_or_default()))
}

/// `pr_view_branch_read`, one try; the gh child is killed when `cancel` is set (a pass's thread at
/// makibad's stop, as `fetch_with`).
pub fn pr_view_branch_with(
    program: &str,
    repo: &str,
    pr: i64,
    cancel: &AtomicBool,
) -> Result<(String, String, String, String), Fault> {
    let (url, base, head, branch) = view_fields(program, repo, pr, true, Some(cancel))?;
    Ok((url, base, head, branch.unwrap_or_default()))
}

fn view_fields(
    program: &str,
    repo: &str,
    pr: i64,
    branch: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(String, String, String, Option<String>), Fault> {
    let n = pr.to_string();
    let fields = if branch {
        "number,url,baseRefName,headRefOid,headRefName"
    } else {
        "number,url,baseRefName,headRefOid"
    };
    let args = ["pr", "view", &n, "--repo", repo, "--json", fields];
    let what = "gh pr view failed";
    let out = match cancel {
        None => with_tries(|| gh_try(program, &args, what))?,
        Some(cancel) => match gh::run_gh(program, &args, cancel) {
            Ok(out) => out,
            Err(e) => {
                let (why, _) = gh_failure(program, e);
                return Err(Fault::Unavailable(format!("{what}: {why}")));
            }
        },
    };
    let v: Value = serde_json::from_str(out.trim())
        .map_err(|e| Fault::Refused(format!("gh pr view answered no JSON: {e}")))?;
    let field = |k: &str| v[k].as_str().map(String::from);
    let head_branch = field("headRefName");
    match (field("url"), field("baseRefName"), field("headRefOid")) {
        (Some(url), Some(base), Some(head)) if !branch || head_branch.is_some() => {
            Ok((url, base, head, head_branch))
        }
        _ => Err(Fault::Refused(format!("gh pr view answered {v}"))),
    }
}

/// `pr_view_read`, either fault as a `Reject`.
pub fn pr_view(program: &str, repo: &str, pr: i64) -> Result<(String, String, String), Reject> {
    pr_view_read(program, repo, pr).map_err(Reject::from)
}

/// Fetch the PR's head and base into `clone` under `refs/makiba/gate/<repo>/<n>/`, through the
/// clone's own `origin` (Issue 198), which must name `repo`; their ids. The configured URL is
/// compared, not the one `url.<x>.insteadOf` rewrites it to; git applies the person's rewrites and
/// ssh configuration when it fetches. Nothing is fetched from an origin that names another one. A
/// failed fetch is tried again (Issue 512) and, if it still fails, is `Fault::Unavailable`.
pub fn fetch_read(
    clone: &Path,
    repo: &str,
    pr: i64,
    base_branch: &str,
) -> Result<(String, String), Fault> {
    let never = AtomicBool::new(false);
    with_tries(|| fetch_try(clone, repo, pr, base_branch, &never))
}

/// `fetch_read`, either fault as a `Reject`.
pub fn fetch(
    clone: &Path,
    repo: &str,
    pr: i64,
    base_branch: &str,
) -> Result<(String, String), Reject> {
    fetch_read(clone, repo, pr, base_branch).map_err(Reject::from)
}

/// As `fetch`, one try; the git child is killed when `cancel` is set (a pass's thread at makibad's
/// stop, Issue 461).
pub fn fetch_with(
    clone: &Path,
    repo: &str,
    pr: i64,
    base_branch: &str,
    cancel: &AtomicBool,
) -> Result<(String, String), Reject> {
    match fetch_try(clone, repo, pr, base_branch, cancel) {
        Try::Done(r) => r.map_err(Reject::from),
        Try::Again(why) => Err(Reject(why)),
    }
}

/// Issue 2351, where GitHub's pull ref lags behind the pull request's head: the tip of the PR's
/// head branch `head_branch`, fetched through the clone's own `origin` (which must name `repo`)
/// into a ref of its own under `refs/makiba/gate/<repo>/<n>/`. A failed fetch is tried again and,
/// if it still fails (a head branch of a fork is not at origin), is a `Reject`.
pub fn fetch_head_branch(
    clone: &Path,
    repo: &str,
    pr: i64,
    head_branch: &str,
) -> Result<String, Reject> {
    let never = AtomicBool::new(false);
    with_tries(|| fetch_branch_try(clone, repo, pr, head_branch, &never)).map_err(Reject::from)
}

/// Issue 2360: what a reader saw of a pull request whose pull ref at origin is not at the head it
/// judges, and that the head branch and GitHub's API did not both confirm: each value, or
/// "unread (why)" for one that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lagging {
    pub pull_ref: String,
    pub branch: String,
    pub head_branch: String,
    pub api: String,
}

impl Lagging {
    /// The values against `head`, as the `pr` verb's refusal names them (Issue 2351).
    pub fn names(&self, head: &str) -> String {
        let Lagging {
            pull_ref,
            branch,
            head_branch,
            api,
        } = self;
        format!(
            "{pull_ref} at origin's pull ref, {branch} at its head branch {head_branch}, and {api} at GitHub's API, not {head}"
        )
    }
}

/// Issue 2351, shared by every reader of a pull request's head since Issue 2360: origin's pull ref
/// is at `fetched`, not at `head`. GitHub's pull ref can lag behind the pull request's head; `head`
/// stands only when GitHub's API names it (`api_head`) and the head branch `head_branch` at origin
/// is at it too (fetched with `fetch_head_branch`, which also brings its objects into the clone).
/// With `cancel` the branch is fetched in one try, killed when it is set.
#[allow(clippy::too_many_arguments)]
pub fn branch_holds(
    clone: &Path,
    repo: &str,
    pr: i64,
    head: &str,
    fetched: &str,
    api_head: &str,
    head_branch: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), Lagging> {
    let branch = if api_head != head {
        Err(Reject(String::from("not the head GitHub's API names")))
    } else {
        match cancel {
            None => fetch_head_branch(clone, repo, pr, head_branch),
            Some(cancel) => match fetch_branch_try(clone, repo, pr, head_branch, cancel) {
                Try::Done(r) => r.map_err(Reject::from),
                Try::Again(why) => Err(Reject(why)),
            },
        }
    };
    match branch {
        Ok(tip) if tip == head => Ok(()),
        other => Err(Lagging {
            pull_ref: fetched.to_string(),
            branch: match other {
                Ok(tip) => tip,
                Err(e) => format!("unread ({})", e.0),
            },
            head_branch: head_branch.to_string(),
            api: api_head.to_string(),
        }),
    }
}

/// Issue 2360: `branch_holds` for a reader that has not read the pull request's head branch: the
/// API's `headRefOid` and `headRefName` are read now (after the fetch that found `fetched`), with
/// tries, or in one try killed at `cancel`. A read that fails answers every value it could not
/// read as "unread (why)".
pub fn past_lagging_pull_ref(
    clone: &Path,
    program: &str,
    repo: &str,
    pr: i64,
    head: &str,
    fetched: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), Lagging> {
    let read = match cancel {
        None => pr_view_branch_read(program, repo, pr),
        Some(cancel) => pr_view_branch_with(program, repo, pr, cancel),
    };
    match read {
        Ok((_, _, api_head, head_branch)) => branch_holds(
            clone,
            repo,
            pr,
            head,
            fetched,
            &api_head,
            &head_branch,
            cancel,
        ),
        Err(Fault::Refused(why) | Fault::Unavailable(why)) => {
            let unread = format!("unread ({why})");
            Err(Lagging {
                pull_ref: fetched.to_string(),
                branch: unread.clone(),
                head_branch: String::from("(unread)"),
                api: unread,
            })
        }
    }
}

/// One try of `fetch_head_branch`, as `fetch_try`.
fn fetch_branch_try(
    clone: &Path,
    repo: &str,
    pr: i64,
    head_branch: &str,
    cancel: &AtomicBool,
) -> Try<String> {
    let origin = match origin_of(clone, repo) {
        Ok(o) => o,
        Err(e) => return Try::Done(Err(e.into())),
    };
    let r = format!("refs/makiba/gate/{repo}/{pr}/branch");
    let fetched = gh::run_git_in(
        clone,
        &[
            "-c",
            HOOKS_OFF,
            "fetch",
            "--no-tags",
            "--quiet",
            "--refmap=",
            "origin",
            &format!("+refs/heads/{head_branch}:{r}"),
        ],
        cancel,
    );
    if let Err(e) = fetched {
        let (why, again) = gh_failure("git", e);
        let why = format!(
            "git fetch of the head branch {head_branch} through origin ({origin}) failed: {why}"
        );
        return if again {
            Try::Again(why)
        } else {
            Try::Done(Err(Fault::Unavailable(why)))
        };
    }
    Try::Done(
        git(clone, &["rev-parse", &format!("{r}^{{commit}}")])
            .map(|s| s.trim().to_string())
            .map_err(Fault::from),
    )
}

/// One try of the fetch: a refusal of the clone's origin, or a failed git fetch, which another try
/// may change.
fn fetch_try(
    clone: &Path,
    repo: &str,
    pr: i64,
    base_branch: &str,
    cancel: &AtomicBool,
) -> Try<(String, String)> {
    let origin = match origin_of(clone, repo) {
        Ok(o) => o,
        Err(e) => return Try::Done(Err(e.into())),
    };
    let r = format!("refs/makiba/gate/{repo}/{pr}");
    let fetched = gh::run_git_in(
        clone,
        &[
            "-c",
            HOOKS_OFF,
            "fetch",
            "--no-tags",
            "--quiet",
            "--refmap=",
            "origin",
            &format!("+refs/pull/{pr}/head:{r}/head"),
            &format!("+refs/heads/{base_branch}:{r}/base"),
        ],
        cancel,
    );
    if let Err(e) = fetched {
        let (why, again) = gh_failure("git", e);
        let why = format!("git fetch of the PR through origin ({origin}) failed: {why}");
        return if again {
            Try::Again(why)
        } else {
            Try::Done(Err(Fault::Unavailable(why)))
        };
    }
    let id = |end: &str| -> Result<String, Reject> {
        Ok(
            git(clone, &["rev-parse", &format!("{r}/{end}^{{commit}}")])?
                .trim()
                .to_string(),
        )
    };
    Try::Done(
        id("base")
            .and_then(|b| Ok((b, id("head")?)))
            .map_err(Fault::from),
    )
}

/// The clone's one origin URL, when it names `repo` (as configured, before `insteadOf`); the
/// gate fetches only through such an origin, so it can pass no PR of a clone without one.
pub fn origin_of(clone: &Path, repo: &str) -> Result<String, Reject> {
    let urls = git(clone, &["config", "--get-all", "remote.origin.url"]).unwrap_or_default();
    let urls: Vec<&str> = urls
        .lines()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .collect();
    let [origin] = urls[..] else {
        return reject(format!(
            "the project's clone {} has no single origin URL ({urls:?}); the gate fetches only through an origin that names {repo}",
            clone.display()
        ));
    };
    if super::triage::owner_repo_from_url(origin).as_deref() != Some(repo.to_lowercase().as_str()) {
        return reject(format!(
            "the project's clone {} has origin {origin}, which is not {repo}; the gate fetches only through an origin that names the PR's repository",
            clone.display()
        ));
    }
    Ok(origin.to_string())
}

/// The project repository of `repo` in the repositories folder: an active project whose URL, or
/// else whose clone's `origin`, names it.
pub fn clone_of(
    projects: &[(String, Option<String>)],
    repos: &Path,
    repo: &str,
) -> Option<PathBuf> {
    projects
        .iter()
        .find(|(slug, url)| {
            super::triage::repo_of(slug, url.as_deref(), repos).as_deref() == Some(repo)
        })
        .map(|(slug, _)| repos.join(slug))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::writer::{NewEvent, RunUpsert, StateWriter};

    fn writer() -> StateWriter {
        StateWriter::new(crate::db::open_in_memory().unwrap()).unwrap()
    }

    /// Issue 2395: a key made with `ssh-keygen` in `dir`, its allowed-signers line and its
    /// signature of `text`.
    fn signed(dir: &Path, text: &str) -> (String, String) {
        let key = dir.join("approval.key");
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
            .arg(&key)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let signer = crate::cli::approval_signer_line(&key).unwrap();
        (signer, crate::cli::sign_approval(&key, text).unwrap())
    }

    /// Issue 2395, diff review round 1: the check takes exactly a signature of the text by the
    /// signer's key, through the two pipes, and nothing else: another text, another key, a
    /// signature that is none, an empty signer and an input past what a pipe is filled with.
    #[test]
    fn the_approval_check_takes_only_the_signers_signature_of_the_text() {
        let keys = tempfile::tempdir().unwrap();
        let (signer, sig) = signed(keys.path(), "the text\n");
        assert_eq!(approval_signed_by(&signer, "the text\n", &sig), Ok(()));
        // The same with the armor's final newline left off.
        assert_eq!(
            approval_signed_by(&signer, "the text\n", sig.trim_end()),
            Ok(())
        );
        let no = Err(NotSigned::NotBy);
        assert_eq!(approval_signed_by(&signer, "another text\n", &sig), no);
        assert_eq!(
            approval_signed_by(&signer, "the text\n", "not a signature"),
            no
        );
        assert_eq!(approval_signed_by("", "the text\n", &sig), no);
        let other = tempfile::tempdir().unwrap();
        let (other_signer, other_sig) = signed(other.path(), "the text\n");
        assert_eq!(approval_signed_by(&signer, "the text\n", &other_sig), no);
        assert_eq!(approval_signed_by(&other_signer, "the text\n", &sig), no);
        let long = format!("{sig}{}", "A".repeat(5000));
        assert_eq!(approval_signed_by(&signer, "the text\n", &long), no);
    }

    fn event(w: &StateWriter, kind: &str, task: &str, payload: Value) {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }

    /// Issue 338, diff review round 1: an Issue lands only through a merge in the order's
    /// repository, even when the Issue's run made a pull request of another repository its current
    /// one.
    #[test]
    fn an_issue_landing_in_another_repository_is_not_the_orders() {
        let w = writer();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t332",
            project_slug: "p",
            title: Some("T"),
            status: Some("review"),
            issue_refs: Some(&["p#332"]),
            ..Default::default()
        })
        .unwrap();
        let other = json!({"repo": "o/elsewhere", "pr": 9, "head_oid": "a".repeat(40)});
        event(&w, "pr_opened", "t332", other);
        event(
            &w,
            "pr_merged",
            "t332",
            json!({"repo": "o/elsewhere", "pr": 9, "task_id": "t332"}),
        );
        let c = w.conn();
        assert!(!order_landed(c, "o/p", "issue", 332, Some("p")).unwrap());
        event(
            &w,
            "pr_opened",
            "t332",
            json!({"repo": "O/P", "pr": 10, "head_oid": "b".repeat(40)}),
        );
        event(
            &w,
            "pr_merged",
            "t332",
            json!({"repo": "O/P", "pr": 10, "task_id": "t332"}),
        );
        assert!(order_landed(c, "o/p", "issue", 332, Some("p")).unwrap());
    }
    use std::cell::Cell;
    use std::time::Duration;

    /// A simulated clock: each read takes `read_takes`, and a sleep of `d` lasts `d * stretch`.
    /// The start time of each try, and the answer.
    fn tried(
        wait: u64,
        window: u64,
        read_takes: u64,
        stretch: u32,
        answers_on: Option<usize>,
    ) -> (Vec<u64>, Result<usize, Fault>) {
        let now = Cell::new(Duration::ZERO);
        let mut starts = Vec::new();
        let r = with_tries_in(
            Duration::from_millis(wait),
            Duration::from_millis(window),
            || now.get(),
            |d| now.set(now.get() + d * stretch),
            || {
                starts.push(now.get().as_millis() as u64);
                now.set(now.get() + Duration::from_millis(read_takes));
                if answers_on == Some(starts.len()) {
                    Try::Done(Ok(starts.len()))
                } else {
                    Try::Again(format!("fail {}", starts.len()))
                }
            },
        );
        (starts, r)
    }

    /// Issue 512: a failed read is tried again up to three times; one that answers on a later try
    /// is its answer.
    #[test]
    fn a_failed_read_is_tried_again_at_most_three_times() {
        let (starts, r) = tried(5000, 60_000, 100, 1, None);
        assert_eq!(starts, [0, 5100, 10200]);
        assert_eq!(r, Err(Fault::Unavailable("fail 3 (after 3 tries)".into())));
        let (starts, r) = tried(5000, 60_000, 100, 1, Some(2));
        assert_eq!(starts, [0, 5100]);
        assert_eq!(r, Ok(2));
    }

    /// Issue 512: no try starts once the window has passed: a wait that would end after it ends
    /// the read instead.
    #[test]
    fn no_try_starts_after_the_window() {
        // A read that times out at 40 s: the wait would end at 45 s, the second read at 85 s.
        let (starts, r) = tried(5000, 60_000, 40_000, 1, None);
        assert_eq!(starts, [0, 45_000]);
        assert_eq!(r, Err(Fault::Unavailable("fail 2 (after 2 tries)".into())));
        let (starts, _) = tried(30_000, 50_000, 1, 1, None);
        assert_eq!(starts, [0, 30_001]);
    }

    /// Issue 512: a wait that lasts longer than asked (a busy or suspended host) and ends after
    /// the window starts no other try.
    #[test]
    fn a_wait_that_overshoots_the_window_starts_no_other_try() {
        let (starts, r) = tried(5000, 60_000, 100, 20, None);
        assert_eq!(starts, [0]);
        assert_eq!(r, Err(Fault::Unavailable("fail 1 (after 1 try)".into())));
    }

    /// A repository in a temporary folder; `git` runs there with no hook and a fixed author.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        run(&path, &["init", "-q", "-b", "main"]);
        (dir, path)
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success() || args.first() == Some(&"mer\x67e"),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
        for (p, text) in files {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        run(dir, &["add", "--all"]);
        run(dir, &["commit", "-q", "-m", msg]);
        run(dir, &["rev-parse", "HEAD"])
    }

    /// Issue 1103: a pull request that adds a test and moves a submodule whose `.gitmodules`
    /// says `ignore = all` is no test-only change: the gitlink is a path of its own change.
    #[test]
    fn a_submodule_revision_change_is_not_test_only() {
        let (_tmp, dir) = repo();
        let a = "1111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222";
        // An empty folder at the gitlink: an unpopulated submodule, which `git add` keeps.
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        run(
            &dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{a},lib"),
            ],
        );
        let base = commit(
            &dir,
            "base",
            &[(
                ".gitmodules",
                "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n\tignore = all\n",
            )],
        );
        commit(
            &dir,
            "test",
            &[("tests/test_a.py", "def test_a():\n    pass\n")],
        );
        let only_test = run(&dir, &["rev-parse", "HEAD"]);
        assert!(test_only(&dir, &base, &only_test));
        run(
            &dir,
            &["update-index", "--cacheinfo", &format!("160000,{b},lib")],
        );
        run(&dir, &["commit", "-q", "-m", "move lib"]);
        let head = run(&dir, &["rev-parse", "HEAD"]);
        assert!(!test_only(&dir, &base, &head));
        assert!(leaves_github(&dir, &base, &head));
    }

    /// Issue 1103: README.md plus a moved submodule that `.gitmodules` marks `ignore = all` is
    /// not docs-only (it would need no review); README.md alone is.
    #[test]
    fn a_doc_with_a_moved_ignored_submodule_is_not_docs_only() {
        let (_tmp, dir) = repo();
        let a = "1111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222";
        // An empty folder at the gitlink: an unpopulated submodule, which `git add` keeps.
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        run(
            &dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{a},lib"),
            ],
        );
        let base = commit(
            &dir,
            "base",
            &[(
                ".gitmodules",
                "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n\tignore = all\n",
            )],
        );
        let doc = commit(&dir, "doc", &[("README.md", "x\n")]);
        assert!(docs_only(&dir, &base, &doc));
        run(
            &dir,
            &["update-index", "--cacheinfo", &format!("160000,{b},lib")],
        );
        run(&dir, &["commit", "-q", "-m", "move lib"]);
        let head = run(&dir, &["rev-parse", "HEAD"]);
        assert!(!docs_only(&dir, &base, &head));
    }

    const LINES: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";

    /// The test commit changes the first line of both declared tests; the base changes the first
    /// line of `tests/a.py` (a conflict) and the last of `tests/b.py` (clean). The branch merges
    /// the base, keeping in `tests/a.py` what `git merge-tree` wrote for the conflict (its
    /// markers), and in `tests/b.py` git's clean merge. Returns (dir, test commit, base, head).
    fn conflicted() -> (tempfile::TempDir, PathBuf, String, String, String) {
        let (tmp, dir) = repo();
        commit(
            &dir,
            "base",
            &[("tests/test_a.py", LINES), ("tests/test_b.py", LINES)],
        );
        run(&dir, &["checkout", "-q", "-b", "feature"]);
        let first = LINES.replace("one", "ONE");
        let m = commit(
            &dir,
            "test\n\nAcceptance-Test: tests/test_a.py\nAcceptance-Test: tests/test_b.py",
            &[("tests/test_a.py", &first), ("tests/test_b.py", &first)],
        );
        run(&dir, &["checkout", "-q", "main"]);
        let base = commit(
            &dir,
            "base moves",
            &[
                ("tests/test_a.py", &LINES.replace("one", "uno")),
                ("tests/test_b.py", &LINES.replace("six", "SIX")),
            ],
        );
        run(&dir, &["checkout", "-q", "feature"]);
        // A merge that stops on the conflict; the conflicted file is kept as merge-tree writes it.
        run(&dir, &["mer\x67e", "-q", "--no-edit", "main"]);
        let (mt, conflicts) = merge_tree(&dir, &m, &base).unwrap();
        assert_eq!(
            conflicts.into_iter().collect::<Vec<_>>(),
            vec!["tests/test_a.py".to_string()]
        );
        let blob = &mt["tests/test_a.py"].1;
        let text = run(&dir, &["cat-file", "blob", blob]);
        std::fs::write(dir.join("tests/test_a.py"), format!("{text}\n")).unwrap();
        run(&dir, &["add", "--all"]);
        run(&dir, &["commit", "-q", "--no-edit"]);
        let head = run(&dir, &["rev-parse", "HEAD"]);
        (tmp, dir, m, base, head)
    }

    /// Diff review (Issue 513): a declared test git conflicted on stays a condition (a) refusal,
    /// even when head holds exactly the tree entry `git merge-tree` wrote for it.
    #[test]
    fn a_conflicted_declared_test_is_refused_even_as_merge_tree_wrote_it() {
        let (_tmp, dir, m, base, head) = conflicted();
        let (mt, _) = merge_tree(&dir, &m, &base).unwrap();
        assert_eq!(
            tree(&dir, &head).unwrap().get("tests/test_a.py"),
            mt.get("tests/test_a.py"),
            "head holds merge-tree's entry of the conflicted file"
        );
        let paths = vec!["tests/test_a.py".to_string(), "tests/test_b.py".to_string()];
        let why = check_protected(&dir, &m, &base, &head, &paths)
            .expect_err("a conflicted declared test is refused")
            .0;
        assert!(
            why.contains("protected paths changed after the test commit")
                && why.contains("tests/test_a.py")
                && !why.contains("tests/test_b.py"),
            "{why}"
        );
    }

    /// Diff review (Issue 513): a declared test git merged cleanly is listed in `merged_tests`
    /// while `git merge-tree` of the test commit and the base conflicted on another path (a helper
    /// the test commit changed, which head keeps as the test commit left it).
    #[test]
    fn a_clean_declared_test_beside_another_conflict_is_listed() {
        let (_tmp, dir) = repo();
        commit(
            &dir,
            "base",
            &[("tests/common/h.py", LINES), ("tests/test_b.py", LINES)],
        );
        run(&dir, &["checkout", "-q", "-b", "feature"]);
        let mine = LINES.replace("one", "ONE");
        let m = commit(
            &dir,
            "test\n\nAcceptance-Test: tests/test_b.py",
            &[("tests/common/h.py", &mine), ("tests/test_b.py", &mine)],
        );
        run(&dir, &["checkout", "-q", "main"]);
        let base = commit(
            &dir,
            "base moves",
            &[
                ("tests/common/h.py", &LINES.replace("one", "uno")),
                ("tests/test_b.py", &LINES.replace("six", "SIX")),
            ],
        );
        run(&dir, &["checkout", "-q", "feature"]);
        let (_, conflicts) = merge_tree(&dir, &m, &base).unwrap();
        assert_eq!(
            conflicts.into_iter().collect::<Vec<_>>(),
            vec!["tests/common/h.py".to_string()]
        );
        run(&dir, &["mer\x67e", "-q", "--no-edit", "main"]);
        std::fs::write(dir.join("tests/common/h.py"), &mine).unwrap();
        run(&dir, &["add", "--all"]);
        run(&dir, &["commit", "-q", "--no-edit"]);
        let head = run(&dir, &["rev-parse", "HEAD"]);
        let merged = check_protected(&dir, &m, &base, &head, &["tests/test_b.py".to_string()])
            .expect("a clean merge of the declared test is no refusal");
        assert_eq!(merged.len(), 1, "{merged:?}");
        assert_eq!(merged[0].path, "tests/test_b.py");
        let id = |rev: &str| run(&dir, &["rev-parse", &format!("{rev}:tests/test_b.py")]);
        assert_eq!(merged[0].ids, vec![id(&m), id(&base), id(&head)]);
    }

    /// Issue 591: an `ignored` record names a declared Cargo target as the checker's `classify`
    /// names it: a target file, or a declared folder whose `main.rs` is one.
    #[test]
    fn a_declared_folder_with_main_rs_is_a_cargo_target() {
        let blob = |p: &str| (p.to_string(), ("100644".to_string(), "x".to_string()));
        let t: Tree = [
            blob("tests/dir/main.rs"),
            blob("tests/dir/part.rs"),
            blob("tests/file.rs"),
            blob("tests/common/mod.rs"),
            blob("src/lib.rs"),
        ]
        .into_iter()
        .collect();
        for p in ["tests/dir", "tests/dir/main.rs", "tests/file.rs"] {
            assert!(declares_cargo_target(&t, p), "{p}");
        }
        for p in [
            "tests/common",
            "tests/dir/part.rs",
            "tests/missing.rs",
            "tests/missing",
            "src/lib.rs",
            "src",
        ] {
            assert!(!declares_cargo_target(&t, p), "{p}");
        }
    }

    /// Issue 591, diff review round 2: a pull request's own check that failed is found among its
    /// runs even when the latest run of that name at head (a push run) succeeded.
    #[test]
    fn another_failed_check_of_the_pull_request_is_found() {
        let key = |name: &str| (15368, name.to_string(), 1);
        let runs = |list: &[(&str, &str)]| -> BTreeMap<CheckKey, (String, i64)> {
            list.iter()
                .enumerate()
                .map(|(i, (n, c))| (key(n), (c.to_string(), i as i64)))
                .collect()
        };
        let ok = runs(&[
            ("acceptance", "failure"),
            ("tests", "success"),
            ("lint", "skipped"),
            ("docs", "neutral"),
        ]);
        assert_eq!(other_failed(&ok, "acceptance"), None);
        for c in ["failure", "cancelled", "timed_out", "action_required", ""] {
            let bad = runs(&[("acceptance", "failure"), ("tests", c)]);
            assert_eq!(
                other_failed(&bad, "acceptance"),
                Some(format!("\"tests\" ({c})")),
                "{c}"
            );
        }
    }

    // ---- Issue 928: the test items of a source file -------------------------------------------

    #[test]
    fn a_closing_brace_does_not_end_an_item_that_goes_on() {
        let text = "#[cfg(test)]\nconst E: i32 = { 1 }\n    + 1;\npub fn p() {}\n";
        assert_eq!(test_items(text), vec![(1, 3)]);
    }

    #[test]
    fn const_generic_braces_do_not_end_a_test_before_its_body() {
        let text = "#[test]\nfn t() -> Foo<{ N }> {\n    assert!(true);\n}\n\nfn p() {}\n";
        assert_eq!(test_items(text), vec![(1, 4)]);
    }

    #[test]
    fn a_raw_c_string_hides_its_braces() {
        let text = "#[test]\nfn t() {\n    let _ = cr#\"\" } { \"\"#;\n    assert!(x);\n}\n";
        assert_eq!(test_items(text), vec![(1, 5)]);
    }

    #[test]
    fn mismatched_brackets_fall_back_to_every_line_from_the_first_attribute() {
        let text = "fn p() {}\n#[test]\nfn t() {}\n\nfn q() { (] }\n";
        assert_eq!(test_items(text), vec![(2, usize::MAX)]);
    }

    #[test]
    fn the_next_item_and_its_doc_comment_are_not_the_test() {
        let text = "#[test]\nfn t() {\n}\n\n/// p.\npub fn p() {\n}\n";
        assert_eq!(test_items(text), vec![(1, 3)]);
    }

    #[test]
    fn a_test_statement_ends_at_its_semicolon_or_its_block() {
        let text = "fn p() {\n    #[cfg(test)]\n    let x = 1;\n    #[cfg(test)]\n    x.y()\n}\n";
        assert_eq!(test_items(text), vec![(2, 3), (4, 5)]);
    }

    #[test]
    fn a_header_over_two_lines_is_one_item() {
        let text = "#[test]\npub(crate)\nfn t() {\n    assert!(true);\n}\n\npub fn p() {}\n";
        assert_eq!(test_items(text), vec![(1, 5)]);
    }

    /// Issue 2278: every name of the one list `TEST_FOLDERS` gives a test some file under it,
    /// `tests` and `__tests__` keep their whole reach, and a path with no folder is read by its
    /// name alone.
    #[test]
    fn every_test_folder_name_holds_a_test() {
        for f in TEST_FOLDERS {
            let file = if *f == "spec" { "a_spec.rb" } else { "a.js" };
            assert!(is_test(&format!("{f}/{file}")), "{f}/{file}");
        }
        for p in ["tests/x.yaml", "a/__tests__/x.json", "a/tests/b/c.toml"] {
            assert!(is_test(p), "{p}");
        }
        for p in ["package.json", "test", "spec", "index.js", "test.js"] {
            assert!(!is_test(p), "{p}");
        }
        assert!(is_test("a_test.go"));
    }

    /// Issue 2360: a landing reader's fallback past a lagging pull ref, stopped by makibad's stop
    /// before its branch fetch, fetches nothing and names the branch unread.
    #[test]
    fn a_stopped_branch_fetch_is_unread_and_fetches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path();
        git(clone, &["init", "-q"]).unwrap();
        git(
            clone,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        )
        .unwrap();
        let (head, old) = ("a".repeat(40), "b".repeat(40));
        let stopped = AtomicBool::new(true);
        let lag = branch_holds(
            clone,
            "o/r",
            3,
            &head,
            &old,
            &head,
            "feature",
            Some(&stopped),
        )
        .unwrap_err();
        assert_eq!(lag.pull_ref, old);
        assert_eq!(lag.api, head);
        assert_eq!(lag.head_branch, "feature");
        assert!(
            lag.branch.starts_with("unread (") && lag.branch.contains("cancelled"),
            "{lag:?}"
        );
        let refs = git(clone, &["for-each-ref", "refs/makiba/"]).unwrap();
        assert_eq!(refs.trim(), "", "nothing is fetched");
        let named = lag.names(&head);
        for v in [&old, &head, &lag.branch] {
            assert!(named.contains(v.as_str()), "{named}");
        }
    }
}
