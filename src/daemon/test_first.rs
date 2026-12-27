//! `test_first` (Issue 2876): makibad tells a worker, from the paths of its change, whether the
//! change needs a test commit, why, and what the worker does then, so that its rules need not
//! repeat the list by which the push and the merge gate judge.
//!
//! - It is made of the judgments the push and the gate make themselves: `push::branch_at_origin`,
//!   `push::needs_test_first`, `push::ci_on_pull_requests`, `setup::ci_file`,
//!   `setup::only_publishes`, and the path tests of `gate::docs_only`, `test_only`, `lists_only`
//!   and `leaves_github`. This file holds only the order in which they are asked, and the words.
//! - `test_commit` is true exactly when the first push the secretary asks for (`push::first_push`)
//!   would be held under merge_approval_mode `acceptance`, with no declared test and no reviewed
//!   `Refactor-Only` claim.
//! - It is an answer, not a permission: no push, gate, review or approval reads that it was asked.
//! - A read that fails gives no answer. The push reads such a failure as "nothing to hold", since
//!   the gate stands behind it; nothing stands behind this answer.
//!
//! The base is the default branch in the project's own clone, which no worker writes, and is not
//! fetched here. The door's lock is held during no read. The one read that connects ends after
//! `ORIGIN` (`push::branch_at_origin_within`), a caller waits `WAIT` for all of them, and a task
//! starts no second read while one is under way, for up to `HELD` (`within`).

use super::design_approval;
use super::gate::{self, Tree};
use super::{push, run_repo, setup};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// The most paths one call names.
pub const MAX_PATHS: usize = 1000;

/// How long a call waits for its reads: under the 30 s a client waits for the door.
pub const WAIT: Duration = Duration::from_secs(25);

/// How long origin may take to answer: within `WAIT`, so that the caller hears of it.
const ORIGIN: Duration = Duration::from_secs(15);

/// The most bytes of one git answer from the run's repository.
const OUT_MAX: usize = 1 << 20;

const WORKFLOWS: &str = ".github/workflows/";

const ASK_AGAIN: &str = "no answer was given: call it again, and when it is refused again, report \
                         blocked with these words";

/// Where the answer of one task is read.
pub struct At {
    /// The project's own clone, and its default branch.
    pub clone: PathBuf,
    pub default_branch: String,
    /// The branch the task is pushed as.
    pub branch: String,
    /// The run's own repository and its worktree.
    pub gitdir: PathBuf,
    pub worktree: PathBuf,
    /// The project's merge approval mode is `acceptance`.
    pub acceptance: bool,
}

/// What the base's tree shows of CI.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ci {
    None,
    PublishOnly,
    NoPullRequest,
    PullRequest,
}

impl Ci {
    fn as_str(self) -> &'static str {
        match self {
            Ci::None => "none",
            Ci::PublishOnly => "publish_only",
            Ci::NoPullRequest => "no_pull_request",
            Ci::PullRequest => "pull_request",
        }
    }

    /// The repository has no CI, as the worker's rules and the gate mean it.
    fn absent(self) -> bool {
        matches!(self, Ci::None | Ci::PublishOnly)
    }
}

/// The task reads now under way, by their run's repository: when each began.
static UNDER_WAY: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

/// How long a read that does not end keeps its task's place. The call to origin has a bound of its
/// own and a partial clone is refused (`partial`), so what is left is a disk that does not answer.
const HELD: Duration = Duration::from_secs(5 * 60);

/// `read` on a thread of its own, waited on for `wait`. The end of the wait does not stop the
/// thread, so while it runs, for up to `HELD`, no other is started for `key`: calls against a
/// stalled origin do not pile up, and none shuts its task out for good.
pub fn within<T: Send + 'static>(
    key: &Path,
    wait: Duration,
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    within_held(key, wait, HELD, read)
}

fn within_held<T: Send + 'static>(
    key: &Path,
    wait: Duration,
    held: Duration,
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    struct Slot(PathBuf, Instant);
    impl Drop for Slot {
        fn drop(&mut self) {
            let mut reads = under_way();
            // A read given up after `HELD` leaves the place of the one that followed it.
            if reads.get(&self.0) == Some(&self.1) {
                reads.remove(&self.0);
            }
        }
    }
    fn under_way() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Instant>> {
        UNDER_WAY.lock().unwrap_or_else(PoisonError::into_inner)
    }
    let now = Instant::now();
    let slot = {
        let mut reads = under_way();
        if reads
            .get(key)
            .is_some_and(|began| now.saturating_duration_since(*began) < held)
        {
            return Err(format!(
                "an earlier call of this task still reads origin; {ASK_AGAIN}"
            ));
        }
        reads.insert(key.to_path_buf(), now);
        Slot(key.to_path_buf(), now)
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let found = read();
        drop(slot);
        let _ = tx.send(found);
    });
    match rx.recv_timeout(wait) {
        Ok(found) => found.map_err(|why| format!("{why}; {ASK_AGAIN}")),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "git did not answer within {} s; {ASK_AGAIN}",
            wait.as_secs()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("the read ended without an answer; {ASK_AGAIN}"))
        }
    }
}

/// The worktree of `task` where the push serves the run, else why not: a code worktree and no open
/// rebuild, whatever the run's status (`push` in door/run_verbs.rs). So a run that makibad failed,
/// for a terminal it does not see, is answered; `keep`, which writes, refuses one.
pub fn workplace(
    c: &rusqlite::Connection,
    task: &str,
) -> rusqlite::Result<Result<PathBuf, String>> {
    use rusqlite::OptionalExtension;
    let worktree: Option<Option<String>> = c
        .query_row(
            "SELECT (SELECT worktree FROM run_launch WHERE run_id = r.id AND kind = 'code'
                     ORDER BY id DESC LIMIT 1)
             FROM runs r WHERE r.task_id = ?1",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    let Some(worktree) = worktree.flatten() else {
        return Ok(Err(format!("task {task} has no code worktree")));
    };
    if super::rebuild::open(c, task)? {
        return Ok(Err(format!(
            "a rebuild of task {task} is open: its workplace is being made again"
        )));
    }
    Ok(Ok(PathBuf::from(worktree)))
}

/// What a change of `paths` is answered.
pub enum Found {
    Answer(Value),
    /// A path that names a folder: only files are judged.
    Folder(String),
}

/// The answer for a change of `paths`, or why it cannot be given.
pub fn answer(at: &At, paths: &BTreeSet<String>) -> Result<Found, String> {
    if let Some(key) = partial(&at.clone)? {
        return Err(format!(
            "the project's clone is a partial clone ({key}): a read of it may fetch from origin \
             and never end"
        ));
    }
    let base = design_approval::clone_base(&at.clone, &at.default_branch).ok_or_else(|| {
        format!(
            "the default branch {} of the project's clone cannot be read",
            at.default_branch
        )
    })?;
    let tree = gate::tree(&at.clone, &base).map_err(|e| e.0)?;
    // A folder may stand where the change deletes a file of that name: the file is what is judged.
    // A path that is nowhere now may be a folder the change deletes.
    let unknown: Vec<&String> = paths
        .iter()
        .filter(|p| !tree.contains_key(*p) && !is_file(&at.worktree, p))
        .collect();
    if !unknown.is_empty() {
        let began = began(at, &base)?;
        if let Some(folder) = unknown.into_iter().find(|p| {
            !began.contains_key(*p)
                && (is_folder(&at.worktree, p) || holds(&tree, p) || holds(&began, p))
        }) {
            return Ok(Found::Folder(folder.clone()));
        }
    }
    let ci = ci(at, &base, &tree)?;
    let origin = push::branch_at_origin_within(&at.clone, &at.branch, ORIGIN);
    let at_origin = origin.map_err(|e| {
        // The push's words for what it then does say nothing here.
        let read = e.split(", so the outgoing").next().unwrap_or(&e);
        read.to_string()
    })?;
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut a = judged(at_origin, ci, &paths);
    if ["path", "no_ci", "no_pull_request_ci"].contains(&a.reason)
        && at.acceptance
        && paths.iter().any(|p| push::needs_test_first(p))
    {
        let began = began(at, &base)?;
        let edited: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|p| gate::is_test(p) && (tree.contains_key(*p) || began.contains_key(*p)))
            .collect();
        a.mix = mix(a.reason, &edited, &paths);
    }
    let mut v = json!({
        "test_commit": a.reason == "path", "reason": a.reason, "why": a.why, "next": a.next,
        "ci": ci.as_str(), "base": base,
    });
    if let Some(p) = a.path {
        v["path"] = json!(p);
    }
    if let Some(m) = a.mix {
        v["mix"] = m;
    }
    Ok(Found::Answer(v))
}

/// The setting by which git takes `clone` for a partial clone (git-config(1)): then a read of an
/// object it lacks fetches it from the promisor remote. Reading the settings reads no object.
fn partial(clone: &Path) -> Result<Option<String>, String> {
    let set = |more: &[&str]| -> Result<Vec<(String, String)>, String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(clone)
            .args(["config", "--null"])
            .args(more)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        // 1: no such setting.
        if !out.status.success() && out.status.code() != Some(1) {
            let why = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "the settings of the project's clone cannot be read ({})",
                why.trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok(text
            .split('\0')
            .filter_map(|entry| entry.split_once('\n'))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect())
    };
    let promisor = set(&["--type=bool", "--get-regexp", r"^remote\..*\.promisor$"])?;
    // The other two hold a remote's name and a filter, never a yes or no.
    let named = set(&[
        "--get-regexp",
        r"^(extensions\.partialclone|remote\..*\.partialclonefilter)$",
    ])?;
    let mut on = promisor.into_iter().filter(|(_, value)| value != "false");
    Ok(on.next().or(named.into_iter().next()).map(|(key, _)| key))
}

/// `tree` holds something under the folder `path`.
fn holds(tree: &Tree, path: &str) -> bool {
    let under = format!("{path}/");
    let next = tree.range(under.clone()..).next();
    next.is_some_and(|(p, _)| p.starts_with(&under))
}

/// `path` is there in `worktree` and is no folder.
fn is_file(worktree: &Path, path: &str) -> bool {
    let here = worktree.join(path).symlink_metadata();
    here.is_ok_and(|m| !m.is_dir())
}

/// `path` is a folder of `worktree` that holds something, and no submodule.
fn is_folder(worktree: &Path, path: &str) -> bool {
    let here = worktree.join(path);
    here.symlink_metadata().is_ok_and(|m| m.is_dir())
        && here.join(".git").symlink_metadata().is_err()
        && std::fs::read_dir(&here).is_ok_and(|mut d| d.next().is_some())
}

/// The tree of the commit the task's branch began at: the merge base of `base` and the worktree's
/// head.
fn began(at: &At, base: &str) -> Result<Tree, String> {
    let mut c = run_repo::git(&at.gitdir, &at.worktree);
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["merge-base", base, "HEAD"]);
    let never = AtomicBool::new(false);
    let ran = super::review::bounded_bytes(c, None, WAIT, &never, Some(OUT_MAX))
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !ran.ok {
        return Err(format!(
            "the commit the branch began at cannot be read ({})",
            ran.err.trim()
        ));
    }
    let start = String::from_utf8_lossy(&ran.out).trim().to_string();
    gate::tree(&at.clone, &start).map_err(|e| e.0)
}

fn ci(at: &At, base: &str, tree: &Tree) -> Result<Ci, String> {
    if !tree.keys().any(|p| setup::ci_file(p)) {
        return Ok(Ci::None);
    }
    let entries: Vec<Value> = tree
        .iter()
        .map(|(path, (mode, id))| json!({"path": path, "type": "blob", "mode": mode, "sha": id}))
        .collect();
    let listed: Vec<&Value> = entries.iter().collect();
    let publishes = setup::only_publishes(&listed, &at.default_branch, |id| {
        design_approval::git(&at.clone, &["cat-file", "blob", id])
            .map(|text| String::from_utf8_lossy(&text).into_owned())
            .ok_or_else(|| format!("the object {id} cannot be read"))
    });
    match publishes {
        None => return Err("a workflow of the base cannot be read".into()),
        Some(true) => return Ok(Ci::PublishOnly),
        Some(false) => {}
    }
    Ok(if push::ci_on_pull_requests(&at.clone, base)? {
        Ci::PullRequest
    } else {
        Ci::NoPullRequest
    })
}

struct Judged<'a> {
    reason: &'static str,
    path: Option<&'a str>,
    why: String,
    next: String,
    mix: Option<Value>,
}

/// The reason that holds first, with its words. `paths` is sorted by bytes, as git lists a change.
fn judged<'a>(at_origin: bool, ci: Ci, paths: &[&'a str]) -> Judged<'a> {
    let first = |f: &dyn Fn(&str) -> bool| paths.iter().copied().find(|p| f(p));
    let closed = first(&gate::closed_to_refactor);
    let refactor = match closed {
        None => "A change that alters no behaviour goes by the rules' Refactor-Only line instead."
            .to_string(),
        Some(p) => format!(
            "The rules' Refactor-Only line is closed to this change: it touches {p}, and nothing \
             under .github/ or .makiba/ may go by it."
        ),
    };
    // What a change that needs a test commit does: with a file under .github/ it cannot be built in
    // that order.
    let covered = first(&push::needs_test_first);
    let github = first(&|p| p.starts_with(".github/"));
    let order = match github {
        None => "follow Test first from step 1".to_string(),
        Some(github) => {
            let both: Vec<&str> = covered.into_iter().chain([github]).collect();
            format!(
                "report blocked before your first commit, naming {}: a branch may change .github/ \
                 neither in its test commit nor after it, so the change of .github/ goes first, \
                 as a change of its own",
                both.join(" and ")
            )
        }
    };
    let mut path = None;
    let (reason, why, mut next) = if at_origin {
        (
            "at_origin",
            "The task's branch is already at origin.".to_string(),
            "Make no new test commit: go on with the branch, and never rebase it.".to_string(),
        )
    } else if let Some(p) = first(&|p| ci.absent() && p.starts_with(WORKFLOWS)) {
        path = Some(p);
        (
            "changes_ci",
            format!("The repository has no CI, and the change touches {p}."),
            format!(
                "Report blocked before your first commit, naming {p}: the merge gate takes a \
                 repository as one without CI only while the files under {WORKFLOWS} stay as the \
                 base has them."
            ),
        )
    } else if gate::only_docs(paths) {
        let mut next = "Commit with no test commit.".to_string();
        path = first(&unusual);
        if let Some(p) = path {
            next.push_str(&format!(
                " The merge gate may not read the name {p:?} as a document's, and the landing may \
                 then be the person's: say so in your done report."
            ));
        }
        (
            "documents",
            "The change is only Markdown or files under docs/.".to_string(),
            next,
        )
    } else if gate::only_tests(paths) {
        (
            "tests",
            "The change is only tests, with or without documents, and leaves the test setup alone."
                .to_string(),
            "Commit with no test commit. An existing test you change or delete still needs the \
             yes you ask for first."
                .to_string(),
        )
    } else if let Some(lists) = gate::only_lists(paths) {
        (
            "lists",
            format!(
                "The change is only makiba's own lists ({}), with or without documents; no CI \
                 runs them.",
                lists.join(", ")
            ),
            "Commit with no test commit, once a file under .github/ has the yes you ask for \
             first. Under merge_approval_mode acceptance the landing is the person's entry."
                .to_string(),
        )
    } else if ci.absent() {
        (
            "no_ci",
            "The repository's default branch has no CI that checks a change.".to_string(),
            format!(
                "The test, where one fits, goes with the change, and no commit carries \
                 Acceptance-Test; but where your brief says the repository has CI, {order}. \
                 makibad's own push may hand the branch to the secretary for having no declared \
                 test: that asks nothing of you."
            ),
        )
    } else if ci == Ci::NoPullRequest {
        (
            "no_pull_request_ci",
            "The repository has CI files, but makibad read no workflow that runs on pull \
             requests; it reads only the plain spellings of on:, and no other CI service's file."
                .to_string(),
            format!(
                "Read the CI files yourself. Where CI does run on pull requests, {order}; where it \
                 does not, no CI would judge a test commit: report blocked before your first \
                 commit. {refactor}"
            ),
        )
    } else if let Some(p) = covered {
        path = Some(p);
        let order = order[..1].to_uppercase() + &order[1..];
        (
            "path",
            format!("A test could cover {p}."),
            format!("{order}. {refactor}"),
        )
    } else {
        path = first(&|p| !gate::is_doc(p) && (!gate::is_test(p) || gate::is_infra(p)));
        let p = path.unwrap_or_default();
        let blocked = format!(
            "report blocked before your first commit, naming {p}: the push lets the change go, \
             but the merge gate lands it by itself under none of its kinds."
        );
        let next = if closed.is_some() {
            format!("Whatever it alters, {blocked} {refactor}")
        } else {
            format!("{refactor} Otherwise {blocked}")
        };
        (
            "not_covered",
            format!("No test is asked for, but {p} keeps it from being documents or tests alone."),
            next,
        )
    };
    if ci.absent() {
        next.push_str(
            " Unless your brief says the repository has CI: run its lint yourself, and say in \
             your done report how you tried the change.",
        );
    }
    next.push_str(
        " This is an answer, not a permission: the push and the merge gate judge your commits.",
    );
    Judged {
        reason,
        path,
        why,
        next,
        mix: None,
    }
}

/// A name git may print in quotes, which `gate::docs_only` then does not read as a document's.
fn unusual(path: &str) -> bool {
    !path.is_ascii() || path.contains(|c: char| c.is_ascii_control() || c == '"' || c == '\\')
}

/// The existing tests `edited` beside a path that needs a test: what to do when the rest changes
/// only comments, which paths cannot tell.
fn mix(reason: &str, edited: &[&str], paths: &[&str]) -> Option<Value> {
    if edited.is_empty() {
        return None;
    }
    let (slice, rest): (Vec<&str>, Vec<&str>) = paths
        .iter()
        .copied()
        .partition(|p| gate::is_test(p) || gate::is_doc(p));
    let setup: Vec<&str> = if gate::only_tests(&slice) {
        Vec::new()
    } else {
        slice
            .into_iter()
            .filter(|p| gate::is_infra(p) && !gate::is_doc(p))
            .collect()
    };
    let closed: Vec<&str> = rest
        .into_iter()
        .filter(|p| gate::closed_to_refactor(p))
        .collect();
    let mut next = String::new();
    if reason != "path" {
        next.push_str(
            "Where Test first holds all the same (your brief, or the CI files, say that CI runs \
             on pull requests): ",
        );
    }
    next.push_str(
        "if the source files change only in comments, no test can fail first, and they cannot be \
         pushed as one with the edited tests under merge_approval_mode acceptance. ",
    );
    if setup.is_empty() && closed.is_empty() {
        next.push_str(
            "Cut it: this task builds the tests, with any documents and no test commit; the \
             comments leave as a later Refactor-Only change. Before your first commit report \
             blocked with the design, that slice's Issue text and every existing test file this \
             task changes or deletes (edits_tests).",
        );
    } else {
        next.push_str("No cut into tests and comments goes here: report blocked before your first commit, naming ");
        let mut why = Vec::new();
        if !setup.is_empty() {
            why.push(format!(
                "{} (test setup, which does not go without a test commit)",
                setup.join(", ")
            ));
        }
        if !closed.is_empty() {
            why.push(format!(
                "{} (which cannot leave by the Refactor-Only line)",
                closed.join(", ")
            ));
        }
        next.push_str(&why.join(" and "));
        next.push('.');
    }
    let mut v = json!({"tests": edited, "next": next});
    if !setup.is_empty() {
        v["setup"] = json!(setup);
    }
    if !closed.is_empty() {
        v["closed"] = json!(closed);
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", run_repo::HOOKS_OFF])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {err}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository that holds the files `foo` and `docs/a.md`, both as the clone and as the run's
    /// own, and its bare origin.
    fn at(root: &Path) -> At {
        let (clone, origin) = (root.join("p"), root.join("o.git"));
        std::fs::create_dir_all(clone.join("docs")).unwrap();
        git(root, &["init", "-q", "--bare", "-b", "main", "o.git"]);
        git(&clone, &["init", "-q", "-b", "main"]);
        std::fs::write(clone.join("foo"), "code\n").unwrap();
        std::fs::write(clone.join("docs/a.md"), "a\n").unwrap();
        git(&clone, &["add", "foo", "docs/a.md"]);
        git(&clone, &["commit", "-q", "-m", "first"]);
        let url = origin.to_string_lossy();
        git(&clone, &["remote", "add", "origin", &url]);
        git(&clone, &["push", "-q", "origin", "main"]);
        git(&clone, &["fetch", "-q", "origin"]);
        At {
            gitdir: clone.join(".git"),
            worktree: clone.clone(),
            clone,
            default_branch: "main".into(),
            branch: "makiba/t".into(),
            acceptance: true,
        }
    }

    fn asked(at: &At, paths: &[&str]) -> Found {
        answer(at, &paths.iter().map(|p| p.to_string()).collect()).unwrap()
    }

    /// An origin that never answers is given up and its read ended, so the next read goes.
    #[test]
    fn an_origin_that_never_answers_is_ended_at_the_bound() {
        let tmp = tempfile::tempdir().unwrap();
        let at = at(tmp.path());
        let bare = git(&at.clone, &["remote", "get-url", "origin"]);
        git(&at.clone, &["config", "protocol.ext.allow", "always"]);
        let stalls = "ext::sleep 600";
        git(&at.clone, &["remote", "set-url", "origin", stalls]);
        let read = |bound| {
            let (clone, branch) = (at.clone.clone(), at.branch.clone());
            within(&at.gitdir, Duration::from_secs(60), move || {
                push::branch_at_origin_within(&clone, &branch, bound)
            })
        };
        let began = Instant::now();
        let why = read(Duration::from_millis(500)).unwrap_err();
        assert!(why.contains("no answer within"), "{why}");
        assert!(began.elapsed() < Duration::from_secs(60), "{why}");
        git(&at.clone, &["remote", "set-url", "origin", &bare]);
        assert_eq!(read(Duration::from_secs(60)), Ok(false));
    }

    /// A read of any kind that never ends gives up its task's place after a while, and takes no
    /// later read's place with it when it ends after all.
    #[test]
    fn a_read_that_never_ends_does_not_shut_its_task_out() {
        let key = Path::new("/never");
        let holds = || UNDER_WAY.lock().unwrap().get(key).copied();
        let stall = |held| {
            let (go, wait) = mpsc::channel::<()>();
            let (done, ended) = mpsc::channel::<()>();
            let r = within_held(key, Duration::ZERO, held, move || {
                // Dropped as this read ends, just before it gives its place back.
                let _done = done;
                let _ = wait.recv();
                Ok(())
            });
            (go, ended, r.unwrap_err())
        };
        let (first, first_ended, _) = stall(HELD);
        let (_, _, why) = stall(HELD);
        assert!(why.contains("an earlier call"), "{why}");
        let (second, _, why) = stall(Duration::ZERO);
        assert!(why.contains("did not answer"), "{why}");
        let place = holds().unwrap();
        drop(first);
        let _ = first_ended.recv();
        // Whatever the first thread still does, the second one's place stays its own.
        for _ in 0..50 {
            assert_eq!(holds(), Some(place));
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(second);
        while holds().is_some() {
            std::thread::yield_now();
        }
        within(key, WAIT, || Ok(())).unwrap();
    }

    /// A folder where the change deletes a file is that file; any other folder is none.
    #[test]
    fn a_file_replaced_by_a_folder_is_judged_as_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let at = at(tmp.path());
        assert!(matches!(asked(&at, &["docs"]), Found::Folder(p) if p == "docs"));
        std::fs::remove_file(at.worktree.join("foo")).unwrap();
        std::fs::create_dir(at.worktree.join("foo")).unwrap();
        std::fs::write(at.worktree.join("foo/bar.md"), "b\n").unwrap();
        let Found::Answer(a) = asked(&at, &["foo", "foo/bar.md"]) else {
            panic!("the deleted file is taken for a folder");
        };
        assert_eq!(a["reason"], json!("no_ci"), "{a}");
        // Also when the base has lost the file since the branch began.
        git(&at.clone, &["checkout", "-q", "-f", "-b", "later"]);
        git(&at.clone, &["rm", "-q", "-r", "--cached", "foo"]);
        git(&at.clone, &["commit", "-q", "-m", "foo goes"]);
        git(&at.clone, &["push", "-q", "origin", "later:main"]);
        git(&at.clone, &["fetch", "-q", "origin"]);
        git(&at.clone, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        std::fs::remove_file(at.worktree.join("foo")).unwrap_or_default();
        std::fs::create_dir_all(at.worktree.join("foo")).unwrap();
        std::fs::write(at.worktree.join("foo/bar.md"), "b\n").unwrap();
        assert!(matches!(
            asked(&at, &["foo", "foo/bar.md"]),
            Found::Answer(_)
        ));
    }

    /// The runs the push serves are the ones answered: a `failed` one too, none without a code
    /// worktree or while its branch is rebuilt.
    #[test]
    fn a_run_is_read_where_the_push_serves_it() {
        use crate::db::writer::{RunUpsert, StateWriter};
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let run = |status| {
            w.upsert_run(&RunUpsert {
                task_id: "t",
                project_slug: "p",
                status: Some(status),
                ..Default::default()
            })
            .unwrap()
        };
        let id = run("in_use");
        assert!(workplace(w.conn(), "t").unwrap().is_err(), "no launch");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 's', 'code', 'fake', 'b', '/w', 'verified')",
                [id],
            )
            .unwrap();
        for status in ["in_use", "review", "failed"] {
            run(status);
            let found = workplace(w.conn(), "t").unwrap();
            assert_eq!(found, Ok(PathBuf::from("/w")), "{status}");
        }
        assert!(workplace(w.conn(), "other").unwrap().is_err());
        let asked = json!({"task": "t"});
        crate::db::writer::write_event(&w, "rebuild_asked", "makibad", Some("t"), &asked).unwrap();
        let why = workplace(w.conn(), "t").unwrap().unwrap_err();
        assert!(why.contains("a rebuild"), "{why}");
    }

    /// A folder the change deletes, which the worktree no longer shows, is no file either, whatever
    /// its name says.
    #[test]
    fn a_deleted_folder_is_not_judged_as_a_file_of_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let at = at(tmp.path());
        std::fs::create_dir(at.worktree.join("old.md")).unwrap();
        std::fs::write(at.worktree.join("old.md/lib.rs"), "code\n").unwrap();
        git(&at.clone, &["add", "old.md/lib.rs"]);
        git(&at.clone, &["commit", "-q", "-m", "a folder"]);
        git(&at.clone, &["push", "-q", "origin", "main"]);
        git(&at.clone, &["fetch", "-q", "origin"]);
        git(&at.clone, &["rm", "-q", "-r", "old.md"]);
        assert!(!at.worktree.join("old.md").exists());
        assert!(matches!(asked(&at, &["old.md"]), Found::Folder(p) if p == "old.md"));
        assert!(matches!(
            asked(&at, &["old.md/lib.rs", "new.md"]),
            Found::Answer(_)
        ));
        // A document in the folder's place is one.
        std::fs::write(at.worktree.join("old.md"), "a\n").unwrap();
        let Found::Answer(a) = asked(&at, &["old.md"]) else {
            panic!("the new file is taken for a folder");
        };
        assert_eq!(a["reason"], json!("documents"), "{a}");
    }

    /// A partial clone gets no answer before anything is read that git may have to fetch: here its
    /// workflow is missing and origin never answers.
    #[test]
    fn a_partial_clone_is_refused_before_it_can_fetch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut at = at(tmp.path());
        let workflows = at.clone.join(".github/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(workflows.join("ci.yml"), "on: pull_request\n").unwrap();
        git(&at.clone, &["add", ".github/workflows/ci.yml"]);
        git(&at.clone, &["commit", "-q", "-m", "ci"]);
        git(&at.clone, &["push", "-q", "origin", "main"]);
        git(&at.clone, &["fetch", "-q", "origin"]);

        // Each setting alone; a full clone, and one that says it is none, are answered.
        assert!(matches!(asked(&at, &["foo"]), Found::Answer(_)));
        git(&at.clone, &["config", "remote.origin.promisor", "false"]);
        assert!(matches!(asked(&at, &["foo"]), Found::Answer(_)));
        git(&at.clone, &["config", "--unset", "remote.origin.promisor"]);
        for (key, value) in [
            ("remote.origin.promisor", "true"),
            ("remote.origin.partialclonefilter", "blob:none"),
            ("extensions.partialclone", "origin"),
            // A remote may have this name.
            ("extensions.partialclone", "false"),
        ] {
            git(&at.clone, &["config", key, value]);
            assert_eq!(partial(&at.clone), Ok(Some(key.to_string())));
            git(&at.clone, &["config", "--unset", key]);
        }
        assert_eq!(partial(&at.clone), Ok(None));

        let bare = tmp.path().join("o.git");
        git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", bare.display());
        let clone = ["clone", "-q", "--no-checkout", "--filter=blob:none"];
        git(tmp.path(), &[&clone[..], &[&url, "partial"]].concat());
        at.clone = tmp.path().join("partial");
        git(&at.clone, &["config", "protocol.ext.allow", "always"]);
        let stalls = "ext::sleep 60";
        git(&at.clone, &["remote", "set-url", "origin", stalls]);
        let paths: BTreeSet<String> = ["foo".to_string()].into();
        let r = within(&at.clone.clone(), Duration::from_secs(20), move || {
            answer(&at, &paths).map(|_| ())
        });
        let why = r.unwrap_err();
        assert!(why.contains("is a partial clone (remote.origin"), "{why}");
    }

    /// Where the worker is to find out by itself that there is CI, code beside .github/ is sent to
    /// no order it cannot be built in.
    #[test]
    fn code_beside_github_is_never_sent_to_test_first() {
        for ci in [
            Ci::None,
            Ci::PublishOnly,
            Ci::NoPullRequest,
            Ci::PullRequest,
        ] {
            let next = judged(false, ci, &[".github/x", "src/lib.rs"]).next;
            let named = "naming src/lib.rs and .github/x: a branch may change .github/ neither";
            assert!(next.contains(named), "{}: {next}", ci.as_str());
            assert!(!next.contains("Test first from"), "{}: {next}", ci.as_str());
            let next = judged(false, ci, &["src/lib.rs"]).next;
            assert!(next.contains("Test first from"), "{}: {next}", ci.as_str());
        }
    }

    /// A read past its wait is given up, and holds its task's place until it ends.
    #[test]
    fn a_read_that_stalls_is_given_up_and_not_started_twice() {
        let (key, other) = (Path::new("/stalls"), Path::new("/other"));
        let (go, wait) = mpsc::channel::<()>();
        let why = within(key, Duration::ZERO, move || {
            let _ = wait.recv();
            Ok(())
        })
        .unwrap_err();
        assert!(why.contains("did not answer"), "{why}");
        let why = within(key, WAIT, || Ok(())).unwrap_err();
        assert!(why.contains("an earlier call"), "{why}");
        within(other, WAIT, || Ok(())).unwrap();
        drop(go);
        // The place is given back once the read ends.
        while UNDER_WAY.lock().unwrap().contains_key(key) {
            std::thread::yield_now();
        }
        within(key, WAIT, || Ok(())).unwrap();
    }
}
