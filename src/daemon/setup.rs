//! `makiba setup <OWNER/NAME> [--slug <slug>]` (Issue 1426): the person's one command that reads a
//! GitHub repository, proposes what makiba needs to work on it (the owner in
//! `allowed_repo_owners`, the project, the network hosts its workers may reach, each with the
//! reason it is proposed) and applies all of it on one answer.
//!
//! - It runs in the person's process. The door is read first (`config get allowed_repo_owners`,
//!   `status` for a project of the repository, `config get network_hosts`), then GitHub with the
//!   person's `gh`: the repository's default branch, its file list, and the lockfiles below.
//!   Nothing is set until the answer; the door records each read as it records every request.
//! - Hosts are read only from strict forms (they widen what workers reach): `package-lock.json`
//!   and `npm-shrinkwrap.json` of `lockfileVersion` 2 or 3, each `resolved` of the form
//!   `https://<host>/<path>`; `Cargo.lock` `source` lines of crates.io or of a `git+https://`
//!   host; a `rust-toolchain(.toml)`. Anything else, the lockfiles it does not read, and fetches
//!   no file shows (web fonts at build time) are questions for the person, never a host.
//! - Issue 2747: `uv.lock`, `poetry.lock`, `Pipfile.lock` and requirements files, each in a strict
//!   form ([`python`]), show at most that packages come from PyPI; the hosts are then those of
//!   `tool_groups::package_hosts`, never one a file names. `pyproject.toml` is not read, only
//!   searched for `tool.uv` beside or above a requirements file, which that stops.
//! - Readiness (Issue 1438), read only: the default branch's rulesets and protection (the reader
//!   of `required_checks`), the workflow files, `.github/acceptance-check` and the goal ledger,
//!   each with what makiba does without it. A read that fails is a question, never "none";
//!   nothing of it is applied. A workflow file is read only to see when it starts (Issue 1577),
//!   by the object id the file list gave, and only where it can matter (`only_publishes`).
//! - A repository where no CI is found (Issue 1537), or whose workflows only publish (Issue
//!   1577), is told once how makiba checks it there: here while no project names it, and the
//!   `project` this applies carries `ci_reported` (kept with the proposal), so that the first
//!   registration does not say those words again. Where the file list is cut short or a workflow
//!   could not be read, it does not carry it (Issue 1596).
//! - Each run keeps its proposal at the door (`setup_proposed`, Issue 1580): its event id is the
//!   read number, the newest of a repository replaces the older ones, and applying it
//!   (`setup_applied`) ends it. The record is the door's (`door::setups`): this module, which the
//!   person's command runs, reads no database.
//! - The secretary may ask `makibad` to prepare (`project` with `prepare`, Issue 1584): it reads
//!   with [`read_proposal`] and keeps the proposal. What only a shell would have said of CI goes
//!   with it (`ci_words`).
//! - How much the person wants to be asked (Issue 1726) is asked once, in the person's language,
//!   by `setup` itself while the project's `merge_approval_mode` is not set: [`ASKING`]. Only an
//!   answer typed there sets it, with what is applied; a project this registers takes it when its
//!   first fetch is done.
//! - Only `y` or `yes` applies, or `--read <n> --yes`. The door applies the whole read in one
//!   transaction: the values come from the record, each setting with `expect`, the
//!   value it was read as, and anything refused leaves nothing applied.
//! - Issue 1868: `run` alone (never the kept proposal, `--read` or a screen) also proposes the
//!   checks the default branch requires as the project's `required_checks`, when they differ and
//!   drop none it expects, and a ruleset with the two history rules where one is missing. They are
//!   applied after the kept items, each on its own (`required_checks` with `expect`, the ruleset
//!   with the person's `gh`); one that fails is said and changes nothing else. `run_then_app`
//!   prints the app line last.

use super::gh::{GhError, run_gh};
use super::required_checks::{Protection, Readiness, readiness, rule_names};
use super::setup_requirements as requirements;
use crate::spec::ErrorKind;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::sync::atomic::AtomicBool;

mod python;

/// A refusal or failure: its kind and message.
pub type Failure = (ErrorKind, String);

/// The lockfiles whose hosts are not read: each found is a question.
const UNREAD_LOCKFILES: &[&str] = &[
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "Gemfile.lock",
    "go.sum",
    "composer.lock",
];

/// The Python lockfiles [`python`] reads.
const PYTHON_LOCKFILES: [&str; 3] = ["uv.lock", "poetry.lock", "Pipfile.lock"];

/// Configurations that may name another index for a requirements file beside or below them; they
/// are not read.
const PYTHON_CONFIGS: [&str; 2] = ["uv.toml", "pip.conf"];

/// The `source` values of `Cargo.lock` that name crates.io.
const CRATES_IO_SOURCES: &[&str] = &[
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];

/// The hosts Cargo reaches for crates.io: the sparse index and the downloads.
const CRATES_IO_HOSTS: &[&str] = &["index.crates.io", "static.crates.io"];

/// Why a host is proposed: what the record keeps, so that each reader words it.
pub(super) fn source(kind: &str, path: &str) -> Value {
    json!({"kind": kind, "path": path})
}

/// A [`source`] as the terminal says it.
fn source_words(s: &Value) -> String {
    let path = text(s, "path");
    match text(s, "kind") {
        "npm" => {
            let n = s["n"].as_u64().unwrap_or_default();
            let packages = if n == 1 { "package" } else { "packages" };
            format!("resolved in {path} ({n} {packages})")
        }
        "crates" => format!("crates.io, named in {path}"),
        "git" => format!("a git source in {path}"),
        "pypi" => format!("packages from PyPI, as {path} shows"),
        _ => format!("rustup downloads the toolchain {path} pins"),
    }
}

/// What the read derived for the network hosts.
#[derive(Default)]
struct Hosts {
    /// Host to the sources that name it, each by its words.
    proposed: BTreeMap<String, BTreeMap<String, Value>>,
    /// Host to the source and why it cannot be listed.
    refused: BTreeMap<String, (String, String)>,
    questions: Vec<String>,
    /// The files whose hosts were not all read.
    unread: BTreeSet<String>,
    /// GitHub's file list was cut short.
    cut: bool,
}

impl Hosts {
    fn add(&mut self, host: &str, source: Value) {
        let host = host.to_ascii_lowercase();
        let words = source_words(&source);
        match super::project::host_ok(&host) {
            Ok(()) => {
                self.proposed.entry(host).or_default().insert(words, source);
            }
            Err(why) => {
                self.refused.entry(host).or_insert((words, why));
            }
        }
    }

    /// A question about the hosts of the file `path`.
    fn ask_of(&mut self, path: &str, q: String) {
        self.unread.insert(path.to_string());
        self.ask(q);
    }

    fn ask(&mut self, q: String) {
        if !self.questions.contains(&q) {
            self.questions.push(q);
        }
    }
}

/// Text from the repository as it is printed: every control character (a newline included) and
/// every bidirectional mark escaped, so a name cannot move the cursor, clear the screen, make a
/// line of its own or reorder what the person reads before the answer.
pub(super) fn shown(s: &str) -> String {
    s.chars()
        .map(|c| {
            let bidi = matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            if c.is_control() || bidi {
                match c {
                    '\n' => "\\n".to_string(),
                    '\r' => "\\r".to_string(),
                    '\t' => "\\t".to_string(),
                    _ => format!("\\u{{{:x}}}", c as u32),
                }
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The report as it is written: [`shown`] on each line, so nothing missed above reaches the
/// terminal raw.
fn shown_lines(text: &str) -> String {
    text.split('\n').map(shown).collect::<Vec<_>>().join("\n")
}

/// The host of `https://<host>/<path>`, when the URL is of that form (no user, no port).
fn https_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let (host, _) = rest.split_once('/')?;
    let ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then_some(host)
}

/// The file name of a repository path.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The hosts of an npm lockfile (`lockfileVersion` 2 or 3).
fn npm_lock(path: &str, text: &str, hosts: &mut Hosts) {
    let ask = |why: String| format!("{path}: {why}; which hosts does its install reach?");
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            hosts.ask_of(path, ask(format!("not JSON makiba can read ({e})")));
            return;
        }
    };
    if !matches!(v["lockfileVersion"].as_i64(), Some(2 | 3)) {
        hosts.ask_of(path, ask("makiba reads only lockfileVersion 2 or 3".into()));
        return;
    }
    let Some(packages) = v["packages"].as_object() else {
        hosts.ask_of(path, ask("it has no packages object".into()));
        return;
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (key, p) in packages {
        let Some(resolved) = p.get("resolved") else {
            continue;
        };
        match resolved.as_str().and_then(https_host) {
            Some(h) => *counts.entry(h.to_ascii_lowercase()).or_default() += 1,
            None => hosts.ask_of(path, format!(
                "{path}: package {key:?} is resolved from {resolved}, a form makiba does not read; which host does it need?"
            )),
        }
    }
    for (h, n) in counts {
        let mut s = source("npm", path);
        s["n"] = n.into();
        hosts.add(&h, s);
    }
}

/// The hosts of a `Cargo.lock`: its `source = "..."` lines.
fn cargo_lock(path: &str, text: &str, hosts: &mut Hosts) {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("source = ") else {
            continue;
        };
        let value = rest
            .strip_prefix('"')
            .and_then(|r| r.strip_suffix('"'))
            .filter(|v| !v.contains('"'));
        let host = value.and_then(|v| {
            if CRATES_IO_SOURCES.contains(&v) {
                return Some(None);
            }
            v.strip_prefix("git+").and_then(https_host).map(Some)
        });
        match (value, host) {
            (_, Some(None)) => {
                for h in CRATES_IO_HOSTS {
                    hosts.add(h, source("crates", path));
                }
            }
            (_, Some(Some(h))) => hosts.add(h, source("git", path)),
            _ => hosts.ask_of(
                path,
                format!(
                    "{path}: {} is a source makiba does not read; which hosts does it need?",
                    shown(rest)
                ),
            ),
        }
    }
}

/// The Python file `name` at `path`: PyPI's hosts, from the table of package hosts, where it
/// shows them, and its questions.
fn python_file(name: &str, path: &str, text: &str, hosts: &mut Hosts) {
    let read = match name {
        "uv.lock" => python::uv_lock(text),
        "poetry.lock" => python::poetry_lock(text),
        "Pipfile.lock" => python::pipfile_lock(text),
        _ => python::requirements(text),
    };
    for why in read.questions {
        hosts.ask_of(
            path,
            format!(
                "{path}: {}; which hosts does its install reach?",
                shown(&why)
            ),
        );
    }
    if read.pypi {
        for h in crate::agents::tool_groups::package_hosts("python") {
            hosts.add(h, source("pypi", path));
        }
    }
}

/// A part of an API path: every byte but letters, digits, `-`, `.`, `_`, `~` and `/`
/// percent-encoded.
fn path_part(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn gh_error(e: GhError) -> String {
    match e {
        GhError::Missing => "gh is not installed".into(),
        GhError::Cancelled => "cancelled".into(),
        GhError::Failed(f) => {
            let err = f.stderr.trim();
            if err.is_empty() {
                f.message
            } else {
                format!("{}: {err}", f.message)
            }
        }
    }
}

/// How much the person is asked (Issue 1726), by the number they type: the name, and the project
/// settings `merge_approval_mode` and `phase` it stands for. A screen's settings use the same.
pub(super) const ASKING: [(&str, &str, &str); 3] = [
    ("every", "human", "stable"),
    ("flagged", "acceptance", "stable"),
    ("fewest", "acceptance", "early"),
];

const WORKFLOWS: &str = ".github/workflows/";
const ACCEPTANCE_CHECK: &str = ".github/acceptance-check";
/// What a test-first pull request needs of CI when no acceptance check lets it through.
const FAILED_THEN_PASSED: &str =
    "needs a CI job that failed at its test commit and passes at its newest commit";

/// A file that shows CI in a repository's tree (Issue 1537): any file under the workflows folder,
/// as the gate reads it, or another CI service's file that the worker rules name.
pub(super) fn ci_file(path: &str) -> bool {
    path.starts_with(WORKFLOWS) || path.starts_with(".circleci/") || path == ".gitlab-ci.yml"
}

/// What the read found of the repository's readiness (Issue 1438).
struct Ready {
    branch: Readiness,
    /// The workflow files listed, sorted.
    workflows: Vec<String>,
    /// A file listed shows CI ([`ci_file`]).
    ci_files: bool,
    /// Issue 2396: each acceptance check file listed (`gate::REPO_CHECKS`: `.github/` and
    /// `.makiba/`), with its text or the error of its read.
    check: Vec<(&'static str, Result<String, String>)>,
    /// The file list is whole, so what it does not name is not there.
    whole: bool,
    /// The workflows only publish ([`only_publishes`]).
    publishes: bool,
    /// A workflow could not be read, so whether they only publish is not known.
    unread: bool,
    /// `.github/trust-paths` is listed, or may be there past a list cut short.
    trust_list: bool,
    /// The test folders the file list shows ([`test_folders`]).
    test_folders: Vec<String>,
    /// [`SIGNERS_FILE`]'s object id, when it is listed (Issue 1869).
    signers: Option<String>,
    /// Issue 1996: the tool groups the file list shows, each with the files that show it.
    tools: BTreeMap<&'static str, Vec<String>>,
    /// Issue 2328: `.github/check-paths` and `.github/serial-folders` are listed.
    check_paths: bool,
    serial_folders: bool,
    /// Issue 2328: `.github/trust-paths` is listed (`trust_list` is also true past a cut list).
    trust_listed: bool,
    /// Issue 2328: the login may push to the repository, as `repos/{repo}` says; None when it
    /// says nothing.
    can_push: Option<bool>,
}

/// A required check was read. A read of the checks that failed is its own question and does not
/// count as one.
pub(super) fn required(branch: &Readiness) -> bool {
    matches!(&branch.rules, Ok((n, _)) if !n.is_empty())
        || matches!(&branch.protection, Ok(Protection::Checks(n)) if !n.is_empty())
}

impl Ready {
    /// No CI found (Issue 1537): the whole file list shows none, and no required check was read.
    fn no_ci(&self) -> bool {
        self.whole && !self.ci_files && !required(&self.branch)
    }

    /// Issue 2328: the state of each requirement of [`requirements::IDS`], in its order.
    fn requirements(&self) -> Vec<(&'static str, &'static str)> {
        let listed = |there: bool| match (there, self.whole) {
            (true, _) => "found",
            (false, true) => "missing",
            (false, false) => "unknown",
        };
        let history = match &self.branch.rules {
            Ok((_, missing)) if missing.is_empty() => "found",
            Ok(_) => "missing",
            Err(_) => "unknown",
        };
        let checks = match (&self.branch.rules, &self.branch.protection) {
            _ if required(&self.branch) => "found",
            (
                Ok(_),
                Ok(Protection::Checks(_) | Protection::NoChecks | Protection::NotProtected),
            ) => "missing",
            _ => "unknown",
        };
        let queue = match self.branch.queue {
            Some(true) => "found",
            Some(false) => "missing",
            None => "unknown",
        };
        let ci = if self.publishes || self.no_ci() {
            "missing"
        } else if !self.workflows.is_empty() || self.whole {
            "ask"
        } else {
            "unknown"
        };
        // Issue 2396: as makibad reads the places: one unreadable place leaves it unknown, each
        // place names one check, and two places name the same one.
        let acceptance = if self.check.is_empty() {
            listed(false)
        } else if self.check.iter().any(|(_, r)| r.is_err())
            || (!self.whole && self.check.len() < super::gate::REPO_CHECKS.len())
        {
            // A place the cut list may hide could name another check.
            "unknown"
        } else {
            let names: BTreeSet<&str> = self
                .check
                .iter()
                .flat_map(|(_, r)| r.iter().flat_map(|t| t.lines()))
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let one_each = self.check.iter().all(|(_, r)| {
                r.as_ref()
                    .is_ok_and(|t| t.lines().filter(|l| !l.trim().is_empty()).count() == 1)
            });
            if one_each && names.len() == 1 {
                "found"
            } else {
                "missing"
            }
        };
        let reads = match &self.branch.protection {
            Ok(Protection::Hidden(_)) => "missing",
            Ok(_) => "found",
            Err(e) if e.contains("403") => "missing",
            Err(_) => "unknown",
        };
        let pushes = match self.can_push {
            Some(true) => "found",
            Some(false) => "missing",
            None => "unknown",
        };
        let states = [
            history,
            checks,
            queue,
            ci,
            ci,
            acceptance,
            listed(self.signers.is_some()),
            listed(self.trust_listed),
            listed(self.check_paths),
            listed(self.serial_folders),
            pushes,
            reads,
        ];
        requirements::IDS.into_iter().zip(states).collect()
    }
}

/// Issue 1577: every entry of the file list under the workflows folder is a workflow that starts
/// only once a change is in, as the merge gate judges it (`gate::publishes_on_push`, Issue 1539),
/// there is one, and no other CI service's file is listed. Each is read by the object id the list
/// gave, so a push in between cannot mix two states; an entry with no mode or id is not such a
/// workflow. None when a read fails before one is found that is not: it is not known (Issue 1596).
pub(super) fn only_publishes(
    entries: &[&Value],
    branch: &str,
    mut blob: impl FnMut(&str) -> Result<String, String>,
) -> Option<bool> {
    let listed: Vec<(&str, &Value)> = entries
        .iter()
        .filter(|e| e["type"] != json!("tree"))
        .filter_map(|e| Some((e["path"].as_str()?, *e)))
        .collect();
    let (under, other): (Vec<_>, Vec<_>) = listed
        .into_iter()
        .partition(|(p, _)| p.starts_with(WORKFLOWS));
    if under.is_empty() || other.iter().any(|(p, _)| ci_file(p)) {
        return Some(false);
    }
    for (path, e) in under {
        if !is_workflow(path) || !matches!(e["mode"].as_str(), Some("100644" | "100755")) {
            return Some(false);
        }
        let Some(sha) = e["sha"].as_str() else {
            return Some(false);
        };
        if !super::gate::publishes_on_push(&blob(sha).ok()?, branch) {
            return Some(false);
        }
    }
    Some(true)
}

/// Issue 2396: one of `places` (a list's files, as makibad reads them) is in `files`.
fn in_a_place(files: &[&str], places: &[&str]) -> bool {
    places.iter().any(|p| files.contains(p))
}

/// A workflow file: directly under `.github/workflows/`, `.yml` or `.yaml`.
fn is_workflow(path: &str) -> bool {
    path.strip_prefix(WORKFLOWS)
        .is_some_and(|n| !n.contains('/') && (n.ends_with(".yml") || n.ends_with(".yaml")))
}

/// The names joined with ", ", or `none`.
fn list(names: &[String]) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        shown(&names.join(", "))
    }
}

/// The lines of the report's readiness section and its questions. `goals` is the door's answer
/// to `goal show`; `say`, the words for a repository without CI or whose workflows only publish,
/// is None for a registered one.
fn ready_lines(
    branch: &str,
    ready: &Ready,
    say: Option<String>,
    goals: Result<Value, Failure>,
    req: &Value,
    words: &crate::words::Words,
) -> (Vec<String>, Vec<String>) {
    let (mut lines, mut questions) = (Vec::new(), Vec::new());
    let b = shown(branch);
    match &ready.branch.rules {
        Ok((_, missing)) if missing.is_empty() => lines.push(format!(
            "history rules of {b}: \"Restrict deletions\" and \"Block force pushes\" are active (whether your login may bypass them is not read)"
        )),
        Ok((_, missing)) => {
            let rules = rule_names(missing);
            lines.push(format!(
                "history rules of {b}: no active ruleset rule {rules}; the person adds a ruleset with {rules}. Without it makibad still works on the project, tells the secretary and shows it in makiba status"
            ));
        }
        Err(e) => questions.push(format!(
            "{b}: cannot read its rulesets ({}); are \"Restrict deletions\" and \"Block force pushes\" active, and which checks are required?",
            shown(e)
        )),
    }
    let none = Vec::new();
    let protection = match &ready.branch.protection {
        Ok(Protection::Checks(n)) if !n.is_empty() => Some((n, list(n))),
        Ok(Protection::Checks(_) | Protection::NoChecks) => {
            Some((&none, "no required checks".to_string()))
        }
        Ok(Protection::NotProtected) => Some((&none, "not set".to_string())),
        Ok(Protection::Hidden(e)) | Err(e) => {
            questions.push(format!(
                "{b}: cannot read its branch protection ({}); which checks does it require?",
                shown(e)
            ));
            None
        }
    };
    if let (Some((checks, words)), Ok((rulesets, _))) = (protection, &ready.branch.rules) {
        let sorted = |names: BTreeSet<&String>| names.into_iter().cloned().collect::<Vec<_>>();
        let rulesets = sorted(rulesets.iter().collect());
        let all = sorted(checks.iter().chain(&rulesets).collect());
        let then = if !all.is_empty() {
            ". makibad refuses to merge when one is lifted only if the project's required_checks names it"
        } else if ready.no_ci() || ready.publishes {
            ""
        } else {
            ". makibad still merges only a head whose CI passed, but a merge by hand can land without it"
        };
        lines.push(format!(
            "required checks of {b}: {} (branch protection: {words}; rulesets: {}){then}",
            list(&all),
            list(&rulesets)
        ));
    }
    if ready.publishes {
        lines.push(format!("CI workflows: {}", list(&ready.workflows)));
        lines.extend(say);
    } else if !ready.workflows.is_empty() {
        lines.push(format!(
            "CI workflows: {}. makibad merges only a head whose CI passed: one of them must run the tests on pull_request, and on merge_group with a merge queue",
            list(&ready.workflows)
        ));
        questions.push("Does a workflow run the repository's tests on pull_request? makiba does not read what workflows do.".into());
    } else if ready.no_ci() {
        lines.push("CI workflows: none".into());
        lines.extend(say);
    } else if ready.whole {
        lines.push("CI workflows: none. makibad merges only a head whose CI passed".into());
    } else {
        questions.push(format!(
            "GitHub's file list is cut short: is there a CI workflow under {WORKFLOWS}?"
        ));
    }
    // Issue 2396: each place found, named, as makibad reads them.
    let mut all_names = BTreeSet::new();
    for (place, read) in &ready.check {
        match read {
            // As the gate reads it (`gate::repo_check`): the lines that are not blank, trimmed.
            Ok(text) => {
                let names: Vec<&str> = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                all_names.extend(names.iter().copied());
                lines.push(match names[..] {
                    [check] => format!(
                        "{place}: {}. That check must pass at a test-first pull request's newest commit. If it did not run there, or {WORKFLOWS} differs from the base, the pull request {FAILED_THEN_PASSED}",
                        shown(check)
                    ),
                    _ => format!(
                        "{place}: must name exactly one check, found {}. No test-first pull request passes until it does",
                        names.len()
                    ),
                });
            }
            Err(e) => questions.push(format!(
                "{place}: cannot read it from GitHub ({}); which check does it name?",
                shown(e)
            )),
        }
    }
    if ready.check.len() > 1 && all_names.len() > 1 {
        lines.push(format!(
            "{}: the places name different checks. No test-first pull request passes until they name the same one",
            super::gate::REPO_CHECKS.join(" and ")
        ));
    }
    if !ready.whole && !ready.check.is_empty() && ready.check.len() < super::gate::REPO_CHECKS.len()
    {
        questions.push(format!(
            "GitHub's file list is cut short: does another of {} name a different check?",
            super::gate::REPO_CHECKS.join(" and ")
        ));
    }
    if ready.check.is_empty() {
        if ready.whole {
            lines.push(format!(
                "{ACCEPTANCE_CHECK}: none (optional). A test-first pull request {FAILED_THEN_PASSED}"
            ));
        } else {
            questions.push(format!(
                "GitHub's file list is cut short: is there a {ACCEPTANCE_CHECK}?"
            ));
        }
    }
    let error = match &goals {
        Ok(v) => match (v["status"].as_str(), v["clauses"].as_array()) {
            (Some("ok"), Some(c)) => {
                let clauses = if c.len() == 1 { "clause" } else { "clauses" };
                lines.push(format!("goal ledger: {} {clauses}", c.len()));
                None
            }
            (Some("unset"), _) => {
                lines.push("goal ledger: none (optional). Without it work discovery proposes no Issue and a triage lane is refused".into());
                None
            }
            _ => Some(v["error"].as_str().unwrap_or("no reason given")),
        },
        Err((_, e)) => Some(e.as_str()),
    };
    if let Some(e) = error {
        questions.push(format!(
            "The goal ledger cannot be read ({}); is it as you placed it?",
            shown(e)
        ));
    }
    // Issue 2328: each requirement once, whether or not a line above spoke of it.
    lines.extend(requirements::lines(req, words));
    let fails = "ci_fails_at_test_commit";
    if requirements::is_asked(req, fails) {
        questions.push(format!(
            "{} {}",
            words.get("setup.req.ci_fails_at_test_commit.question"),
            requirements::consequence(fails, req["mode"].as_str(), words)
        ));
    }
    (lines, questions)
}

/// Read the repository's default branch, derive its hosts and read its readiness.
fn read_github(
    gh: &str,
    repo: &str,
    cancel: &AtomicBool,
) -> Result<(String, Hosts, Ready), Failure> {
    let api = |args: &[&str]| run_gh(gh, args, cancel).map_err(gh_error);
    let unavailable = |e: String| (ErrorKind::Unavailable, e);
    let path = format!("repos/{repo}");
    let info: Value = serde_json::from_str(
        &api(&["api", "--hostname", "github.com", &path])
            .map_err(|e| unavailable(format!("reading {path}: {e}")))?,
    )
    .map_err(|e| unavailable(format!("{path}: the answer is not JSON: {e}")))?;
    let branch = info["default_branch"]
        .as_str()
        .filter(|b| !b.is_empty())
        .ok_or_else(|| unavailable(format!("{path} names no default branch")))?
        .to_string();
    let mut hosts = Hosts::default();
    let path = format!("repos/{repo}/git/trees/{}?recursive=1", path_part(&branch));
    let tree: Value = serde_json::from_str(
        &api(&["api", "--hostname", "github.com", &path])
            .map_err(|e| unavailable(format!("reading {path}: {e}")))?,
    )
    .map_err(|e| unavailable(format!("{path}: the answer is not JSON: {e}")))?;
    if tree["truncated"] == json!(true) {
        hosts.cut = true;
        hosts.ask(
            "GitHub's file list of the repository is cut short, so lockfiles past it were not read: which hosts do they need?".into(),
        );
    }
    let whole = tree["truncated"] != json!(true) && tree["tree"].is_array();
    let files: Vec<&str> = tree["tree"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == json!("blob"))
        .filter_map(|e| e["path"].as_str())
        .filter(|p| !p.split('/').any(|c| c == "node_modules"))
        .collect();
    let mut workflows: Vec<String> = files
        .iter()
        .filter(|p| is_workflow(p))
        .map(|p| p.to_string())
        .collect();
    workflows.sort();
    let check: Vec<(&'static str, Result<String, String>)> = super::gate::REPO_CHECKS
        .into_iter()
        .filter(|p| files.contains(p))
        .map(|place| {
            let path = format!("repos/{repo}/contents/{place}?ref={}", path_part(&branch));
            let read = api(&[
                "api",
                "--hostname",
                "github.com",
                "-H",
                "Accept: application/vnd.github.raw",
                &path,
            ]);
            (place, read)
        })
        .collect();
    let protected = readiness(gh, repo, &branch, cancel);
    // A required check, as another CI service's file, keeps the rules for CI: nothing to read.
    let publishes = if whole && !required(&protected) {
        let entries: Vec<&Value> = tree["tree"].as_array().into_iter().flatten().collect();
        only_publishes(&entries, &branch, |sha| {
            let path = format!("repos/{repo}/git/blobs/{}", path_part(sha));
            api(&[
                "api",
                "--hostname",
                "github.com",
                "-H",
                "Accept: application/vnd.github.raw+json",
                &path,
            ])
        })
    } else {
        Some(false)
    };
    let ready = Ready {
        branch: protected,
        workflows,
        ci_files: files.iter().any(|p| ci_file(p)),
        check,
        whole,
        publishes: publishes == Some(true),
        unread: publishes.is_none(),
        // Issue 2396: a list in either of its places (`.github/` or `.makiba/`) is there.
        trust_list: !whole || in_a_place(&files, &super::design_approval::TRUST_FILES),
        trust_listed: in_a_place(&files, &super::design_approval::TRUST_FILES),
        check_paths: in_a_place(&files, &super::landing::CHECK_FILES),
        serial_folders: in_a_place(&files, &super::serial::FOLDERS_FILES),
        can_push: info["permissions"]["push"].as_bool(),
        test_folders: test_folders(&files),
        tools: crate::agents::tool_groups::recognise(&files),
        signers: tree["tree"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["type"] == json!("blob") && e["path"] == json!(SIGNERS_FILE))
            .map(|e| text(e, "sha").to_string()),
    };
    // The folder of a path, with its `/`; empty at the root.
    let folder = |p: &str| p[..p.len() - file_name(p).len()].to_string();
    let locked: BTreeSet<String> = files
        .iter()
        .filter(|p| PYTHON_LOCKFILES.contains(&file_name(p)))
        .map(|p| folder(p))
        .collect();
    let mut configs: Vec<&str> = files
        .iter()
        .copied()
        .filter(|p| PYTHON_CONFIGS.contains(&file_name(p)))
        .collect();
    let requirements_file = |p: &str| {
        let name = file_name(p);
        name.starts_with("requirements") && name.ends_with(".txt")
    };
    let raw = |p: &str| {
        let content = format!(
            "repos/{repo}/contents/{}?ref={}",
            path_part(p),
            path_part(&branch)
        );
        api(&[
            "api",
            "--hostname",
            "github.com",
            "-H",
            "Accept: application/vnd.github.raw",
            &content,
        ])
    };
    // uv takes its index from pyproject.toml too: one at or above a requirements file that holds
    // `tool.uv`, or cannot be read, stops that file. The text is searched, not read as TOML.
    for p in files.iter().filter(|p| file_name(p) == "pyproject.toml") {
        let above = folder(p);
        if files
            .iter()
            .any(|r| requirements_file(r) && r.starts_with(&above))
            && raw(p).map_or(true, |t| t.contains("tool.uv"))
        {
            configs.push(p);
        }
    }
    for p in files {
        let name = file_name(p);
        let pp = shown(p);
        if UNREAD_LOCKFILES.contains(&name) {
            hosts.ask_of(
                &pp,
                format!(
                    "{pp}: makiba does not read this lockfile; which hosts does its install reach?"
                ),
            );
            continue;
        }
        if name == "rust-toolchain" || name == "rust-toolchain.toml" {
            hosts.add("static.rust-lang.org", source("rustup", &pp));
            continue;
        }
        if name == "pyproject.toml" {
            // Only a lockfile beside it says where this project's packages come from.
            if !locked.contains(&folder(p)) {
                hosts.ask_of(
                    &pp,
                    format!(
                        "{pp}: makiba does not read this file; does its install use another index than PyPI? which hosts does it need?"
                    ),
                );
            }
            continue;
        }
        let requirements = requirements_file(p);
        if requirements && let Some(config) = configs.iter().find(|c| p.starts_with(&folder(c))) {
            hosts.ask_of(
                &pp,
                format!(
                    "{pp}: {} may name another index, and makiba does not read it; which hosts does its install reach?",
                    shown(config)
                ),
            );
            continue;
        }
        let npm = name == "package-lock.json" || name == "npm-shrinkwrap.json";
        let python = requirements || PYTHON_LOCKFILES.contains(&name);
        if !npm && !python && name != "Cargo.lock" {
            continue;
        }
        let text = match raw(p) {
            Ok(t) => t,
            Err(e) => {
                hosts.ask_of(
                    &pp,
                    format!(
                        "{pp}: cannot read it from GitHub ({}); which hosts does its install reach?",
                        shown(&e)
                    ),
                );
                continue;
            }
        };
        if npm {
            npm_lock(&pp, &text, &mut hosts);
        } else if python {
            python_file(name, &pp, &text, &mut hosts);
        } else {
            cargo_lock(&pp, &text, &mut hosts);
        }
    }
    hosts.ask(
        "Does the build or a test fetch anything else (web fonts, a CDN, an API)? makiba cannot tell from the files.".into(),
    );
    Ok((branch, hosts, ready))
}

fn stored(v: &Value) -> String {
    v["value"].as_str().unwrap_or_default().to_string()
}

/// A project's repository as `status` gives it (`OWNER/NAME`, or another URL as it is), as
/// `owner/name` in lower case, read as the door reads a recorded origin: an SSH or a `.git` origin
/// is the same repository. One that is not a GitHub repository stays as it is.
fn repo_named(repo: &str) -> String {
    let url = if repo.is_empty() || repo.contains(':') {
        repo.to_string()
    } else {
        format!("https://github.com/{repo}")
    };
    super::triage::owner_repo_from_url(&url).unwrap_or_else(|| repo.to_ascii_lowercase())
}

pub(super) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// The comma list `list`, split.
pub(super) fn parts(list: &str) -> Vec<&str> {
    list.split(',').filter(|p| !p.is_empty()).collect()
}

/// The comma list `list` with `more` after it.
pub(super) fn with(list: &str, more: &[&str]) -> String {
    let mut all = parts(list);
    all.extend_from_slice(more);
    all.join(",")
}

/// The owner of the record's repository, as `allowed_repo_owners` holds it.
pub(super) fn owner_of(record: &Value) -> String {
    text(record, "repo")
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The new hosts of the record, by name.
pub(super) fn new_hosts(record: &Value) -> Vec<&str> {
    record["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["host"].as_str())
        .collect()
}

/// Issue 1996: the tool groups the record drafts, by name (none in a record kept before).
pub(super) fn new_reads(record: &Value) -> Vec<&str> {
    record["reads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["group"].as_str())
        .collect()
}

/// Issue 1996: the `read_paths` value the record's groups make, with what it was read as: the
/// spellings already kept, then each group's entries not among them. An unknown group adds none
/// (the door refuses the record).
fn reads_value(record: &Value) -> Vec<String> {
    let mut value: Vec<String> = parts(text(record, "reads_read"))
        .into_iter()
        .map(String::from)
        .collect();
    for g in new_reads(record) {
        for e in crate::agents::tool_groups::paths_of(g).unwrap_or_default() {
            let s = crate::agents::tool_groups::spelled(e);
            if !value.contains(&s) {
                value.push(s);
            }
        }
    }
    value
}

/// The items of a kept proposal as the terminal lists them, in the order they are applied: each
/// its line and the lines under it.
pub(super) fn item_lines(record: &Value) -> Vec<Vec<String>> {
    let mut items = Vec::new();
    let slug = text(record, "slug");
    if record["add_owner"] == json!(true) {
        let owner = owner_of(record);
        let value = with(text(record, "owners_read"), &[&owner]);
        items.push(vec![format!(
            "allowed_repo_owners: {value} ({owner} added: the secretary may then register and fetch it again; this allows every repository of {owner})"
        )]);
    }
    if record["register"] == json!(true) {
        items.push(vec![format!(
            "project {slug} for {} ({})",
            text(record, "repo"),
            text(record, "slug_why")
        )]);
    }
    let new = new_hosts(record);
    if !new.is_empty() {
        let had = text(record, "hosts_read");
        let mut lines = vec![format!("network_hosts of {slug}: {}", with(had, &new))];
        if !parts(had).is_empty() {
            lines.push(format!("   - {}: already listed", parts(had).join(", ")));
        }
        for h in record["hosts"].as_array().into_iter().flatten() {
            let mut sources: Vec<String> = h["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .map(source_words)
                .collect();
            sources.sort();
            lines.push(format!("   - {}: {}", text(h, "host"), sources.join("; ")));
        }
        items.push(lines);
    }
    // Issue 1996: the folders under home the project's workers may read, by tool group.
    if !new_reads(record).is_empty() {
        let had = text(record, "reads_read");
        let mut lines = vec![format!(
            "read_paths of {slug}: {} (tool folders under home its workers may read)",
            reads_value(record).join(",")
        )];
        if !parts(had).is_empty() {
            lines.push(format!("   - {}: already listed", parts(had).join(", ")));
        }
        for r in record["reads"].as_array().into_iter().flatten() {
            let sources: Vec<String> = r["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(shown)
                .collect();
            lines.push(format!("   - {}: {}", text(r, "group"), sources.join(", ")));
        }
        items.push(lines);
    }
    items
}

/// The numbered list of [`item_lines`].
fn numbered(items: &[Vec<String>]) -> String {
    let mut list = String::new();
    for (i, lines) in items.iter().enumerate() {
        list.push_str(&format!("{}. {}\n", i + 1, lines[0]));
        for l in &lines[1..] {
            list.push_str(&format!("{l}\n"));
        }
    }
    list
}

/// Write the proposal out. One that cannot be written is neither asked about nor applied.
fn show(report: &str, out: &mut dyn Write) -> Result<(), Failure> {
    out.write_all(shown_lines(report).as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| {
            (
                ErrorKind::Unavailable,
                format!("cannot show the proposal ({e}); nothing applied"),
            )
        })
}

/// Show `report` and the question about `count` items. A proposal the person could not see is not
/// put to them: nothing is read or applied. True only on `y` or `yes`.
fn asked(
    mut report: String,
    count: usize,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, Failure> {
    let which = if count == 1 {
        "1".to_string()
    } else {
        format!("1 to {count}")
    };
    report.push_str(&format!("Apply {which}? [y/N] "));
    show(&report, out)?;
    let mut answer = String::new();
    let yes = input.read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if !yes {
        let _ = writeln!(out, "\nNothing applied.");
    }
    Ok(yes)
}

/// Have the door apply the read, all of it or none of it, and say which.
fn apply(
    repo: &str,
    slug: Option<&str>,
    read: i64,
    count: usize,
    (asking, mode): (Option<&str>, Option<&str>),
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let mut args = json!({"action": "apply", "repo": repo, "read": read});
    if let Some(a) = asking {
        args["asking"] = a.into();
    }
    if let Some(m) = mode {
        args["repository_mode"] = m.into();
    }
    if let Some(s) = slug {
        args["slug"] = s.into();
    }
    if let Err((kind, e)) = door("setup", args) {
        let _ = writeln!(
            out,
            "Not applied 1: {}: {e}\nNothing was applied. Run makiba setup again.",
            kind.as_str()
        );
        return Err((kind, e));
    }
    for i in 1..=count {
        let _ = writeln!(out, "Applied {i}.");
    }
    Ok(())
}

/// `makiba setup <repo> --slug <slug> --read <read> [--yes]` (Issue 1580): apply that read of the
/// kept proposal, and nothing else. Nothing is read from GitHub; with `yes` nothing is asked.
pub fn apply_read(
    repo: &str,
    slug: &str,
    read: i64,
    yes: bool,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let record = door(
        "setup",
        json!({"action": "show", "repo": repo, "read": read, "slug": slug}),
    )?;
    let items = item_lines(&record);
    let mut report = kept_report(repo, read, &record, door)?;
    report.push_str(&numbered(&items));
    if yes {
        show(&report, out)?;
    } else if !asked(report, items.len(), input, out)? {
        return Ok(());
    }
    apply(repo, Some(slug), read, items.len(), (None, None), door, out)
}

/// What [`read_proposal`] read: the proposal as it is kept, and what only the report says.
pub(super) struct Reading {
    pub record: Value,
    /// The word for how a change is checked there (`no_ci` or `publish_only`), where the report
    /// says it.
    pub ci_words: Option<&'static str>,
    branch: String,
    /// The person's language, and whether how much they are asked is still to be chosen (Issue
    /// 1726).
    lang: String,
    choose: bool,
    /// Issue 2327: whether the project's `repository_mode` is still to be chosen.
    choose_mode: bool,
    trust_list: bool,
    /// Issue 2396: where a trust list the pull request adds is put: `.makiba/` under `limits`,
    /// else `.github/`.
    trust_place: &'static str,
    /// What the pull request of Issue 1869 needs from the read: the file list is whole, its test
    /// folders, and the signers file's object id.
    whole: bool,
    test_folders: Vec<String>,
    signers: Option<String>,
    refused: BTreeMap<String, (String, String)>,
    ready: Vec<String>,
    questions: Vec<String>,
    /// Issue 1868: an active ruleset rule "Restrict deletions" or "Block force pushes" is missing,
    /// as read; a failed read is a question, not this.
    history: bool,
    /// Issue 1868: the checks the default branch requires (protection and rulesets, sorted), when
    /// both were read.
    required: Option<Vec<String>>,
}

/// The checks of the default branch, as `ready_lines` reads them: both reads good, the union.
fn required_read(branch: &Readiness) -> Option<Vec<String>> {
    let protection = match &branch.protection {
        Ok(Protection::Checks(n)) => n.clone(),
        Ok(Protection::NoChecks | Protection::NotProtected) => Vec::new(),
        Ok(Protection::Hidden(_)) | Err(_) => return None,
    };
    let (rulesets, _) = branch.rules.as_ref().ok()?;
    let all: BTreeSet<String> = protection.into_iter().chain(rulesets.clone()).collect();
    Some(all.into_iter().collect())
}

/// Read the repository and derive the proposal, for `setup` and for the preparation `makibad`
/// makes at the secretary's request (Issue 1584). `door` is asked only to read (`config get`,
/// `status`, `goal show`): nothing is kept or applied here.
pub(super) fn read_proposal(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    cancel: &AtomicBool,
) -> Result<Reading, Failure> {
    let usage = |e: String| (ErrorKind::Usage, e);
    let Some((owner, name)) = super::project::parse_repo(repo) else {
        return Err(usage(format!(
            "repo is OWNER/NAME of a GitHub repository, not {repo:?}"
        )));
    };
    if let Some(s) = slug {
        super::door::plain_name("slug", s).map_err(|e| usage(e.message))?;
    }
    let owner_lc = owner.to_ascii_lowercase();
    let repo_lc = repo.to_ascii_lowercase();

    // makiba first, so a caller the door refuses reads nothing from GitHub.
    let owners = stored(&door(
        "config",
        json!({"action": "get", "key": "allowed_repo_owners"}),
    )?);
    let status = door("status", json!({}))?;
    let projects: Vec<(String, String)> = status["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some((
                p["slug"].as_str()?.to_string(),
                repo_named(p["repo"].as_str().unwrap_or_default()),
            ))
        })
        // A project with no repository holds no other repository's slug: `project` gives it one.
        .filter(|(_, r)| !r.is_empty())
        .collect();
    let registered = projects
        .iter()
        .find(|(_, r)| *r == repo_lc)
        .map(|(s, _)| s.clone());

    let mut questions = Vec::new();
    // What the kept proposal says besides its items.
    let mut notes: Vec<Value> = Vec::new();
    // The slug, and why; None when it cannot be chosen.
    let chosen: Option<(String, &str)> = match (slug, &registered) {
        (Some(s), Some(r)) if s != r => {
            notes.push(json!({"kind": "other_name", "x": r}));
            questions.push(format!(
                "{repo} is registered as project {r}, not {s}: which slug is meant?"
            ));
            None
        }
        (_, Some(r)) => Some((r.clone(), "registered")),
        (Some(s), None) => match projects.iter().find(|(p, _)| p == s) {
            Some((_, other)) => {
                notes.push(json!({"kind": "taken", "x": s}));
                questions.push(format!(
                    "project {s} names {other}: name another slug with --slug"
                ));
                None
            }
            None => Some((s.to_string(), "the slug given with --slug")),
        },
        (None, None) => {
            let s = name.to_ascii_lowercase();
            let taken = projects.iter().find(|(p, _)| *p == s);
            match (super::door::plain_name("slug", &s), taken) {
                (Ok(()), None) => Some((s, "the slug is the repository's name")),
                (Err(_), _) => {
                    notes.push(json!({"kind": "invalid", "x": name}));
                    questions.push(format!(
                        "{name} cannot be a slug: name one with --slug (letters, digits, '.', '_' and '-')"
                    ));
                    None
                }
                (Ok(()), Some((_, other))) => {
                    notes.push(json!({"kind": "taken", "x": s}));
                    questions.push(format!(
                        "project {s} names {other}: name another slug with --slug"
                    ));
                    None
                }
            }
        }
    };
    let stored_hosts = match &chosen {
        Some((s, _)) => Some(stored(&door(
            "config",
            json!({"action": "get", "key": "network_hosts", "project": s}),
        )?)),
        None => None,
    };
    // Issue 1996: the project's kept list, by slug (registered or not). A door that does not
    // know the key (older than this) is proposed no tool groups.
    let stored_reads = match &chosen {
        Some((s, _)) => door(
            "config",
            json!({"action": "get", "key": crate::agents::tool_groups::READS_KEY, "project": s}),
        )
        .ok()
        .map(|v| stored(&v)),
        None => None,
    };

    let goals = door("goal", json!({"action": "show", "repo": repo}));

    let (branch, hosts, ready) = read_github(gh, repo, cancel)?;
    questions.extend(hosts.questions.iter().cloned());
    let say = registered.is_none().then(|| {
        let lang = status["conversation_language"].as_str().unwrap_or("en");
        crate::words::Words::new(lang).get(if ready.publishes {
            "setup.publish_only"
        } else {
            "setup.no_ci"
        })
    });
    let ci_reported = ready.whole && !ready.unread;
    let ci_words = if registered.is_some() {
        None
    } else if ready.publishes {
        Some("publish_only")
    } else {
        ready.no_ci().then_some("no_ci")
    };
    let trust_list = ready.trust_list;
    let whole = ready.whole;
    let test_folders = ready.test_folders.clone();
    let signers = ready.signers.clone();
    // Issue 2327: the project's `repository_mode` as the status read shows it (null: not chosen).
    let repository_mode = chosen.as_ref().and_then(|(s, _)| {
        status["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["slug"] == json!(s))
            .and_then(|p| p["repository_mode"].as_str())
    });
    // `limits`: makiba changes no repository setting, so it proposes no ruleset and no checks.
    let limits = repository_mode == Some("limits");
    let history = !limits && matches!(&ready.branch.rules, Ok((_, missing)) if !missing.is_empty());
    let required = if limits {
        None
    } else {
        required_read(&ready.branch)
    };
    let choose_mode = chosen.is_some() && repository_mode.is_none();
    // Issue 1996: each tool group the files show with an entry the kept list lacks.
    let reads_read = stored_reads.clone().unwrap_or_default();
    let reads: Vec<Value> = match &stored_reads {
        Some(had) => ready
            .tools
            .iter()
            .filter(|(g, _)| {
                crate::agents::tool_groups::paths_of(g).is_some_and(|entries| {
                    entries.iter().any(|e| {
                        !parts(had).contains(&crate::agents::tool_groups::spelled(e).as_str())
                    })
                })
            })
            .map(|(g, sources)| json!({"group": g, "sources": sources}))
            .collect(),
        None => Vec::new(),
    };
    let req = requirements::record(&ready.requirements(), repository_mode);
    let words = crate::words::Words::new(status["conversation_language"].as_str().unwrap_or("en"));
    let (ready, ready_questions) = ready_lines(&branch, &ready, say, goals, &req, &words);
    questions.extend(ready_questions);

    // The proposal, as it is kept.
    let add_owner = !parts(&owners).contains(&owner_lc.as_str());
    let had = stored_hosts.unwrap_or_default();
    let new: Vec<Value> = match &chosen {
        Some(_) => hosts
            .proposed
            .iter()
            .filter(|(h, _)| !parts(&had).contains(&h.as_str()))
            .map(|(h, sources)| {
                json!({"host": h, "sources": sources.values().cloned().collect::<Vec<_>>()})
            })
            .collect(),
        None => Vec::new(),
    };
    let refused = hosts.refused.keys();
    notes.extend(refused.map(|h| json!({"kind": "refused", "x": h})));
    let unread = hosts.unread.iter();
    notes.extend(unread.map(|p| json!({"kind": "unread", "path": p})));
    if hosts.cut {
        notes.push(json!({"kind": "cut"}));
    }
    notes.push(json!({"kind": "more"}));
    let mut record = json!({
        "repo": repo,
        "slug": chosen.as_ref().map(|(s, _)| s),
        "slug_why": chosen.as_ref().map(|(_, why)| why),
        "register": chosen.is_some() && registered.is_none(),
        "ci_reported": ci_reported,
        "add_owner": add_owner,
        "owners_read": owners,
        "hosts_read": had,
        "hosts": new,
        "notes": notes,
        "requirements": req,
    });
    if !reads.is_empty() {
        record["reads"] = reads.into();
        record["reads_read"] = reads_read.into();
    }
    Ok(Reading {
        record,
        ci_words,
        branch,
        lang: status["conversation_language"]
            .as_str()
            .unwrap_or("en")
            .to_string(),
        choose: chosen.as_ref().is_some_and(|(s, _)| {
            !status["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["slug"] == json!(s) && p["merge_approval_mode_set"].is_string())
        }),
        choose_mode,
        trust_list,
        trust_place: if limits {
            super::design_approval::TRUST_FILES[1]
        } else {
            TRUST_FILE
        },
        whole,
        test_folders,
        signers,
        refused: hosts.refused,
        ready,
        questions,
        history,
        required,
    })
}

/// Issue 1865: [`read_proposal`] for the preparation `makibad` makes at the secretary's request,
/// the record also holding what [`run_offering`] applies after the door's items: the default
/// branch as read, the checks it requires, the missing history rules, and the pull request's files
/// with the commit they were read at. The approval key is not read here: whether its line is in
/// the signers file is left `unknown` where the file is there. With the word of how a change is
/// checked there.
pub(super) fn read_kept(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    cancel: &AtomicBool,
) -> Result<(Value, Option<&'static str>), Failure> {
    let reading = read_proposal(repo, slug, gh, door, cancel)?;
    let mut record = reading.record;
    record["branch"] = reading.branch.clone().into();
    let project = record["slug"].as_str().map(String::from);
    if let (Some(p), Some(read)) = (project, &reading.required)
        && !read.is_empty()
        && let Some((_, value, had)) = checks_item(&p, read, door)?
    {
        record["checks"] = json!({"value": value, "had": had});
    }
    if reading.history {
        record["ruleset"] = true.into();
    }
    // Diff review round 1: a commit that cannot be read leaves the pull request out, and says why
    // (`pull_unread`, which the notice to the secretary carries), never as nothing to apply.
    let commit = match reading.whole {
        true => match branch_commit(gh, repo, &reading.branch, cancel) {
            Ok(c) => Some(c),
            Err(e) => {
                record["pull_unread"] = format!(
                    "cannot read the commit of {} ({})",
                    shown(&reading.branch),
                    shown(&e)
                )
                .into();
                None
            }
        },
        false => None,
    };
    if let Some(commit) = commit {
        record["commit"] = commit.into();
        let trust = (!reading.trust_list).then(|| proposed_trust_list(&reading.test_folders));
        let line = if reading.signers.is_some() {
            "unknown"
        } else {
            "missing"
        };
        record["pull"] = json!({"trust_list": trust, "trust_file": reading.trust_place, "signers": reading.signers, "line": line});
    }
    Ok((record, reading.ci_words))
}

/// Issue 1865: the items of a kept read that are applied after the door's, each on its own, in
/// that order: the required checks, the ruleset, the pull request.
pub(super) fn after_lines(record: &Value) -> Vec<Vec<String>> {
    let mut items = Vec::new();
    let branch = text(record, "branch");
    let checks = &record["checks"];
    if checks.is_object() {
        items.push(vec![checks_line(
            text(record, "slug"),
            text(checks, "value"),
            text(checks, "had"),
            branch,
        )]);
    }
    if record["ruleset"] == json!(true) {
        items.push(vec![ruleset_line(branch)]);
    }
    if let Some(adds) = pull_adds(record) {
        let pull = &record["pull"];
        items.push(vec![format!(
            "pull request to {} from branch {SETUP_BRANCH}: adds {adds}. {LAND_IT} {}",
            text(record, "repo"),
            landing_changes(
                branch,
                pull["trust_list"].is_array(),
                matches!(text(pull, "line"), "missing" | "unknown")
            )
        )]);
    }
    items
}

/// Issue 1912: who lands the pull request and when, as the lists say it.
const LAND_IT: &str =
    "You land it on GitHub, as soon as you have read it: makiba will not merge it or remind you.";

/// Issue 1912: what landing the pull request into `branch` changes, for the trust list and the
/// approval key's line, each only when the pull request adds it.
fn landing_changes(branch: &str, trust_list: bool, line: bool) -> String {
    let branch = shown(branch);
    let mut said = Vec::new();
    if trust_list {
        said.push(format!(
            "Until {branch} has the trust list, every design that waits for approval and every edit of an existing test comes to you. After that, makiba still asks about a design that changes a listed path, and can let some other changes go on without you."
        ));
    }
    if line {
        said.push(format!(
            "If this repository's CI checks the approvals you sign, they can pass it only once {branch} has the key's line."
        ));
    }
    said.join(" ")
}

/// [`landing_changes`] of the files a pull request writes.
fn files_change(branch: &str, files: &[PullFile]) -> String {
    let has = |path: &str| files.iter().any(|f| f.path == path);
    landing_changes(
        branch,
        super::design_approval::TRUST_FILES.into_iter().any(has),
        has(SIGNERS_FILE),
    )
}

/// Issue 2396: move the trust list file of `files`, made for `.github/`, to `.makiba/`, once the
/// project is known to be under `limits`. False when there is none.
fn retarget_trust(files: &mut [PullFile]) -> bool {
    let to = super::design_approval::TRUST_FILES[1];
    match files.iter_mut().find(|f| f.path == TRUST_FILE) {
        Some(f) => {
            f.words = f.words.replacen(TRUST_FILE, to, 1);
            f.path = to;
            true
        }
        None => false,
    }
}

/// Issue 2396: tell the person that the trust list goes to `.makiba/`, not where it was proposed.
fn say_trust_moved(words: &crate::words::Words, out: &mut dyn Write) {
    let to = super::design_approval::TRUST_FILES[1].to_string();
    let _ = writeln!(out, "{}", words.fill("repomode.trust_moved", &[("x", to)]));
}

/// Issue 2396: the place of the trust list a kept `pull` record adds: one of
/// `design_approval::TRUST_FILES`; a record with none says `.github/`, as before.
pub(super) fn trust_place_of(pull: &Value) -> &'static str {
    super::design_approval::TRUST_FILES
        .into_iter()
        .find(|p| pull["trust_file"].as_str() == Some(p))
        .unwrap_or(TRUST_FILE)
}

/// What the kept pull request adds, in words; None when the record holds none.
fn pull_adds(record: &Value) -> Option<String> {
    let pull = &record["pull"];
    if !pull.is_object() {
        return None;
    }
    let mut adds = Vec::new();
    if let Some(list) = pull["trust_list"].as_array() {
        let list: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
        adds.push(format!("{} ({})", trust_place_of(pull), list.join(", ")));
    }
    match text(pull, "line") {
        "missing" => adds.push(format!("the approval key's line to {SIGNERS_FILE}")),
        "unknown" => adds.push(format!(
            "the approval key's line to {SIGNERS_FILE} if it is not there yet"
        )),
        _ => {}
    }
    (!adds.is_empty()).then(|| adds.join(" and "))
}

/// Issue 1865: [`apply_read`], with the items of [`after_lines`] too, applied after the door's as
/// [`run_offering`] applies them: `gh` is the person's, and `offer` holds the approval key's line.
#[allow(clippy::too_many_arguments)]
pub fn apply_read_offering(
    repo: &str,
    slug: &str,
    read: i64,
    yes: bool,
    gh: &str,
    offer: &Offer,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let record = door(
        "setup",
        json!({"action": "show", "repo": repo, "read": read, "slug": slug}),
    )?;
    let items = item_lines(&record);
    let after = after_lines(&record);
    let mut all = items.clone();
    all.extend(after.iter().cloned());
    let mut report = kept_report(repo, read, &record, door)?;
    report.push_str(&numbered(&all));
    let (first, last) = (items.len() + 1, all.len());
    report.push_str(&match after.len() {
        0 => String::new(),
        1 => format!(
            "Item {first} is applied after the rest, on its own: if it fails, it is said and changes nothing else.\n"
        ),
        _ => format!(
            "Items {first} to {last} are applied after the rest, each on its own: one that fails is said and changes nothing else.\n"
        ),
    });
    if yes {
        show(&report, out)?;
    } else if !asked(report, all.len(), input, out)? {
        return Ok(());
    }
    apply(repo, Some(slug), read, items.len(), (None, None), door, out)?;
    apply_after(&record, gh, offer, door, out, first)
}

/// The kept read's report before its items, as [`apply_read`] and [`apply_read_offering`] show it.
fn kept_report(
    repo: &str,
    read: i64,
    record: &Value,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
) -> Result<String, Failure> {
    let mut report = format!("makiba setup {repo}: read {read}, as kept; nothing changed yet.\n\n");
    // Issue 1584: a read the secretary asked for was never shown in a shell, so the sentence of
    // how a change is checked there is said before the question.
    if let (Some("secretary"), Some(word)) =
        (record["asked_by"].as_str(), record["ci_words"].as_str())
    {
        let status = door("status", json!({}))?;
        let lang = status["conversation_language"].as_str().unwrap_or("en");
        let said = crate::words::Words::new(lang).get(&format!("setup.{word}"));
        report.push_str(&format!("{said}\n\n"));
    }
    Ok(report)
}

/// Apply the kept read's [`after_lines`], numbered from `first`, each on its own and said after its
/// own outcome. None of them when the default branch is no longer the one read.
fn apply_after(
    record: &Value,
    gh: &str,
    offer: &Offer,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    out: &mut dyn Write,
    first: usize,
) -> Result<(), Failure> {
    let count = after_lines(record).len();
    if count == 0 {
        return Ok(());
    }
    let repo = text(record, "repo");
    let kept = text(record, "branch");
    let which = match count {
        1 => format!("{first}"),
        _ => format!("{first} to {}", first + count - 1),
    };
    let path = format!("repos/{repo}");
    let args = ["api", "--hostname", "github.com", &path];
    let now = run_gh(gh, &args, &AtomicBool::new(false))
        .map_err(gh_error)
        .and_then(|t| {
            serde_json::from_str::<Value>(&t).map_err(|e| format!("the answer is not JSON: {e}"))
        })
        .map(|v| text(&v, "default_branch").to_string());
    match now {
        Ok(b) if b == kept => {}
        Ok(b) => {
            let _ = writeln!(
                out,
                "Not applied {which}: the default branch of {repo} is now {}, not {}; run makiba setup again.",
                shown(&b),
                shown(kept)
            );
            return Ok(());
        }
        Err(e) => {
            let _ = writeln!(
                out,
                "Not applied {which}: cannot read the default branch of {repo} ({}); run makiba setup again.",
                shown(&e)
            );
            return Ok(());
        }
    }
    let mut k = first - 1;
    let checks = &record["checks"];
    let ruleset = record["ruleset"] == json!(true);
    // Issue 2327: a project set to `limits` since this read was kept changes no repository
    // setting; the mode is read again here, and a read that fails applies nothing.
    let slug = text(record, "slug");
    if (checks.is_object() || ruleset) && !slug.is_empty() && mode_is_limits(slug, door)? {
        let status = door("status", json!({}))?;
        let lang = status["conversation_language"].as_str().unwrap_or("en");
        let _ = writeln!(
            out,
            "{}",
            crate::words::Words::new(lang).get("repomode.skipped")
        );
        k += usize::from(checks.is_object()) + usize::from(ruleset);
    } else {
        if checks.is_object() {
            k += 1;
            let (value, had) = (text(checks, "value"), text(checks, "had"));
            apply_checks(k, slug, value, had, door, out);
        }
        if ruleset {
            k += 1;
            apply_ruleset(k, gh, repo, out);
        }
    }
    if pull_adds(record).is_none() {
        return Ok(());
    }
    k += 1;
    let commit = text(record, "commit");
    match kept_pull_files(gh, record, offer) {
        Err(why) => {
            let _ = writeln!(out, "Not applied {k}: {why}.");
            Ok(())
        }
        Ok(files) if files.is_empty() => {
            let _ = writeln!(
                out,
                "Nothing to add for {k}: {} is there and the approval key's line is there already.",
                trust_place_of(&record["pull"])
            );
            Ok(())
        }
        Ok(mut files) => {
            // Issue 2396: a project set to `limits` since this read was kept has its trust list in
            // `.makiba/`; the mode is read again here, and a read that fails applies nothing.
            if !slug.is_empty()
                && files.iter().any(|f| f.path == TRUST_FILE)
                && mode_is_limits(slug, door)?
                && retarget_trust(&mut files)
            {
                let status = door("status", json!({}))?;
                let lang = status["conversation_language"].as_str().unwrap_or("en");
                say_trust_moved(&crate::words::Words::new(lang), out);
            }
            match open_pull(gh, repo, kept, commit, &files) {
                Ok(url) => {
                    let _ = writeln!(out, "Applied {k}: pull request {}", shown(&url));
                    Ok(())
                }
                Err(e) => {
                    let _ = writeln!(out, "Not applied {k}: {}.", shown(&e));
                    Err((ErrorKind::Unavailable, e))
                }
            }
        }
    }
}

/// The files of the kept pull request, made from the kept commit: the trust list where it was
/// missing, and the signers file of that commit with the approval key's line where it lacks it. The
/// signers file is read at that commit and must be the one read; one that was missing is made new,
/// so GitHub refuses it where it is there. Empty when nothing is to be added; Err why it is not
/// applied.
fn kept_pull_files(gh: &str, record: &Value, offer: &Offer) -> Result<Vec<PullFile>, String> {
    let repo = text(record, "repo");
    let commit = text(record, "commit");
    let pull = &record["pull"];
    let line = match &offer.signer {
        Ok(line) => line.trim().to_string(),
        Err(e) => return Err(format!("approval key: {}; run makiba up first", shown(e))),
    };
    let mut files = Vec::new();
    if let Some(list) = pull["trust_list"].as_array() {
        let list: Vec<String> = list
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        files.push(trust_file(&list, trust_place_of(pull)));
    }
    let (content, sha) = match pull["signers"].as_str() {
        None => (String::new(), None),
        Some(id) => {
            let path = format!(
                "repos/{repo}/contents/{SIGNERS_FILE}?ref={}",
                path_part(commit)
            );
            let args = ["api", "--hostname", "github.com", &path];
            let file = run_gh(gh, &args, &AtomicBool::new(false))
                .map_err(gh_error)
                .and_then(|t| {
                    serde_json::from_str::<Value>(&t)
                        .map_err(|e| format!("the answer is not JSON: {e}"))
                })
                .map_err(|e| {
                    format!(
                        "cannot read {SIGNERS_FILE} at the commit read ({}); run makiba setup again",
                        shown(&e)
                    )
                })?;
            if text(&file, "sha") != id {
                return Err(format!(
                    "{SIGNERS_FILE} at the commit read is not the file read; run makiba setup again"
                ));
            }
            let not_whole = || {
                format!(
                    "{SIGNERS_FILE} at the commit read is not text GitHub sent whole; run makiba setup again"
                )
            };
            // Diff review round 1: GitHub sends a large file without its content (`encoding`
            // "none"); it is then read raw at the same commit, never taken as empty.
            let bytes = if text(&file, "encoding") == "base64" {
                unbase64(text(&file, "content")).ok_or_else(not_whole)?
            } else {
                let raw = [
                    "api",
                    "--hostname",
                    "github.com",
                    "-H",
                    "Accept: application/vnd.github.raw",
                    &path,
                ];
                run_gh(gh, &raw, &AtomicBool::new(false))
                    .map_err(|e| {
                        format!(
                            "cannot read {SIGNERS_FILE} at the commit read ({}); run makiba setup again",
                            shown(&gh_error(e))
                        )
                    })?
                    .into_bytes()
            };
            if file["size"]
                .as_u64()
                .is_some_and(|n| n != bytes.len() as u64)
            {
                return Err(not_whole());
            }
            let content = String::from_utf8(bytes).map_err(|_| not_whole())?;
            (content, Some(id.to_string()))
        }
    };
    if !content.lines().any(|l| l.trim() == line) {
        let mut content = content;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&line);
        content.push('\n');
        files.push(PullFile {
            path: SIGNERS_FILE,
            content,
            sha,
            words: format!("the approval key's line to {SIGNERS_FILE}"),
        });
    }
    if files.is_empty() {
        return Ok(files);
    }
    match open_from_setup(gh, repo) {
        Ok(None) => Ok(files),
        Ok(Some(number)) => Err(format!(
            "pull request #{number} from {SETUP_BRANCH} is open: land or close it, then run makiba setup again"
        )),
        Err(e) => Err(format!(
            "cannot read whether a pull request from {SETUP_BRANCH} is open ({e})"
        )),
    }
}

/// Standard base64, as GitHub's contents API gives a file: line breaks skipped, padding taken.
pub(crate) fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut n = 0;
    let mut bytes = Vec::new();
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            bytes.push((bits >> n) as u8);
        }
    }
    Some(bytes)
}

/// Read, propose, keep, ask once, apply. `door` sends one request with the caller's key and gives its
/// result or its refusal; `gh` is the program that reads GitHub. Ok when nothing was refused. It
/// offers no pull request: [`run_offering`] does.
pub fn run(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    run_offering(repo, slug, gh, None, door, input, out)
}

/// What the person's own `makiba setup` may open on the repository (Issue 1869): one pull request
/// that adds what is missing of [`TRUST_FILE`] and the approval key's line in [`SIGNERS_FILE`].
pub struct Offer {
    /// The approval key's line for [`SIGNERS_FILE`], or why it cannot be read.
    pub signer: Result<String, String>,
}

/// The branch the pull request is opened from.
const SETUP_BRANCH: &str = "makiba-setup";
/// The signers file of the acceptance check (`docs/acceptance-check.md`).
const SIGNERS_FILE: &str = ".github/acceptance-approvers";
use super::design_approval::TRUST_FILE;
/// The names of a folder that holds tests: the merge gate's one list (Issue 2278).
use super::gate::TEST_FOLDERS;
/// The lines a proposed trust list starts with.
const TRUST_HEADER: &str = "# makiba always asks the person about a design that changes a path listed here.\n\
                            # One path on each line; a folder ends with /\n";

/// The top-most folders of `files` (each ending `/`) whose last name is one of
/// [`TEST_FOLDERS`], sorted, none inside another, each a plain path that the trust list
/// reads as a path: one starting with `#` would read as a comment and protect nothing.
fn test_folders(files: &[&str]) -> Vec<String> {
    let mut found = BTreeSet::new();
    for f in files {
        let parts: Vec<&str> = f.split('/').collect();
        // The last part is the file's own name.
        if let Some(i) = parts[..parts.len() - 1]
            .iter()
            .position(|p| TEST_FOLDERS.contains(p))
        {
            found.insert(format!("{}/", parts[..=i].join("/")));
        }
    }
    found
        .into_iter()
        .filter(|f| super::design_approval::plain(f) && !f.starts_with('#'))
        .collect()
}

/// A file the pull request writes: its path, whole content, and the object id it replaces.
struct PullFile {
    path: &'static str,
    content: String,
    sha: Option<String>,
    /// What the item says it adds.
    words: String,
}

/// Standard base64 with padding, as GitHub's contents API takes a file.
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// The commit of `branch` the pull request is made from and its files, read before the question,
/// so that a branch that moves while it stands does not change what is written (diff review round
/// 2); the questions of what could not be read. No files when the file list is cut short, nothing
/// is missing, a pull request from [`SETUP_BRANCH`] is open, or the commit cannot be read.
fn pull_files(
    gh: &str,
    repo: &str,
    branch: &str,
    // The file list is whole, the trust list is there, the test folders, the signers file's id.
    reading: (bool, bool, &[String], Option<&str>),
    trust_place: &'static str,
    offer: &Offer,
    questions: &mut Vec<String>,
) -> (String, Vec<PullFile>) {
    let files = missing_files(gh, repo, branch, reading, trust_place, offer, questions);
    if files.is_empty() {
        return (String::new(), files);
    }
    match branch_commit(gh, repo, branch, &AtomicBool::new(false)) {
        Ok(sha) => (sha, files),
        Err(e) => {
            let missing = files.iter().map(|f| f.path).collect::<Vec<_>>();
            questions.push(format!(
                "cannot read the commit of {} ({}); {} are not proposed",
                shown(branch),
                shown(&e),
                missing.join(" and ")
            ));
            (String::new(), Vec::new())
        }
    }
}

/// The commit `branch` is at, or why it cannot be read.
fn branch_commit(
    gh: &str,
    repo: &str,
    branch: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let path = format!("repos/{repo}/git/ref/heads/{}", path_part(branch));
    run_gh(gh, &["api", "--hostname", "github.com", &path], cancel)
        .map_err(gh_error)
        .and_then(|t| {
            serde_json::from_str::<Value>(&t).map_err(|e| format!("the answer is not JSON: {e}"))
        })
        .and_then(|v| {
            v["object"]["sha"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "no object.sha".to_string())
        })
}

/// What the pull request would write, before the commit it is made from is read.
fn missing_files(
    gh: &str,
    repo: &str,
    branch: &str,
    reading: (bool, bool, &[String], Option<&str>),
    trust_place: &'static str,
    offer: &Offer,
    questions: &mut Vec<String>,
) -> Vec<PullFile> {
    let (whole, trust_list, folders, signers) = reading;
    if !whole {
        return Vec::new();
    }
    let api = |args: &[&str]| run_gh(gh, args, &AtomicBool::new(false)).map_err(gh_error);
    let mut files = Vec::new();
    if !trust_list {
        files.push(trust_file(&proposed_trust_list(folders), trust_place));
    }
    match &offer.signer {
        Err(e) => questions.push(format!("approval key: {}; run makiba up first", shown(e))),
        Ok(line) => {
            let line = line.trim();
            let had = match signers {
                None => Ok(None),
                Some(sha) => {
                    let path = format!(
                        "repos/{repo}/contents/{SIGNERS_FILE}?ref={}",
                        path_part(branch)
                    );
                    api(&[
                        "api",
                        "--hostname",
                        "github.com",
                        "-H",
                        "Accept: application/vnd.github.raw",
                        &path,
                    ])
                    .map(|t| Some((t, sha.to_string())))
                }
            };
            match had {
                Err(e) => questions.push(format!(
                    "{SIGNERS_FILE}: cannot read it from GitHub ({}); does it hold the approval key's line?",
                    shown(&e)
                )),
                Ok(Some((t, _))) if t.lines().any(|l| l.trim() == line) => {}
                Ok(had) => {
                    let (mut content, sha) = had.unwrap_or_default();
                    if !content.is_empty() && !content.ends_with('\n') {
                        content.push('\n');
                    }
                    content.push_str(line);
                    content.push('\n');
                    files.push(PullFile {
                        path: SIGNERS_FILE,
                        content,
                        sha: (!sha.is_empty()).then_some(sha),
                        words: format!("the approval key's line to {SIGNERS_FILE}"),
                    });
                }
            }
        }
    }
    if files.is_empty() {
        return files;
    }
    let missing = files
        .iter()
        .map(|f| f.path)
        .collect::<Vec<_>>()
        .join(" and ");
    match open_from_setup(gh, repo) {
        Err(e) => {
            questions.push(format!(
                "cannot read whether a pull request from {SETUP_BRANCH} is open ({e}); {missing} are not proposed"
            ));
            Vec::new()
        }
        Ok(None) => files,
        Ok(Some(number)) => {
            questions.push(format!(
                "pull request #{number} from {SETUP_BRANCH} is open; {missing} still missing on {}: land or close it, then run makiba setup again",
                shown(branch)
            ));
            Vec::new()
        }
    }
}

/// The trust list proposed for a repository without one: the built-in paths, then its test
/// folders. Issue 2330: `.makiba/`, built in since, is not proposed; where makiba's lists may
/// live is setup's own question (a follow-up of #2330).
fn proposed_trust_list(folders: &[String]) -> Vec<String> {
    use super::design_approval::{BUILT_IN, MAKIBA_DIR};
    let mut list: Vec<String> = BUILT_IN
        .iter()
        .filter(|b| **b != MAKIBA_DIR)
        .map(|b| b.to_string())
        .collect();
    for f in folders {
        if !list.contains(f) {
            list.push(f.clone());
        }
    }
    list
}

/// The trust list file of `list`, made new.
fn trust_file(list: &[String], place: &'static str) -> PullFile {
    PullFile {
        path: place,
        content: format!("{TRUST_HEADER}{}\n", list.join("\n")),
        sha: None,
        words: format!("{place} ({})", shown(&list.join(", "))),
    }
}

/// The number of the pull request open from [`SETUP_BRANCH`], None when none is; or why it cannot
/// be read, as shown.
fn open_from_setup(gh: &str, repo: &str) -> Result<Option<String>, String> {
    let owner = repo.split('/').next().unwrap_or_default();
    let path = format!("repos/{repo}/pulls?head={owner}:{SETUP_BRANCH}&state=open");
    let args = ["api", "--hostname", "github.com", &path];
    let v = run_gh(gh, &args, &AtomicBool::new(false))
        .map_err(gh_error)
        .and_then(|t| {
            serde_json::from_str::<Value>(&t).map_err(|e| format!("the answer is not JSON: {e}"))
        })
        .map_err(|e| shown(&e))?;
    match v.as_array() {
        None => Err("the answer is not a list".into()),
        Some(a) => Ok(a.first().map(|pr| pr["number"].to_string())),
    }
}

/// Open the pull request of `files` into `branch` with the person's `gh`, its branch made at the
/// commit `sha` they were read at: its URL, or the step that failed and why.
fn open_pull(
    gh: &str,
    repo: &str,
    branch: &str,
    sha: &str,
    files: &[PullFile],
) -> Result<String, String> {
    let api = |args: &[&str]| run_gh(gh, args, &AtomicBool::new(false)).map_err(gh_error);
    let json = |step: &str, t: String| {
        serde_json::from_str::<Value>(&t)
            .map_err(|e| format!("{step}: the answer is not JSON: {e}"))
    };
    api(&[
        "api",
        "-X",
        "POST",
        "-f",
        &format!("ref=refs/heads/{SETUP_BRANCH}"),
        "-f",
        &format!("sha={sha}"),
        "--hostname",
        "github.com",
        &format!("repos/{repo}/git/refs"),
    ])
    .map_err(|e| {
        format!(
            "making branch {SETUP_BRANCH}: {e}. If the branch is there, delete branch {SETUP_BRANCH} on GitHub, then run makiba setup again"
        )
    })?;
    // Diff review round 3: a write GitHub refuses after the branch was made (the default branch
    // moved between the reads) removes the branch again, so the next setup can make it.
    let written = write_and_open(gh, repo, branch, files).map_err(|e| {
        let path = format!("repos/{repo}/git/refs/heads/{SETUP_BRANCH}");
        match api(&["api", "-X", "DELETE", "--hostname", "github.com", &path]) {
            Ok(_) => format!(
                "{e}. The branch {SETUP_BRANCH} is removed again: run makiba setup again"
            ),
            Err(d) => format!(
                "{e}. Removing branch {SETUP_BRANCH} failed too ({d}): delete branch {SETUP_BRANCH} on GitHub, then run makiba setup again"
            ),
        }
    })?;
    let pr = json("opening the pull request", written)?;
    Ok(pr["html_url"].as_str().unwrap_or_default().to_string())
}

/// Write `files` on [`SETUP_BRANCH`] and open the pull request into `branch`: GitHub's answer to
/// the opening, or the step that failed and why.
fn write_and_open(
    gh: &str,
    repo: &str,
    branch: &str,
    files: &[PullFile],
) -> Result<String, String> {
    let api = |args: &[&str]| run_gh(gh, args, &AtomicBool::new(false)).map_err(gh_error);
    for f in files {
        let message = format!("makiba setup: add {}", f.words);
        let mut args = vec![
            "api".to_string(),
            "-X".into(),
            "PUT".into(),
            "-f".into(),
            format!("message={message}"),
            "-f".into(),
            format!("content={}", base64(f.content.as_bytes())),
            "-f".into(),
            format!("branch={SETUP_BRANCH}"),
            "--hostname".into(),
            "github.com".into(),
        ];
        if let Some(sha) = &f.sha {
            args.extend(["-f".into(), format!("sha={sha}")]);
        }
        args.push(format!("repos/{repo}/contents/{}", path_part(f.path)));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        api(&args).map_err(|e| format!("writing {}: {e}", f.path))?;
    }
    let words = files
        .iter()
        .map(|f| f.words.as_str())
        .collect::<Vec<_>>()
        .join(" and ");
    let body = format!(
        "makiba setup {repo} opened this pull request: it adds {words}.\n\nLand it as soon as you have read it: makiba will not merge it or remind you.\n\n{}",
        files_change(branch, files)
    );
    api(&[
        "api",
        "-X",
        "POST",
        "-f",
        "title=makiba setup: trust paths and the approval key's line",
        "-f",
        &format!("head={SETUP_BRANCH}"),
        "-f",
        &format!("base={branch}"),
        "-f",
        &format!("body={body}"),
        "--hostname",
        "github.com",
        &format!("repos/{repo}/pulls"),
    ])
    .map_err(|e| format!("opening the pull request: {e}"))
}

/// [`run`], and with `offer` the pull request of Issue 1869 as the last item, opened after the
/// others are applied, only from here: the kept proposal does not hold it.
pub fn run_offering(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    offer: Option<Offer>,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let Reading {
        record,
        ci_words: _,
        branch,
        lang,
        choose,
        choose_mode,
        trust_list,
        trust_place,
        whole,
        test_folders,
        signers,
        refused,
        ready,
        mut questions,
        history,
        required,
    } = read_proposal(repo, slug, gh, door, &AtomicBool::new(false))?;
    let items = item_lines(&record);
    let (base, mut pull) = match &offer {
        Some(o) => pull_files(
            gh,
            repo,
            &branch,
            (whole, trust_list, &test_folders, signers.as_deref()),
            trust_place,
            o,
            &mut questions,
        ),
        None => (String::new(), Vec::new()),
    };
    let register = record["register"] == json!(true);
    let project = record["slug"].as_str().map(String::from);
    let mut args = record;
    args["action"] = "propose".into();
    let kept = door("setup", args)?;
    // Issue 1868: the items applied after the kept ones, each on its own; never kept. The checks
    // only where the door compares `expect`: an older one would replace a set made meanwhile.
    let checks = match (&project, &required) {
        (Some(p), Some(read)) if !read.is_empty() && kept["checks_expect"] == json!(true) => {
            checks_item(p, read, door)?
        }
        _ => None,
    };
    let mut extra: Vec<String> = Vec::new();
    if let Some((p, value, had)) = &checks {
        extra.push(checks_line(p, value, had, &branch));
    }
    if history {
        extra.push(ruleset_line(&branch));
    }
    // A door of an older makibad takes no answer, so it is not asked for.
    let choose = choose && kept["asking"] == json!(true);
    // Issue 2327: a door of an older makibad takes no repository mode, so it is not asked for.
    let choose_mode = choose_mode && kept["repository_mode"] == json!(true);
    let read = kept["read"]
        .as_i64()
        .ok_or_else(|| (ErrorKind::Internal, "the door gave no read number".into()))?;

    // The report.
    let mut text = format!(
        "makiba setup {repo}: read from GitHub at {}; nothing changed yet.\n\n",
        shown(&branch)
    );
    let n = items.len();
    let e = extra.len();
    let mut all = items.clone();
    all.extend(extra.iter().map(|l| vec![l.clone()]));
    if !pull.is_empty() {
        let adds = pull
            .iter()
            .map(|f| f.words.as_str())
            .collect::<Vec<_>>()
            .join(" and ");
        let after = if n + e > 0 {
            ", opened after the items above"
        } else {
            ""
        };
        all.push(vec![format!(
            "pull request to {repo} from branch {SETUP_BRANCH}{after}: adds {adds}. {LAND_IT} {}",
            files_change(&branch, &pull)
        )]);
    }
    match (n, e, pull.is_empty()) {
        (0, 0, true) => text.push_str("Nothing to apply.\n"),
        (_, _, true) => text.push_str("Proposed, applied together on yes:\n"),
        (0, _, false) => text.push_str("Proposed on yes:\n"),
        (_, 0, false) if n == 1 => text.push_str("Proposed on one yes: 1, then 2:\n"),
        (_, 0, false) => text.push_str(&format!(
            "Proposed on one yes: 1 to {n} together, then {}:\n",
            n + 1
        )),
        (1, _, false) => text.push_str("Proposed on one yes: 1, then the rest in order:\n"),
        (_, _, false) => text.push_str(&format!(
            "Proposed on one yes: 1 to {n} together, then the rest in order:\n"
        )),
    }
    text.push_str(&numbered(&all));
    let first = n + 1;
    let last = n + e;
    text.push_str(&match e {
        0 => String::new(),
        1 => format!(
            "Item {first} is applied after the rest, on its own: if it fails, it is said and changes nothing else.\n"
        ),
        _ => format!(
            "Items {first} to {last} are applied after the rest, each on its own: one that fails is said and changes nothing else.\n"
        ),
    });
    if !refused.is_empty() {
        text.push_str("Not proposed:\n");
        for (h, (source, why)) in &refused {
            text.push_str(&format!("- {h}: {source}; {why}\n"));
        }
    }
    text.push_str("Readiness (read only, nothing here is applied):\n");
    for l in &ready {
        text.push_str(&format!("- {l}\n"));
    }
    if !questions.is_empty() {
        text.push_str("Questions for you (not guessed):\n");
        for q in &questions {
            text.push_str(&format!("- {q}\n"));
        }
    }
    if all.is_empty() {
        let _ = out.write_all(shown_lines(&text).as_bytes());
        let _ = out.flush();
    } else if !asked(text, all.len(), input, out)? {
        return Ok(());
    }
    let words = crate::words::Words::new(&lang);
    let asking = if choose {
        ask_asking(&words, input, out)?
    } else {
        None
    };
    let mode = if choose_mode {
        ask_repository_mode(&words, input, out)?
    } else {
        None
    };
    if n > 0 || asking.is_some() || mode.is_some() {
        apply(repo, None, read, n, (asking, mode), door, out)?;
    }
    let mut k = n;
    // Issue 2327: `limits` chosen just now ends what was proposed under the question before it:
    // makiba changes no repository setting.
    // A mode set to `limits` meanwhile (the person's `config set` in another shell, while the
    // question stood) counts the same: it is read again here, not taken from the first read.
    let stored_limits = match &project {
        Some(p) if mode.is_none() && (checks.is_some() || history) => mode_is_limits(p, door)?,
        _ => false,
    };
    let limits_now = mode == Some("limits") || stored_limits;
    if limits_now && (checks.is_some() || history) {
        let _ = writeln!(out, "{}", words.get("repomode.skipped"));
    }
    if let Some((p, value, had)) = checks.as_ref().filter(|_| !limits_now) {
        k += 1;
        apply_checks(k, p, value, had, door, out);
    }
    if history && !limits_now {
        k += 1;
        apply_ruleset(k, gh, repo, out);
    }
    if asking.is_some() {
        let when = if register {
            "asking.later"
        } else {
            "asking.set"
        };
        let _ = writeln!(out, "{}", words.get(when));
    }
    if mode.is_some() {
        let when = if register {
            "repomode.later"
        } else {
            "repomode.set"
        };
        let _ = writeln!(out, "{}", words.get(when));
    }
    if pull.is_empty() {
        return Ok(());
    }
    // Issue 2396: `limits` chosen just now, or set meanwhile, puts the trust list in `.makiba/`.
    let limits_for_pull = pull.iter().any(|f| f.path == TRUST_FILE)
        && (mode == Some("limits")
            || match (&project, mode) {
                (Some(p), None) => mode_is_limits(p, door)?,
                _ => false,
            });
    if limits_for_pull && retarget_trust(&mut pull) {
        say_trust_moved(&words, out);
    }
    match open_pull(gh, repo, &branch, &base, &pull) {
        Ok(url) => {
            let _ = writeln!(out, "Applied {}: pull request {}", k + 1, shown(&url));
            Ok(())
        }
        Err(e) => {
            let applied = match n {
                0 => String::new(),
                1 => " 1 is applied.".into(),
                _ => format!(" 1 to {n} are applied."),
            };
            let _ = writeln!(out, "Not applied {}: {}.{applied}", k + 1, shown(&e));
            Err((ErrorKind::Unavailable, e))
        }
    }
}

/// `run`, then the line that adds this organization to the app (Issue 1868), once and last,
/// whatever was answered; `run`'s error, if any, is written to `err` before it. Whether this host
/// gets the line at all is the caller's to decide (Issue 1913): this one always writes it.
pub fn run_then_app(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Failure> {
    run_offering_then_app(repo, slug, gh, None, true, door, input, out, err)
}

/// [`run_offering`], then the app line as [`run_then_app`] writes it, when `app` says so: what
/// `makiba setup` runs.
#[allow(clippy::too_many_arguments)]
pub fn run_offering_then_app(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    offer: Option<Offer>,
    app: bool,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Failure> {
    let done = run_offering(repo, slug, gh, offer, door, input, out);
    if let Err((kind, e)) = &done {
        let _ = writeln!(err, "makiba: {}: {e}", kind.as_str());
        let _ = err.flush();
    }
    if app {
        write_app_line(out);
    }
    done
}

/// The line that adds this organization to the app (Issue 1868).
pub fn write_app_line(out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "app: to see this organization in the app, run on the app's machine: {}",
        crate::base::app::app_register_command(&super::base_session())
    );
    let _ = out.flush();
}

/// The item that sets the project `p`'s `required_checks` to `value`.
fn checks_line(p: &str, value: &str, had: &str, branch: &str) -> String {
    let now = if had.is_empty() { "not set" } else { had };
    format!(
        "required_checks of {p}: {value} (what {} requires; now {now})",
        shown(branch)
    )
}

/// The item that creates the ruleset of [`create_ruleset`].
fn ruleset_line(branch: &str) -> String {
    format!(
        "ruleset of {} on GitHub: \"Restrict deletions\" and \"Block force pushes\", enforcement active, no bypass list (created with your gh login, which can also remove it)",
        shown(branch)
    )
}

/// Item `k`: set the project `p`'s `required_checks` to `value` where it is still `had`, and say
/// how it went.
fn apply_checks(
    k: usize,
    p: &str,
    value: &str,
    had: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    out: &mut dyn Write,
) {
    let args = json!({"action": "set", "key": super::required_checks::KEY,
                      "project": p, "value": value, "expect": had});
    let _ = match door("config", args) {
        Ok(_) => writeln!(out, "Applied {k}."),
        // The door may have set it before its answer was lost: not known.
        Err((ErrorKind::Unavailable | ErrorKind::Internal, e)) => writeln!(
            out,
            "Not known whether {k} was applied: {}. Run makiba config get required_checks --project {p} to see it.",
            shown(&e)
        ),
        Err((kind, e)) => writeln!(
            out,
            "Not applied {k}: {}: {}. Nothing else changed by it.",
            kind.as_str(),
            shown(&e)
        ),
    };
}

/// Item `k`: create the ruleset of [`create_ruleset`] and say how it went.
fn apply_ruleset(k: usize, gh: &str, repo: &str, out: &mut dyn Write) {
    let _ = match create_ruleset(gh, repo) {
        Ok(()) => writeln!(out, "Applied {k}."),
        Err((true, e)) => writeln!(
            out,
            "Not applied {k}: {}. Nothing else changed by it.",
            shown(&e)
        ),
        Err((false, e)) => writeln!(
            out,
            "Not known whether {k} was applied: {}. Look at the repository's rulesets before you run makiba setup again.",
            shown(&e)
        ),
    };
}

/// Issue 1868: the project's `required_checks` to propose, as (project, new value, value read),
/// when the branch's checks `read` differ from it and drop none of it; None otherwise, and for a
/// name the setting would not keep as it is.
fn checks_item(
    project: &str,
    read: &[String],
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
) -> Result<Option<(String, String, String)>, Failure> {
    let kept_as_is = |n: &String| {
        !n.contains(',') && super::required_checks::value(n).as_deref() == Ok(n.as_str())
    };
    if !read.iter().all(kept_as_is) {
        return Ok(None);
    }
    let had = stored(&door(
        "config",
        json!({"action": "get", "key": super::required_checks::KEY, "project": project}),
    )?);
    let old: BTreeSet<&str> = had
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect();
    let new: BTreeSet<&str> = read.iter().map(String::as_str).collect();
    if old == new || !old.is_subset(&new) {
        return Ok(None);
    }
    let value = read.join(",");
    Ok(Some((project.to_string(), value, had)))
}

/// Issue 1868: create the ruleset of the default branch with the two history rules, active, with
/// no bypass, with the person's `gh`. An error is (refused, why): refused when GitHub or `gh` said
/// no, so nothing was made; otherwise it is not known whether it was made.
fn create_ruleset(gh: &str, repo: &str) -> Result<(), (bool, String)> {
    use std::os::unix::fs::OpenOptionsExt;
    let body = json!({
        "name": "makiba history rules",
        "target": "branch",
        "enforcement": "active",
        "bypass_actors": [],
        "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
        "rules": [{"type": "deletion"}, {"type": "non_fast_forward"}],
    });
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!(
        "makiba-ruleset-{}-{nanos}.json",
        std::process::id()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut f| f.write_all(body.to_string().as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err((true, format!("cannot write the ruleset to send it: {e}")));
    }
    let file = path.to_string_lossy().into_owned();
    let path_api = format!("repos/{repo}/rulesets");
    let args = [
        "api",
        "-X",
        "POST",
        &path_api,
        "--input",
        &file,
        "--hostname",
        "github.com",
    ];
    let sent = run_gh(gh, &args, &AtomicBool::new(false));
    let _ = std::fs::remove_file(&path);
    match sent {
        Ok(_) => Ok(()),
        Err(e) => {
            let refused = match &e {
                GhError::Missing => true,
                GhError::Cancelled => false,
                GhError::Failed(f) => f.exit == Some(1) && f.stderr.contains("(HTTP 4"),
            };
            Err((refused, gh_error(e)))
        }
    }
}

/// Ask how much the person wants to be asked: the name of the answer in [`ASKING`], None for any
/// other answer. A question that cannot be shown is an error, and nothing is applied.
fn ask_asking(
    words: &crate::words::Words,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<Option<&'static str>, Failure> {
    let mut text = format!("\n{}\n", words.get("asking.question"));
    for (i, (name, ..)) in ASKING.iter().enumerate() {
        let said = words.get(&format!("asking.{name}"));
        text.push_str(&format!("{}. {said}\n", i + 1));
    }
    text.push_str(&format!("{} ", words.get("asking.type")));
    show(&text, out)?;
    let mut answer = String::new();
    let typed = match input.read_line(&mut answer) {
        Ok(_) => answer.trim(),
        Err(_) => "",
    };
    let name = ASKING
        .iter()
        .enumerate()
        .find(|(i, _)| typed == (i + 1).to_string())
        .map(|(_, (name, ..))| *name);
    if name.is_none() {
        let _ = writeln!(out, "\n{}", words.get("asking.unset"));
    }
    Ok(name)
}

/// Issue 2327: whether the stored `repository_mode` of `project` is `limits`, read now. A read
/// that fails is the caller's error, so nothing is changed on a mode that cannot be told.
fn mode_is_limits(
    project: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
) -> Result<bool, Failure> {
    let got = door(
        "config",
        json!({"action": "get", "key": "repository_mode", "project": project}),
    )?;
    Ok(got["value"] == json!("limits"))
}

/// Issue 2327: ask whether makiba may propose changes to the repository's settings: the name of
/// the answer in `settings::REPOSITORY_MODES`, None for any other answer.
fn ask_repository_mode(
    words: &crate::words::Words,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<Option<&'static str>, Failure> {
    let modes = super::settings::REPOSITORY_MODES;
    let mut text = format!("\n{}\n", words.get("repomode.question"));
    for (i, name) in modes.iter().enumerate() {
        text.push_str(&format!(
            "{}. {}\n",
            i + 1,
            words.get(&format!("repomode.{name}"))
        ));
    }
    text.push_str(&format!("{} ", words.get("repomode.type")));
    show(&text, out)?;
    let mut answer = String::new();
    let typed = match input.read_line(&mut answer) {
        Ok(_) => answer.trim(),
        Err(_) => "",
    };
    let name = modes
        .iter()
        .enumerate()
        .find(|(i, _)| typed == (i + 1).to_string())
        .map(|(_, name)| *name);
    if name.is_none() {
        let _ = writeln!(out, "\n{}", words.get("repomode.unset"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An output that takes nothing, or takes the bytes and loses them at the flush.
    struct Broken {
        at_write: bool,
    }

    impl Write for Broken {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.at_write {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn every_form_of_a_recorded_origin_names_its_repository() {
        for recorded in [
            "Acme/Shop",
            "acme/shop.git",
            "git@github.com:Acme/Shop.git",
            "ssh://git@github.com/acme/shop",
        ] {
            assert_eq!(repo_named(recorded), "acme/shop", "{recorded}");
        }
        assert_eq!(repo_named(""), "");
        assert_eq!(repo_named("/srv/git/Shop"), "/srv/git/shop");
    }

    /// Issue 2327: a kept read applied after the project was set to `limits` applies neither its
    /// checks nor its ruleset, and one whose mode cannot be read applies nothing.
    #[test]
    fn a_kept_read_applied_under_limits_changes_no_repository_setting() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("posts");
        let gh = dir.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\ncase \" $* \" in *' -X '*) echo \"$*\" >> '{}'; exit 0;; esac\necho '{{\"default_branch\": \"main\"}}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let record = json!({"repo": "acme/shop", "slug": "shop", "branch": "main",
            "checks": {"value": "tests", "had": ""}, "ruleset": true});
        let offer = Offer {
            signer: Err("none".into()),
        };
        let gh = gh.display().to_string();
        for (mode, outcome) in [(Some("limits"), "ok"), (None, "err")] {
            let mut sets = 0;
            let mut door = |verb: &str, args: Value| -> Result<Value, Failure> {
                match (verb, args["action"].as_str()) {
                    ("config", Some("get")) if outcome == "err" => {
                        Err((ErrorKind::Internal, "cannot read".into()))
                    }
                    ("config", Some("get")) => Ok(json!({"value": mode})),
                    ("status", _) => Ok(json!({"conversation_language": "en"})),
                    _ => {
                        sets += 1;
                        Ok(json!({}))
                    }
                }
            };
            let mut out = Vec::new();
            let r = apply_after(&record, &gh, &offer, &mut door, &mut out, 1);
            let out = String::from_utf8(out).unwrap();
            assert_eq!(r.is_ok(), outcome == "ok", "{mode:?}: {r:?} {out}");
            assert_eq!(sets, 0, "{mode:?}: {out}");
            assert!(!log.exists(), "{mode:?}: a write was made: {out}");
        }
    }

    #[test]
    fn a_kept_read_that_cannot_be_shown_is_not_applied() {
        for yes in [true, false] {
            for at_write in [true, false] {
                let mut asked_for = Vec::new();
                let mut door = |_: &str, args: Value| -> Result<Value, Failure> {
                    asked_for.push(args["action"].as_str().unwrap_or_default().to_string());
                    Ok(json!({"repo": "acme/shop", "slug": "shop", "register": true}))
                };
                let (kind, why) = apply_read(
                    "acme/shop",
                    "shop",
                    3,
                    yes,
                    &mut door,
                    &mut "y\n".as_bytes(),
                    &mut Broken { at_write },
                )
                .unwrap_err();
                assert_eq!(kind, ErrorKind::Unavailable);
                assert!(why.contains("nothing applied"), "{why}");
                assert_eq!(asked_for, ["show"], "yes={yes} at_write={at_write}");
            }
        }
    }
}
