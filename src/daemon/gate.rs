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
//! (b) either the base names one check in `.github/acceptance-check`, `.github/workflows/` at head
//!     equals the base, and every run of that check at head succeeded; or before the fix the test
//!     failed: a failed `ci_completed` at M is recorded, the same CI job (app, check name, workflow)
//!     concluded `failure` at M and `success` at head, and the runs of M and of head were made
//!     against one and the same base.
//!
//! Before it, the PR's head must be the head asked for and the latest `ci_completed` of the PR must
//! be `passed` at that head. A PR without a manifest is `no_manifest`; the merge approval mode
//! decides it (`human` lets it through, `acceptance` only when the change is docs-only).
//!
//! What it does not prove: that the declared test itself ran in CI. A change outside the protected
//! paths can drop it from discovery. And it is not the bound: GitHub's branch protection is.
//!
//! Edited tests (Issue 282): a test that was there before the test commit, is not declared and
//! differs at head is reported (`edited_tests`); under `acceptance` such a pull request is refused,
//! under `human` the person is asked. A test kept outside a folder `tests` is not seen.
//!
//! Test helpers (Issue 513, docs/design/helper-fix.md option D): no rule tells a helper repaired
//! from a helper weakened, so three lists ask the person's key under either mode, each path with
//! the object ids it was judged from: `helpers_changed` (a helper the test commit left alone,
//! changed, added or deleted after it), `merged_tests` (a declared path head holds as git's clean
//! merge of the test commit and the base: no condition (a) refusal) and `base_helpers` (a helper
//! the base changed after the test commit's parent). A helper is no edited test; test
//! infrastructure stays under condition (a).
//!
//! Merge order (Issue 331, docs/design/merge-order.md): a pull request whose own changes touch
//! `landing::CHECKS` may add or tighten a check over `tests/`; `merge_order` reads, git only,
//! which other open pull requests have a test commit (whose declared tests cannot change), and the
//! door holds it while there are any.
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
//!
//! The owner's lift (Issue 682, docs/design/merge-act.md section 13): a failed head whose own
//! changes touch `.github/` is judged by `evaluate_lift` instead. It allows only a head whose
//! acceptance check failed only because the pull request changed `.github/` after its test commit:
//! every other check branch protection requires passed at head from the app it names (read with
//! `required_checks`), the failed job's log holds only the checker's own lines for that failure,
//! condition (a) holds with those paths held back, and condition (b)'s second route shows the test
//! failed first. `Verdict::lift` names what the lift takes off and puts back; the door makes it a
//! warning under both modes, and makibad's merge pass carries it out (`merge.rs`).

use super::gh::{self, GhError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

pub const TRAILER: &str = "Acceptance-Test";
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

fn is_infra(path: &str) -> bool {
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

type Tree = BTreeMap<String, (String, String)>;

/// path -> (mode, object) of every entry of the commit's tree.
fn tree(repo: &Path, sha: &str) -> Result<Tree, Reject> {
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
pub fn find_manifest(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Option<(String, Vec<String>)>, Reject> {
    let format = format!("--format=%H%x00%(trailers:key={TRAILER},valueonly,separator=%x1f)%x1e");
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
const CHECKER: &str = include_str!("../../scripts/acceptance-check.sh");

/// The paths the test commit `msha` may not change, by the rule of `scripts/acceptance-check.sh`
/// (docs/acceptance-check.md, rule 2): every path it changes that is neither under a path it
/// declares nor a test helper, sorted. The checker runs in `repo` with git hooks off.
pub fn test_commit_refusals(repo: &Path, msha: &str) -> Result<Vec<String>, Reject> {
    let (key, value) = HOOKS_OFF.split_once('=').unwrap_or((HOOKS_OFF, ""));
    let out = Command::new("bash")
        .args(["-c", CHECKER, "acceptance-check", "--test-commit", msha])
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

/// Condition (a): the protected entries are those of the manifest commit.
fn check_protected(
    repo: &Path,
    msha: &str,
    base: &str,
    head: &str,
    manifest: &[String],
) -> Result<Vec<Change>, Reject> {
    check_protected_held(repo, msha, base, head, manifest, &BTreeSet::new())
}

/// Condition (a) with its refusals for the paths of `held` held back (Issue 591: the `changed`
/// records of a head whose acceptance failed by construction); every other path as before.
fn check_protected_held(
    repo: &Path,
    msha: &str,
    base: &str,
    head: &str,
    manifest: &[String],
    held: &BTreeSet<String>,
) -> Result<Vec<Change>, Reject> {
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
            "manifest commit {short} also changes undeclared paths {undeclared:?}: declare them with {TRAILER} or move them to a later commit"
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
    let keys: BTreeSet<&String> = pm.keys().chain(ph.keys()).collect();
    let changed: Vec<&str> = keys
        .into_iter()
        .filter(|p| {
            pm.get(*p) != ph.get(*p) && !(pm.get(*p) == pp.get(*p) && ph.get(*p) == pb.get(*p))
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
    if !changed.is_empty() {
        return reject(format!(
            "protected paths changed after the test commit {short}: {changed:?} (rebase so the test commit sits on the new base if the change came from base)"
        ));
    }
    Ok(merged)
}

/// The tree `git merge-tree --write-tree a b` writes, and the paths it left in conflict. A git
/// that fails otherwise is an error.
fn merge_tree(repo: &Path, a: &str, b: &str) -> Result<(Tree, BTreeSet<String>), Reject> {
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
fn check_first(repo: &Path, msha: &str, base: &str, head: &str) -> Result<(), Reject> {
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

/// The check named in `.github/acceptance-check` at base, or `None` without the file.
fn repo_check(repo: &Path, base: &str) -> Result<Option<String>, Reject> {
    let Ok(text) = git(repo, &["show", &format!("{base}:{REPO_CHECK}")]) else {
        return Ok(None);
    };
    let names: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if names.len() != 1 {
        return reject(format!(
            "{REPO_CHECK} at base must name exactly one check, found {names:?}"
        ));
    }
    Ok(Some(names[0].to_string()))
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

/// Every path `base...head` changes is Markdown or under `docs/` (and there is at least one).
pub fn docs_only(repo: &Path, base: &str, head: &str) -> bool {
    // --no-renames: a rename lists its source, so code moved into docs/ is not docs-only.
    // ponytail: git quotes unusual names ("docs/\346..."), which fail the check -> refused.
    match git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            &format!("{base}...{head}"),
        ],
    ) {
        Ok(out) => {
            let paths: Vec<&str> = out.lines().collect();
            !paths.is_empty()
                && paths
                    .iter()
                    .all(|p| p.ends_with(".md") || p.starts_with("docs/"))
        }
        Err(_) => false,
    }
}

/// The own changes of `a` and of `b` against `base` are byte-equal (Issue 263): what each adds to
/// the merge base it has with `base`, blob ids and modes included, no text conversion, renames or
/// hidden submodule change. A join commit of the base into `a`, or a rebase, keeps them; a failed
/// git (an id the clone does not hold) is not equal.
pub fn same_changes(repo: &Path, base: &str, a: &str, b: &str) -> bool {
    let own = |x: &str| -> Option<String> {
        let mb = git(repo, &["merge-base", base, x]).ok()?;
        git(
            repo,
            &[
                "diff",
                "--binary",
                "--no-textconv",
                "--no-ext-diff",
                "--no-renames",
                "--ignore-submodules=none",
                mb.trim(),
                x,
            ],
        )
        .ok()
    };
    matches!((own(a), own(b)), (Some(x), Some(y)) if x == y)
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
        if !clean_base_merge(repo, base, c, parents)? {
            not_merges.push(c.to_string());
        }
    }
    Ok((all, not_merges))
}

/// Commit `c` with `parents` merges the base in and resolves nothing (see `after_review`).
fn clean_base_merge(repo: &Path, base: &str, c: &str, parents: &[&str]) -> Result<bool, Reject> {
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
        Some(1) => return Ok(false),
        _ => return reject(format!("git merge-tree failed for {p1} {p2}")),
    }
    let made = String::from_utf8_lossy(&out.stdout);
    let tree = git(repo, &["rev-parse", &format!("{c}^{{tree}}")])?;
    Ok(made.lines().next().map(str::trim) == Some(tree.trim()))
}

// ---- GitHub --------------------------------------------------------------------------------------

/// One JSON value per line of `gh api --paginate <path> --jq <jq>`. A failed read is tried again
/// (Issue 512) and, if it still fails, is `Fault::Unavailable`; an answer that is not JSON is
/// `Fault::Refused`.
pub fn gh_lines_read(program: &str, path: &str, jq: &str) -> Result<Vec<Value>, Fault> {
    let what = format!("cannot read {path} from GitHub");
    let out = with_tries(|| gh_try(program, &["api", "--paginate", path, "--jq", jq], &what))?;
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
        let path = format!("repos/{repo}/actions/jobs/{id}/logs");
        let what = format!("cannot read {path} from GitHub");
        let program = self.program.clone();
        let read = with_tries(|| {
            let never = AtomicBool::new(false);
            match gh::run_gh_tail(&program, &["api", &path], &never, LOG_KEEP) {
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
            ".check_runs[] | {name, status, conclusion, id, app: .app.slug, app_id: .app.id}",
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
}

/// The most of a job's log the gate reads (prwatch's `LOG_KEEP`, Issue 327).
const LOG_KEEP: usize = 4 << 20;

// ---- the verdict ---------------------------------------------------------------------------------

/// What the gate found; `result` is `passed`, `rejected` or `no_manifest`.
#[derive(Debug, Default, Clone)]
pub struct Verdict {
    pub result: String,
    pub reason: String,
    pub base: String,
    pub head: String,
    pub manifest_commit: Option<String>,
    pub paths: Vec<String>,
    pub manifest_digest: Option<String>,
    /// The tests that were there before the test commit, are not declared and differ at head
    /// (`edited_tests`); the door decides what they mean under the mode.
    pub edited_tests: Vec<String>,
    /// Issue 513 (docs/design/helper-fix.md, option D): test helpers changed after the test commit
    /// (ids at the test commit and at head), declared paths the base merged in cleanly (ids at the
    /// test commit, the base and head), and helpers the base changed after the test commit's
    /// parent (ids there and at the base). The door asks the person's key for any.
    pub helpers_changed: Vec<Change>,
    pub merged_tests: Vec<Change>,
    pub base_helpers: Vec<Change>,
    /// `git diff --stat` of those (test commit to head, test commit's parent to base), for the
    /// pending merge entry's text.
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
    /// `owner/name` as GitHub spells it in the pull request's url (`github_repo_of`), which the
    /// approval text names; `None` when the url does not name the pull request.
    pub github_repo: Option<String>,
    /// Issue 682: what the owner's lift of this head takes away and puts back
    /// (`evaluate_lift`); `None` on every other path.
    pub lift: Option<Lift>,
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

/// A test helper by the acceptance checker's classification (`is_helper` of
/// `scripts/acceptance-check.sh`): under `tests/`, neither `tests/<name>.rs`,
/// `tests/<name>/main.rs` nor a `test_*.py`.
pub fn is_helper(path: &str) -> bool {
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
    is_helper(path) && !is_infra(path)
}

/// Issue 513: the helpers the pull request changed after its test commit `msha`
/// (`helpers_changed`) and those the base changed after the test commit's parent
/// (`base_helpers`). Left out: infrastructure and paths the test commit changed; for
/// `helpers_changed` also declared paths and a helper head holds as the base does.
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
    let keys: BTreeSet<&String> = tm.keys().chain(th.keys()).collect();
    let changed: Vec<Change> = keys
        .into_iter()
        .filter(|p| mine(p) && !manifest.iter().any(|m| under(p, m)))
        .filter(|p| tm.get(*p) != th.get(*p) && th.get(*p) != tb.get(*p))
        .map(|p| Change {
            path: p.clone(),
            ids: vec![entry_id(tm.get(p)), entry_id(th.get(p))],
        })
        .collect();
    let keys: BTreeSet<&String> = tp.keys().chain(tb.keys()).collect();
    let based: Vec<Change> = keys
        .into_iter()
        .filter(|p| mine(p) && tp.get(*p) != tb.get(*p))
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

/// A file under a folder `tests`: what the gate reports when a pull request edits it without
/// declaring it. Tests kept elsewhere (inline unit tests) are not seen.
fn is_test(path: &str) -> bool {
    path.starts_with("tests/") || path.contains("/tests/")
}

/// The tests a pull request edited after its test commit (Issue 282, belt.md section 5 line 5):
/// every file under a folder `tests` that exists at `P` and is changed or gone at `head`, where
/// `P` is the parent of the test commit `msha`, or the merge base of `base` and `head` when no
/// test is declared. Left out: the declared paths and every other path the test commit changed,
/// such as a helper it extended (condition (a) holds them; Issue 361), and a file `head`
/// holds exactly as `base` does (the base brought that change, as in `check_protected`). A new
/// test is not an edited one. A moved test is reported at the path it left. With a test commit, a
/// test helper that is not infrastructure is left out too (Issue 513: `helper_changes`).
pub fn edited_tests(
    repo: &Path,
    base: &str,
    head: &str,
    msha: Option<&str>,
    manifest: &[String],
) -> Result<Vec<String>, Reject> {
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
    // Issue 513: with a test commit, a test helper is no edited test (`helper_changes` reads it).
    let helper_route = msha.is_some();
    Ok(tp
        .iter()
        .filter(|(p, _)| is_test(p) && !(helper_route && route_helper(p)))
        .filter(|(p, _)| !manifest.iter().any(|m| under(p, m)) && !by_test_commit.contains(*p))
        .filter(|(p, e)| th.get(*p) != Some(*e) && th.get(*p) != tb.get(*p))
        .map(|(p, _)| p.clone())
        .collect())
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
/// may add or tighten a check over `tests/` (`landing::CHECKS`); empty: it is not check-adding.
pub fn check_paths(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, Reject> {
    let mb = git(repo, &["merge-base", base, head])?;
    Ok(git(
        repo,
        &["diff", "--no-renames", "--name-only", "-z", mb.trim(), head],
    )?
    .split('\0')
    .filter(|p| !p.is_empty() && super::landing::is_check_path(p))
    .map(String::from)
    .collect())
}

/// An open pull request whose test commit holds a check-adding one.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub pr: i64,
    pub task: String,
    pub test_commit: String,
    pub declared: Vec<String>,
    /// Its own changes touch `landing::CHECKS` too: the two hold each other.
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
}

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
pub fn merge_order(
    program: &str,
    clone: &Path,
    repo: &str,
    base: &str,
    base_branch: &str,
    head: &str,
    others: &[(String, i64)],
) -> Result<MergeOrder, Reject> {
    let mut m = MergeOrder {
        paths: check_paths(clone, base, head)?,
        ..Default::default()
    };
    if m.paths.is_empty() {
        return Ok(m);
    }
    for (task, pr) in others {
        let read = pr_view_read(program, repo, *pr).and_then(|(_, branch, _)| {
            if branch != base_branch {
                return Ok(None);
            }
            let (b, h) = fetch_read(clone, repo, *pr, &branch)?;
            Ok(Some((find_manifest(clone, &b, &h)?, b, h)))
        });
        match read {
            Ok(Some((Some((test_commit, declared)), b, h))) => m.waits_for.push(Waiting {
                pr: *pr,
                task: task.clone(),
                test_commit,
                declared,
                check_adding: check_paths(clone, &b, &h).is_ok_and(|p| !p.is_empty()),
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
    let Some((msha, manifest)) = manifest_of(repo, base, head, pin, v)? else {
        v.result = "no_manifest".into();
        v.reason = format!("no commit in base..head has an {TRAILER} trailer");
        return Ok(());
    };
    v.merged_tests = check_protected(repo, &msha, base, head, &manifest)?;
    check_first(repo, &msha, base, head)?;
    let check = repo_check(repo, base)?;
    // The job behind the name is the base's: neither the PR nor an older branch point may swap in
    // another one.
    let workflows = |sha: &str| -> Result<Tree, Reject> {
        Ok(tree(repo, sha)?
            .into_iter()
            .filter(|(p, _)| p.starts_with(WORKFLOWS))
            .collect())
    };
    if let Some(check) = &check
        && workflows(base)? == workflows(head)?
    {
        let at_head: Vec<String> = ci
            .check_runs(slug, head)?
            .into_iter()
            .filter(|(k, _)| &k.1 == check)
            .map(|(_, c)| c)
            .collect();
        if !at_head.is_empty() && at_head.iter().all(|c| c == "success") {
            v.result = "passed".into();
            v.reason = format!(
                "the repository's acceptance check {check:?} ({REPO_CHECK} at base) succeeded at head {}",
                &head[..12]
            );
            return Ok(());
        }
    }
    v.reason = test_first(slug, &msha, head, ci, failed_at, None)?;
    v.result = "passed".into();
    Ok(())
}

/// Condition (b)'s second route, shared by `evaluate` and (Issue 682) `evaluate_lift`: a failed
/// `ci_completed` at the test commit `msha` is recorded, a CI job other than `skip` concluded
/// `failure` there and `success` at head, and the runs of both were made on one and the same
/// base. The verdict's reason.
fn test_first(
    slug: &str,
    msha: &str,
    head: &str,
    ci: &mut Ci,
    failed_at: FailedAt,
    skip: Option<&str>,
) -> Result<String, Reject> {
    if !failed_at(msha)? {
        return reject(format!(
            "no failed CI run recorded at the test commit {}: push the test commit alone first, record it with the pr tool and let CI fail on it",
            &msha[..12]
        ));
    }
    let (at_m, at_head) = (ci.check_runs(slug, msha)?, ci.check_runs(slug, head)?);
    let flipped: Vec<&(i64, String, i64)> = at_m
        .iter()
        .filter(|(k, c)| {
            *c == "failure"
                && skip != Some(k.1.as_str())
                && at_head.get(*k).map(String::as_str) == Some("success")
        })
        .map(|(k, _)| k)
        .collect();
    if flipped.is_empty() {
        return reject(format!(
            "no CI job failed at the test commit and succeeded at head (test commit: {at_m:?}, head: {at_head:?})"
        ));
    }
    let (bases_m, bases_head) = (ci.run_bases(slug, msha)?, ci.run_bases(slug, head)?);
    if bases_m.len() != 1 || bases_m != bases_head {
        return reject(format!(
            "the CI runs at the test commit and at head are not on one known base (different bases or unknown: {bases_m:?} vs {bases_head:?}): push the test commit alone again on the current base"
        ));
    }
    let jobs: Vec<&str> = flipped.iter().map(|k| k.1.as_str()).collect();
    Ok(format!(
        "CI job(s) {} failed at the test commit {} and succeeded at head, on base {}",
        jobs.join(", "),
        &msha[..12],
        &bases_m.iter().next().map_or("", |b| &b[..b.len().min(12)])
    ))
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
/// `acceptance-check: not approvable`, a malformed `approvable` record or no record refuses.
pub fn acceptance_records(log: &str) -> Result<Vec<String>, Reject> {
    let log = log.strip_prefix('\u{feff}').unwrap_or(log);
    let mut set = BTreeSet::new();
    for raw in log.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((stamp, rest)) = line.split_once(' ') else {
            continue;
        };
        if !stamp.ends_with('Z') || super::prwatch::parse_time(stamp).is_none() {
            continue;
        }
        let Some(text) = rest.strip_prefix("acceptance-check: ") else {
            continue;
        };
        if text == "not approvable" {
            return reject(
                "the acceptance check failed for a reason that is not approvable (acceptance-check: not approvable): the owner's lift",
            );
        }
        let Some(record) = text.strip_prefix("approvable ") else {
            continue;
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

/// Whether `path` changed after the test commit `msha` as the PR's own change, by condition
/// (a)'s rule: it differs between the test commit and head, and not only as the base changed it.
fn own_change(repo: &Path, msha: &str, base: &str, head: &str, path: &str) -> Result<bool, Reject> {
    let at = |sha: &str| -> Result<Option<(String, String)>, Reject> {
        Ok(tree(repo, sha)?.remove(path))
    };
    let (pm, ph) = (at(msha)?, at(head)?);
    let (pp, pb) = (at(&format!("{msha}^"))?, at(base)?);
    Ok(pm != ph && !(pm == pp && ph == pb))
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
    let Some(check) = repo_check(repo, base)? else {
        return reject(format!(
            "the base names no acceptance check ({REPO_CHECK}): a failed one is not judged"
        ));
    };
    let h12 = &head[..head.len().min(12)];
    let (runs, _) = failed_alone(ci, slug, head, &check)?;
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
    v.merged_tests = check_protected_held(repo, &msha, base, head, &manifest, &held)?;
    v.result = "passed".into();
    v.reason = format!(
        "the repository's acceptance check {check:?} ({REPO_CHECK} at base) failed at head {h12} by construction ({} approvable record(s)); condition (b) is not judged on this path",
        set.len()
    );
    v.acceptance_failures = set;
    Ok(())
}

/// What CI shows at `head` when the acceptance check `check` is the one thing that failed there
/// (shared by `evaluate_failed` and, Issue 682, `evaluate_lift`): nothing is running, every run of
/// `check` failed, and every other check passed, in the head's surface and in the pull request's
/// own workflow runs. The failed runs of `check` (conclusion, job id), the pull request's runs
/// with their (app id, name, workflow), and the surface.
#[allow(clippy::type_complexity)]
fn failed_alone(
    ci: &mut Ci,
    slug: &str,
    head: &str,
    check: &str,
) -> Result<
    (
        Vec<(String, i64)>,
        (BTreeMap<CheckKey, (String, i64)>, Vec<Value>),
    ),
    Reject,
> {
    let h12 = &head[..head.len().min(12)];
    let (surface, going) = ci.head_surface(slug, head)?;
    if going {
        return reject(format!(
            "a workflow run at head {h12} has not finished: ask again once CI has finished"
        ));
    }
    let mut failed = 0;
    for e in &surface {
        let name = e["name"]
            .as_str()
            .or(e["context"].as_str())
            .unwrap_or_default();
        match (name == check, super::prwatch::bucket(e)) {
            (_, "pending") => {
                return reject(format!(
                    "the check {name:?} at head {h12} has not finished: ask again once CI has finished"
                ));
            }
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
    if let Some(other) = other_failed(&selected, check) {
        return reject(format!(
            "another check than the acceptance check failed at head {h12} in this pull request's workflow runs: {other}"
        ));
    }
    let runs: Vec<(String, i64)> = selected
        .iter()
        .filter(|(k, _)| k.1 == check)
        .map(|(_, r)| r.clone())
        .collect();
    if failed == 0 || runs.is_empty() || runs.iter().any(|(c, id)| c != "failure" || *id < 0) {
        return reject(format!(
            "the repository's acceptance check {check:?} did not fail at head {h12} in this pull request's workflow runs"
        ));
    }
    Ok((runs, (selected, surface)))
}

// ---- the owner's lift (Issue 682, docs/design/merge-act.md section 13) --------------------------

/// What the owner's lift of a head takes away and puts back: the required `check` of `branch`,
/// whose branch protection required `before` (`required_snapshot`'s form) when the gate read it,
/// for the pull request's own `.github/` changes after the test commit (`paths`, ids at the test
/// commit and at head).
#[derive(Debug, Clone, PartialEq)]
pub struct Lift {
    pub check: String,
    pub branch: String,
    pub before: Value,
    pub paths: Vec<Change>,
    /// `git diff --stat` of those paths from the test commit to head, for the entry's text.
    pub stats: Vec<String>,
}

impl Lift {
    /// The warning the gate's answer carries for the lift (one line): the paths with their ids,
    /// the snapshot in words and its SHA-256, so that a change of any is a warning the person was
    /// not shown.
    pub fn warning(&self) -> String {
        let paths: Vec<String> = self
            .paths
            .iter()
            .map(|c| {
                format!(
                    "{} (test commit {}, head {})",
                    c.path,
                    c.ids.first().map_or("none", String::as_str),
                    c.ids.get(1).map_or("none", String::as_str)
                )
            })
            .collect();
        format!(
            "the owner's lift: acceptance fails by construction, .github/ changed after the test commit ({}); approving removes the required check {:?} of {} (required now: {}; snapshot {}) for this one landing and puts the list back",
            paths.join("; "),
            self.check,
            self.branch,
            snapshot_words(&self.before),
            snapshot_sum(&self.before)
        )
    }

    /// The lift as the pending entry and the attempt hold it.
    pub fn to_json(&self) -> Value {
        json!({
            "check": self.check, "branch": self.branch, "before": self.before,
            "paths": self.paths.iter().map(|c| json!({"path": c.path, "ids": c.ids})).collect::<Vec<_>>(),
        })
    }
}

/// The required status checks of a branch as GitHub answers them
/// (`repos/<o>/<r>/branches/<b>/protection/required_status_checks`), in one form whatever the
/// order: `{"strict": <bool>, "checks": [{"context", "app_id"}, ...]}`, the checks sorted by
/// context, then app id. A check any app may set (`app_id` null, missing, or below 0) is held as
/// `null`. `None` when the answer has not that shape.
pub fn required_snapshot(answer: &Value) -> Option<Value> {
    let strict = answer["strict"].as_bool()?;
    let mut checks: Vec<(String, Value)> = Vec::new();
    for c in answer["checks"].as_array()? {
        let context = c["context"].as_str()?.to_string();
        let app = match &c["app_id"] {
            Value::Null => Value::Null,
            Value::Number(n) if n.as_i64().is_some_and(|a| a < 0) => Value::Null,
            Value::Number(n) if n.is_i64() => Value::Number(n.clone()),
            _ => return None,
        };
        checks.push((context, app));
    }
    checks.sort_by(|a, b| {
        (a.0.as_str(), a.1.as_i64().unwrap_or(i64::MIN))
            .cmp(&(b.0.as_str(), b.1.as_i64().unwrap_or(i64::MIN)))
    });
    Some(json!({
        "strict": strict,
        "checks": checks.into_iter().map(|(c, a)| json!({"context": c, "app_id": a})).collect::<Vec<_>>(),
    }))
}

/// The snapshot without the required check `check`: what the lift sets while it lands.
pub fn without_check(before: &Value, check: &str) -> Value {
    let checks: Vec<Value> = before["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["context"].as_str() != Some(check))
        .cloned()
        .collect();
    json!({"strict": before["strict"], "checks": checks})
}

/// A snapshot in words: `strict <bool>; <context> (app <id or any>), ...`.
pub fn snapshot_words(before: &Value) -> String {
    let checks: Vec<String> = before["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let app = c["app_id"]
                .as_i64()
                .map_or("any".to_string(), |a| a.to_string());
            format!("{} (app {app})", c["context"].as_str().unwrap_or_default())
        })
        .collect();
    format!("strict {}; {}", before["strict"], checks.join(", "))
}

/// The SHA-256 of a snapshot's JSON text (its keys sorted).
pub fn snapshot_sum(before: &Value) -> String {
    Sha256::digest(before.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The path of a branch's required status checks.
pub fn required_path(slug: &str, branch: &str) -> String {
    // The branch is one path segment of the URL: every byte but the unreserved ones and `/`
    // (which GitHub's branch paths keep as it is) is percent-encoded, so `#`, `%`, `?` and the
    // like name the branch, not a fragment or a query.
    let mut b = String::new();
    for byte in branch.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            b.push(byte as char);
        } else {
            b.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("repos/{slug}/branches/{b}/protection/required_status_checks")
}

/// The body of a PATCH that sets the required checks to `snapshot` (`required_snapshot`'s form):
/// a check any app may set is sent with `app_id` -1, as GitHub's update asks for it, not null.
pub fn required_body(snapshot: &Value) -> Value {
    let checks: Vec<Value> = snapshot["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let app = c["app_id"].as_i64().map_or(json!(-1), |a| json!(a));
            json!({"context": c["context"], "app_id": app})
        })
        .collect();
    json!({"strict": snapshot["strict"], "checks": checks})
}

/// The required status checks of `branch` (`required_snapshot`), read with the gate's tries.
pub fn required_checks(program: &str, slug: &str, branch: &str) -> Result<Value, Fault> {
    let path = required_path(slug, branch);
    let what = format!("cannot read {path} from GitHub");
    let out = with_tries(|| gh_try(program, &["api", &path], &what))?;
    let v: Value = serde_json::from_str(out.trim())
        .map_err(|e| Fault::Refused(format!("{what}: no JSON ({e})")))?;
    required_snapshot(&v)
        .ok_or_else(|| Fault::Refused(format!("{what}: not the shape of required checks ({v})")))
}

/// Whether the pull request's own changes (from its merge base with `base` to `head`) touch
/// `.github/`: the door's route to `evaluate_lift` (Issue 682).
pub fn own_github_change(repo: &Path, base: &str, head: &str) -> Result<bool, Reject> {
    let mb = git(repo, &["merge-base", base, head])?;
    let mb = mb.trim();
    Ok(!git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            mb,
            head,
            "--",
            ".github",
        ],
    )?
    .trim()
    .is_empty())
}

/// The failed acceptance job's log read as a closed list (Issue 682): every line the checker
/// printed at column 0 (after the runner's timestamp, as `acceptance_records` reads them) is one
/// of its own lines for a run whose only failure is a change under `.github/` after the test
/// commit. Any other line refuses. Each declared test target (`targets`, as `declared_targets`
/// reads them from the test commit) must fail at the test commit and pass at head, no other target
/// may be named, and each declared helper (`helpers`) must be named as one. The run must have
/// ended: one `ACCEPTANCE: fail`, with no line of the checker after it, so a log cut short refuses.
fn lift_log(
    log: &str,
    targets: &BTreeSet<String>,
    declared_helpers: &BTreeSet<String>,
) -> Result<(), Reject> {
    const RULE4: &str = " changed after the test commit (";
    let log = log.strip_prefix('\u{feff}').unwrap_or(log);
    let (mut failed, mut passed, mut helpers) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut github = 0;
    let mut ended = 0;
    for raw in log.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((stamp, rest)) = line.split_once(' ') else {
            continue;
        };
        if !stamp.ends_with('Z') || super::prwatch::parse_time(stamp).is_none() {
            continue;
        }
        if let Some(verdict) = rest.strip_prefix("ACCEPTANCE: ") {
            if verdict != "fail" {
                return reject(format!(
                    "the acceptance job's log ends its run with ACCEPTANCE: {verdict}, not fail"
                ));
            }
            ended += 1;
            continue;
        }
        let Some(text) = rest.strip_prefix("acceptance-check: ") else {
            continue;
        };
        if ended > 0 {
            return reject(format!(
                "the acceptance job's log has a line of the checker after its ACCEPTANCE: fail: {text:?}"
            ));
        }
        if let Some(t) = text
            .strip_suffix(" fails at the test commit (expected)")
            .or_else(|| {
                text.strip_suffix(
                    " does not compile at the test commit (expected: counts as failing)",
                )
            })
        {
            failed.insert(t.to_string());
        } else if let Some(t) = text.strip_suffix(" passes at head") {
            passed.insert(t.to_string());
        } else if let Some(p) = text.strip_suffix(" is a declared test helper (protected, not run)")
        {
            helpers.insert(p.to_string());
        } else if (text.starts_with("test commit ") && text.contains(" declares: "))
            || text.starts_with("building ")
            || (text.starts_with("test helper ")
                && text.ends_with(
                    " changed after the test commit; the person accepts it at the merge",
                ))
            || text == "approvals not read: a failure is not approvable"
            || text == "not approvable"
        {
        } else if let Some((f, _)) = text.split_once(RULE4)
            && under(f, ".github")
        {
            github += 1;
        } else {
            return reject(format!(
                "the acceptance job's log has a line that is not the checker's own for a failure by a change under .github/ alone: {text:?}"
            ));
        }
    }
    if github == 0 {
        return reject(
            "the acceptance job's log names no path under .github/ changed after the test commit",
        );
    }
    if ended != 1 {
        return reject(format!(
            "the acceptance job's log has {ended} ACCEPTANCE: lines, not the one that ends a whole run: a log cut short shows no declared test"
        ));
    }
    if targets.is_empty() || failed != *targets || passed != *targets {
        return reject(format!(
            "the acceptance job's log does not show each declared test target failing at the test commit and passing at head (declared: {targets:?}, failing: {failed:?}, passing: {passed:?})"
        ));
    }
    if helpers != *declared_helpers {
        return reject(format!(
            "the acceptance job's log names other declared helpers ({helpers:?}) than the test commit declares ({declared_helpers:?})"
        ));
    }
    Ok(())
}

/// The test targets and the declared helpers the acceptance checker reads from the declared paths
/// `manifest` in the test commit's tree `t`, as its `classify` does (a copy of its rules, Issue
/// 682): a file is a target when it is a Cargo test target (`tests/<name>.rs`,
/// `tests/<name>/main.rs`) or a Python test (`test_*.py` under `tests/`), else a helper when it is
/// under `tests/`; a folder holds the target of its `main.rs` (named by the folder) and every Python
/// test under it, else it is a helper when under `tests/`. Anything else refuses, as the checker
/// fails on it.
fn declared_targets(
    t: &Tree,
    manifest: &[String],
) -> Result<(BTreeSet<String>, BTreeSet<String>), Reject> {
    let is_py = |p: &str| {
        p.starts_with("tests/")
            && p.rsplit('/')
                .next()
                .is_some_and(|n| n.starts_with("test_") && n.ends_with(".py"))
    };
    let is_test_file = |p: &str| p.starts_with("tests/") && !is_py(p) && !is_cargo_target(p);
    let file = |q: &str| t.get(q).is_some_and(|(mode, _)| mode.starts_with("100"));
    let (mut targets, mut helpers) = (BTreeSet::new(), BTreeSet::new());
    for raw in manifest {
        let p = raw.trim_end_matches('/');
        if file(p) {
            if is_cargo_target(p) || is_py(p) {
                targets.insert(p.to_string());
            } else if is_test_file(p) {
                helpers.insert(p.to_string());
            } else {
                return reject(format!("the declared path {p} is not a test target"));
            }
            continue;
        }
        let inside: Vec<&String> = t.keys().filter(|k| under(k, p) && *k != p).collect();
        if inside.is_empty() {
            return reject(format!(
                "the declared path {p} does not exist at the test commit"
            ));
        }
        let main = format!("{p}/main.rs");
        let mut found = false;
        if file(&main) && is_cargo_target(&main) {
            targets.insert(p.to_string());
            found = true;
        }
        for k in inside {
            if file(k) && is_py(k) {
                targets.insert(k.clone());
                found = true;
            }
        }
        if !found {
            if is_test_file(p) {
                helpers.insert(p.to_string());
            } else {
                return reject(format!("the declared path {p} is not a test target"));
            }
        }
    }
    Ok((targets, helpers))
}

/// Whether the required check `context`, bound to the app `app` (`None`: any source), passed at
/// head: a run of that name by that app among the pull request's own workflow runs (`selected`),
/// or in the head's surface (every check run, with its app id, and every commit status, which has
/// no app and so meets only a requirement of any source).
fn required_passed(
    context: &str,
    app: Option<i64>,
    selected: &BTreeMap<CheckKey, (String, i64)>,
    surface: &[Value],
) -> bool {
    let by_run = selected.iter().any(|(k, (concl, _))| {
        k.1 == context && app.is_none_or(|a| k.0 == a) && concluded_pass(concl)
    });
    let by_surface = surface.iter().any(|e| {
        e["name"].as_str().or(e["context"].as_str()) == Some(context)
            && app.is_none_or(|a| e["app_id"].as_i64() == Some(a))
            && matches!(super::prwatch::bucket(e), "pass" | "skipping")
    });
    by_run || by_surface
}

/// Whether a check run's conclusion is a pass by prwatch's buckets.
fn concluded_pass(c: &str) -> bool {
    let entry = json!({"status": "completed", "conclusion": c});
    matches!(super::prwatch::bucket(&entry), "pass" | "skipping")
}

/// The gate for the owner's lift (Issue 682, docs/design/merge-act.md section 13): a head whose
/// repository's acceptance check failed there only because the pull request changed `.github/`
/// after its test commit. It allows only when the test commit is the first own commit and the base
/// names the check; every path under `.github/` that differs from the base is the pull request's
/// own change after the test commit; the checker is not; that check is the one thing that failed
/// at head; every other check branch protection of `branch` requires passed at head from the app
/// it names; the failed job's log holds only the checker's own lines for such a failure, each
/// declared test failing at the test commit and passing at head; condition (a) holds with those
/// `.github/` paths held back; and condition (b)'s second route shows the test failed first, at a
/// test commit whose CI ran the base's workflow. CI at head ran under the pull request's changed
/// workflow: the person reads that change in the entry. `v.lift` holds what the lift changes.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_lift(
    repo: &Path,
    base: &str,
    head: &str,
    slug: &str,
    branch: &str,
    pin: Option<&Pin>,
    ci: &mut Ci,
    failed_at: FailedAt,
    v: &mut Verdict,
) -> Result<(), Reject> {
    let Some((msha, manifest)) = manifest_of(repo, base, head, pin, v)? else {
        return reject(format!(
            "a head whose acceptance check failed has no test commit ({TRAILER}), so no failure there is by construction: the person merges it in the GitHub web UI"
        ));
    };
    check_first(repo, &msha, base, head)?;
    let Some(check) = repo_check(repo, base)? else {
        return reject(format!(
            "the base names no acceptance check ({REPO_CHECK}): a failed one is not judged"
        ));
    };
    let h12 = &head[..head.len().min(12)];
    let github = |sha: &str| -> Result<Tree, Reject> {
        Ok(tree(repo, sha)?
            .into_iter()
            .filter(|(p, _)| under(p, ".github"))
            .collect())
    };
    let (at_base, at_head) = (github(base)?, github(head)?);
    if github(&format!("{msha}^"))? != github(&msha)? {
        return reject(format!(
            "the test commit {} changes .github/: not a change after the test commit",
            &msha[..12]
        ));
    }
    let differ: BTreeSet<&String> = at_base
        .keys()
        .chain(at_head.keys())
        .filter(|p| at_base.get(*p) != at_head.get(*p))
        .collect();
    if differ.is_empty() {
        return reject(format!(
            "nothing under .github/ differs between the base and head {h12}: no owner's lift"
        ));
    }
    for p in &differ {
        if !own_change(repo, &msha, base, head, p)? {
            return reject(format!(
                "{p} under .github/ differs between the base and head {h12} but is not the pull request's own change after the test commit"
            ));
        }
    }
    if own_change(repo, &msha, base, head, CHECKER_PATH)? {
        return reject(format!(
            "{CHECKER_PATH} changed after the test commit: a second cause of the acceptance check's failure, not the owner's lift"
        ));
    }
    let (runs, (selected, surface)) = failed_alone(ci, slug, head, &check)?;
    let before = match required_checks(&ci.program, slug, branch) {
        Ok(b) => b,
        Err(Fault::Unavailable(why)) => {
            ci.unavailable = Some(why.clone());
            return reject(why);
        }
        Err(Fault::Refused(why)) => return reject(why),
    };
    let checks = before["checks"].as_array().cloned().unwrap_or_default();
    if !checks.iter().any(|c| c["context"].as_str() == Some(&check)) {
        return reject(format!(
            "branch protection of {branch} does not require the check {check:?} ({}): nothing to lift",
            snapshot_words(&before)
        ));
    }
    for c in &checks {
        let context = c["context"].as_str().unwrap_or_default();
        if context == check {
            continue;
        }
        let app = c["app_id"].as_i64().filter(|a| *a >= 0);
        if !required_passed(context, app, &selected, &surface) {
            return reject(format!(
                "the required check {context:?} (app {}) has no passed run at head {h12}",
                app.map_or("any".to_string(), |a| a.to_string())
            ));
        }
    }
    let mtree = tree(repo, &msha)?;
    let (targets, declared_helpers) = declared_targets(&mtree, &manifest)?;
    for (_, id) in &runs {
        lift_log(&ci.job_log(slug, *id)?, &targets, &declared_helpers)?;
    }
    let held: BTreeSet<String> = differ.iter().map(|p| p.to_string()).collect();
    v.merged_tests = check_protected_held(repo, &msha, base, head, &manifest, &held)?;
    let first = test_first(slug, &msha, head, ci, failed_at, Some(&check))?;
    let paths: Vec<Change> = held
        .iter()
        .map(|p| Change {
            path: p.clone(),
            ids: vec![entry_id(mtree.get(p)), entry_id(at_head.get(p))],
        })
        .collect();
    let stats = diff_stat(repo, &msha, head, &paths.iter().collect::<Vec<_>>())?;
    v.lift = Some(Lift {
        check: check.clone(),
        branch: branch.to_string(),
        before,
        paths,
        stats,
    });
    v.result = "passed".into();
    v.reason = format!(
        "the repository's acceptance check {check:?} failed at head {h12} only by the pull request's own change under .github/ after the test commit ({} path(s)); {first}; CI at this head ran under the pull request's changed workflow",
        held.len()
    );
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
                "the acceptance job's log names a record not approvable by section 5 of docs/design/acceptance-approval.md: {record:?}"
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
        return reject(format!(
            "the head the person approved has no test commit ({TRAILER}) any more: the owner's lift"
        ));
    };
    check_first(repo, &msha, base, head)?;
    let Some(check) = repo_check(repo, base)? else {
        return reject(format!(
            "the base names no acceptance check ({REPO_CHECK}), so the approved head cannot land on it"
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
        return reject(format!(
            "a path under .github/ differs between the base and head {h12}: a head landing on an acceptance approval is judged only with .github/ as the base holds it: the owner's lift"
        ));
    }
    let held = approvable_held(repo, &msha, base, head, &manifest, set)?;
    v.merged_tests = check_protected_held(repo, &msha, base, head, &manifest, &held)?;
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
        "the repository's acceptance check {check:?} ({REPO_CHECK} at base) succeeded at head {h12} on the person's acceptance approval in pending {}",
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
    let n = pr.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "--repo",
        repo,
        "--json",
        "number,url,baseRefName,headRefOid",
    ];
    let out = with_tries(|| gh_try(program, &args, "gh pr view failed"))?;
    let v: Value = serde_json::from_str(out.trim())
        .map_err(|e| Fault::Refused(format!("gh pr view answered no JSON: {e}")))?;
    let field = |k: &str| v[k].as_str().map(String::from);
    match (field("url"), field("baseRefName"), field("headRefOid")) {
        (Some(url), Some(base), Some(head)) => Ok((url, base, head)),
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
    let dir = clone.display().to_string();
    let fetched = gh::run_gh(
        "git",
        &[
            "-C",
            &dir,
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

    /// Issue 682: the lift's log must show every declared test target, read from the test commit as
    /// the checker reads it, failing first and passing at head, and the run must have ended.
    #[test]
    fn the_lift_log_shows_every_declared_target_of_a_whole_run() {
        const STAMP: &str = "2026-11-29T03:04:23.8170690Z";
        let log = |lines: &[&str]| -> String {
            lines
                .iter()
                .map(|l| format!("{STAMP} {l}\n"))
                .collect::<String>()
        };
        let blob = |p: &str| (p.to_string(), ("100644".to_string(), "x".to_string()));
        let t: Tree = [
            blob("tests/suite/test_a.py"),
            blob("tests/suite/test_b.py"),
            blob("tests/suite/data.json"),
            blob("tests/answer.rs"),
            blob("tests/common/h.rs"),
            blob("src/lib.rs"),
        ]
        .into_iter()
        .collect();
        let manifest = vec![
            "tests/suite".to_string(),
            "tests/answer.rs".to_string(),
            "tests/common/h.rs".to_string(),
        ];
        let (targets, helpers) = declared_targets(&t, &manifest).unwrap();
        assert_eq!(
            targets,
            BTreeSet::from([
                "tests/answer.rs".to_string(),
                "tests/suite/test_a.py".to_string(),
                "tests/suite/test_b.py".to_string(),
            ])
        );
        assert_eq!(helpers, BTreeSet::from(["tests/common/h.rs".to_string()]));
        assert!(declared_targets(&t, &["src/lib.rs".to_string()]).is_err());
        assert!(declared_targets(&t, &["tests/gone".to_string()]).is_err());

        let mut whole = vec![
            "acceptance-check: test commit m declares: tests/suite tests/answer.rs tests/common/h.rs",
            "acceptance-check: tests/common/h.rs is a declared test helper (protected, not run)",
        ];
        for t in [
            "tests/answer.rs",
            "tests/suite/test_a.py",
            "tests/suite/test_b.py",
        ] {
            whole.push(Box::leak(
                format!("acceptance-check: {t} fails at the test commit (expected)")
                    .into_boxed_str(),
            ));
            whole.push(Box::leak(
                format!("acceptance-check: {t} passes at head").into_boxed_str(),
            ));
        }
        whole.push(
            "acceptance-check: .github/workflows/ci.yml changed after the test commit (protected)",
        );
        whole.push("acceptance-check: not approvable");
        let mut ended = whole.clone();
        ended.push("ACCEPTANCE: fail");
        ended.push("##[error]Process completed with exit code 1.");
        assert_eq!(lift_log(&log(&ended), &targets, &helpers), Ok(()));
        // Cut short after the first of the folder's two tests: refused.
        let cut: Vec<&str> = whole
            .iter()
            .copied()
            .filter(|l| !l.contains("test_b.py"))
            .chain(["ACCEPTANCE: fail"])
            .collect();
        assert!(lift_log(&log(&cut), &targets, &helpers).is_err());
        // No end of the run: refused, though every target shows.
        assert!(lift_log(&log(&whole), &targets, &helpers).is_err());
        // A checker line after the end: refused.
        let mut after = ended.clone();
        after.push("acceptance-check: building x");
        assert!(lift_log(&log(&after), &targets, &helpers).is_err());
        // The declared helper not named: refused.
        let no_helper: Vec<&str> = ended
            .iter()
            .copied()
            .filter(|l| !l.contains("declared test helper"))
            .collect();
        assert!(lift_log(&log(&no_helper), &targets, &helpers).is_err());
    }

    /// Issue 682: a check any app may set reads as null whether GitHub answers null or -1, and is
    /// written back as -1; the branch is one encoded path segment.
    #[test]
    fn required_checks_are_read_written_and_named_in_one_form() {
        let answer = json!({"strict": true, "url": "x", "contexts": ["b", "a"], "checks": [
            {"context": "b", "app_id": -1}, {"context": "a", "app_id": 15368},
            {"context": "c", "app_id": null}]});
        let snap = required_snapshot(&answer).unwrap();
        assert_eq!(
            snap,
            json!({"strict": true, "checks": [
                {"context": "a", "app_id": 15368}, {"context": "b", "app_id": null},
                {"context": "c", "app_id": null}]})
        );
        assert_eq!(
            required_body(&snap),
            json!({"strict": true, "checks": [
                {"context": "a", "app_id": 15368}, {"context": "b", "app_id": -1},
                {"context": "c", "app_id": -1}]})
        );
        assert_eq!(required_snapshot(&required_body(&snap)).unwrap(), snap);
        assert_eq!(
            required_path("o/r", "main"),
            "repos/o/r/branches/main/protection/required_status_checks"
        );
        assert_eq!(
            required_path("o/r", "rel/1.0#a%b c?"),
            "repos/o/r/branches/rel/1.0%23a%25b%20c%3F/protection/required_status_checks"
        );
    }

    /// Issue 682: a required check is met only by a passed run of its name from the app it names,
    /// whether that run is one of the pull request's Actions workflow runs or only on the head's
    /// surface (an app outside Actions); a commit status meets only a requirement of any source.
    #[test]
    fn a_required_check_is_met_by_its_own_app_only() {
        let mut selected: BTreeMap<CheckKey, (String, i64)> = BTreeMap::new();
        selected.insert((15368, "tests".into(), 1), ("success".into(), 1));
        let surface = vec![
            json!({"name": "ext", "status": "completed", "conclusion": "success", "app_id": 999}),
            json!({"context": "legacy", "state": "success"}),
        ];
        assert!(required_passed("tests", Some(15368), &selected, &surface));
        assert!(!required_passed("tests", Some(1), &selected, &surface));
        assert!(required_passed("ext", Some(999), &selected, &surface));
        assert!(!required_passed("ext", Some(15368), &selected, &surface));
        assert!(required_passed("ext", None, &selected, &surface));
        assert!(required_passed("legacy", None, &selected, &surface));
        assert!(!required_passed("legacy", Some(999), &selected, &surface));
        let failed = vec![
            json!({"name": "ext", "status": "completed", "conclusion": "failure", "app_id": 999}),
        ];
        assert!(!required_passed(
            "ext",
            Some(999),
            &BTreeMap::new(),
            &failed
        ));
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
}
