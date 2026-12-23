//! The verb `project` (Issue 184): register a project and have `makibad` fetch its repository.
//!
//! The door checks the request in its own transaction and records it `accepted`; a pass of
//! `makibad` then runs git on a thread of its own (a clone can take minutes) and finishes the
//! command `done` or `failed`, with the project row and a notice to the secretary, in one
//! transaction. An `accepted` row with no thread (a restart) is simply taken again: a clone is
//! made in `<repos>/.<slug>.partial-<command id>` and renamed into place, so a half-made one is
//! never at `<repos>/<slug>` and is made anew.
//!
//! git runs as the person, with no terminal prompt: the person's own git configuration and ssh
//! key, plus the GitHub CLI's stored login for github.com. Hooks are off, submodules are not
//! fetched, LFS content is not downloaded, and only https and ssh are allowed. The request names
//! `OWNER/NAME` only; `makibad` builds the URL.
//!
//! The first registration of a repository whose default branch holds no CI file (Issue 1537), or
//! whose workflows only publish (Issue 1596), puts in that notice the words the secretary tells the
//! person, unless `setup` has told them (`ci_reported`).

use super::door::Response;
use crate::db::Result;
use crate::db::writer::{StateWriter, write_event};
use crate::spec::{AGENT_SECRETARY, DoorError, ErrorKind, Role};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The organization's setting that lists the owners the secretary may fetch from.
pub const OWNERS_KEY: &str = "allowed_repo_owners";
/// Test seam (spec section 2): where `OWNER/NAME` is looked up, default `https://github.com`.
pub const GIT_URL_ENV: &str = "MAKIBA_GIT_URL";
/// A git call that takes longer is killed. ponytail: one limit for every repository; a size
/// check would need the GitHub API.
const GIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

fn refuse(kind: ErrorKind, message: impl Into<String>, hint: impl Into<String>) -> DoorError {
    DoorError {
        kind,
        message: message.into(),
        hint: hint.into(),
    }
}

/// A GitHub owner: letters, digits and `-`, not starting with `-`, at most 39.
fn owner_ok(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `OWNER/NAME`, nothing else: no URL, no path, no `.git`.
pub(super) fn parse_repo(s: &str) -> Option<(&str, &str)> {
    let (owner, name) = s.split_once('/')?;
    let name_ok = (1..=100).contains(&name.len())
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && !name.to_ascii_lowercase().ends_with(".git")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    (owner_ok(owner) && name_ok).then_some((owner, name))
}

/// The value of `allowed_repo_owners` as stored: owners, lowercased, comma-joined; `None` when
/// one of them is not an owner name. An empty value allows no owner again.
pub fn owners_value(v: &str) -> Option<String> {
    if v.trim().is_empty() {
        return Some(String::new());
    }
    let owners: Vec<String> = v
        .split(',')
        .map(|o| o.trim().to_ascii_lowercase())
        .collect();
    owners.iter().all(|o| owner_ok(o)).then(|| owners.join(","))
}

/// The project's setting that lists the network hosts its workers may reach (Issue 244).
pub const HOSTS_KEY: &str = "network_hosts";

/// One entry of `network_hosts`: a host name (lowercase), or `*.` and a name of two labels or
/// more, whose subdomains Claude Code then allows (never the name itself). No scheme, path, port
/// or IP address; GitHub's hosts never.
pub(super) fn host_ok(h: &str) -> std::result::Result<(), String> {
    let name = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = name.split('.').collect();
    let label_ok = |l: &&str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let shaped = name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(label_ok)
        // The last label of a name has a letter: `140.82.112.3` is an address, not a name.
        && labels.last().is_some_and(|l| l.chars().any(|c| c.is_ascii_lowercase()));
    if !shaped {
        return Err(format!(
            "{h:?} is not a host name (letters, digits, - and . only; no scheme, path, port or address; a wildcard only as *.name.tld)"
        ));
    }
    if name == "github.com" || name.ends_with(".github.com") {
        return Err(format!(
            "{h:?}: github.com and its subdomains are never listed for a worker: pushes and GitHub writes go through makibad (line L-K2)"
        ));
    }
    Ok(())
}

/// The value of `network_hosts` as stored: hosts, trimmed, lowercased, comma-joined; or why one
/// is refused. An empty value lists no host.
pub fn hosts_value(v: &str) -> std::result::Result<String, String> {
    if v.trim().is_empty() {
        return Ok(String::new());
    }
    let hosts: Vec<String> = v
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    for h in &hosts {
        host_ok(h)?;
    }
    Ok(hosts.join(","))
}

/// The hosts listed for `project`: none when nothing is set (a project registered before Issue
/// 244 among them).
pub fn hosts_of(c: &rusqlite::Connection, project: &str) -> rusqlite::Result<Vec<String>> {
    let v = super::language::get(c, project, HOSTS_KEY)?.unwrap_or_default();
    Ok(v.split(',')
        .filter(|h| !h.is_empty())
        .map(String::from)
        .collect())
}

/// The project's setting that declares its generators (Issue 2365): the exact Bash command lines
/// whose new files the check after a worker's call keeps and certifies, as a JSON array.
pub const GENERATORS_KEY: &str = "generators";

/// The most generators a project declares, and the longest line of one.
const GENERATORS_MAX: usize = 16;
const GENERATOR_LEN: usize = 512;

/// The value of `generators` as stored: a JSON array of the declared command lines, each trimmed;
/// or why it is refused. An empty value or `[]` declares none and is stored as `[]`.
pub fn generators_value(v: &str) -> std::result::Result<String, String> {
    if v.trim().is_empty() {
        return Ok("[]".into());
    }
    let shape = "a JSON array of whole command lines, such as '[\"make gen\"]'";
    let list: Vec<Value> = serde_json::from_str(v).map_err(|_| format!("{v:?} is not {shape}"))?;
    if list.len() > GENERATORS_MAX {
        return Err(format!(
            "at most {GENERATORS_MAX} generators are declared, not {}",
            list.len()
        ));
    }
    let mut out: Vec<String> = Vec::new();
    for e in &list {
        let Some(line) = e.as_str().map(str::trim) else {
            return Err(format!("{e} is not a command line: the value is {shape}"));
        };
        if line.is_empty() || line.len() > GENERATOR_LEN || line.contains(['\0', '\r', '\n']) {
            return Err(format!(
                "{line:?} is not one command line: non-empty, at most {GENERATOR_LEN} bytes, no line break"
            ));
        }
        if !out.iter().any(|o| o == line) {
            out.push(line.to_string());
        }
    }
    Ok(serde_json::to_string(&out).expect("a list of strings"))
}

/// The generators declared for `project`, as stored; `None` when none is declared.
pub fn generators_of(c: &rusqlite::Connection, project: &str) -> rusqlite::Result<Option<String>> {
    let v = super::language::get(c, project, GENERATORS_KEY)?;
    Ok(v.filter(|v| !v.is_empty() && v != "[]"))
}

/// The project's list of the folders under home its workers may read (Issue 1996): see
/// `tool_groups::READS_KEY`.
pub const READS_KEY: &str = crate::agents::tool_groups::READS_KEY;

/// The `read_paths` of `project`, each a `~/`-spelling (or an absolute path); none while unset.
pub fn reads_of(c: &rusqlite::Connection, project: &str) -> rusqlite::Result<Vec<String>> {
    let v = super::language::get(c, project, READS_KEY)?.unwrap_or_default();
    Ok(super::setup::parts(&v)
        .into_iter()
        .map(String::from)
        .collect())
}

/// Store `value` as the `read_paths` of `project`, in the caller's transaction (Issue 1996): the
/// door's `setup apply` calls it with the paths of the reviewed tool groups, and `accept` with
/// those of the groups a registration names (Issue 2324).
pub(super) fn set_reads(
    w: &StateWriter,
    actor: &str,
    project: &str,
    value: &str,
) -> crate::db::Result<()> {
    write_event(
        w,
        "config_set",
        actor,
        None,
        &json!({"project": project, "key": READS_KEY, "value": value}),
    )?;
    Ok(())
}

/// The canonical origin of a repository, as the project row keeps it.
fn origin_of(owner: &str, name: &str) -> String {
    format!("https://github.com/{owner}/{name}")
}

/// Whether a `project` command for `slug` is still being carried out.
pub(super) fn under_way(w: &StateWriter, slug: &str) -> Result<bool> {
    Ok(w.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM commands WHERE verb = 'project' AND status = 'accepted'
                          AND json_extract(args_json, '$.slug') = ?1)",
        [slug],
        |r| r.get(0),
    )?)
}

/// The door's half, in its transaction: refuse at once, or accept (the command is recorded
/// `accepted` and a pass carries it out).
pub(super) fn accept(
    w: &StateWriter,
    role: Role,
    actor: &str,
    slug: &str,
    repo: &str,
    hosts: Option<&str>,
    groups: &[String],
) -> Response {
    let Some((owner, name)) = parse_repo(repo) else {
        return Err(refuse(
            ErrorKind::Usage,
            format!("repo is OWNER/NAME of a GitHub repository, not {repo:?}"),
            "",
        ));
    };
    let internal = |e: rusqlite::Error| refuse(ErrorKind::Internal, e.to_string(), "");
    // Only the person lists a project's network hosts (Issue 244).
    let hosts = match hosts {
        Some(_) if role != Role::Person => {
            return Err(refuse(
                ErrorKind::Denied,
                "only the person lists a project's network hosts",
                "ask the person: makiba config set network_hosts --project <slug> <hosts>",
            ));
        }
        Some(h) => Some(hosts_value(h).map_err(|m| refuse(ErrorKind::Usage, m, ""))?),
        None => None,
    };
    if role != Role::Person {
        let allowed = super::language::get(w.conn(), "", OWNERS_KEY)
            .map_err(internal)?
            .unwrap_or_default();
        let owner_lc = owner.to_ascii_lowercase();
        if !allowed.split(',').any(|o| o == owner_lc) {
            return Err(refuse(
                ErrorKind::Denied,
                format!("the owner {owner} is not in the organization's {OWNERS_KEY}"),
                "ask the person: they may register it (makiba project) or allow the owner (makiba config set allowed_repo_owners)",
            ));
        }
    }
    let known: Option<Option<String>> = w
        .conn()
        .query_row(
            "SELECT origin_url FROM projects WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let want = format!("{owner}/{name}").to_ascii_lowercase();
    if let Some(Some(url)) = known
        && super::triage::owner_repo_from_url(&url).as_deref() != Some(want.as_str())
    {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("project {slug} is the repository {url}, not {repo}"),
            "a slug names one repository; register this one under another slug",
        ));
    }
    if under_way(w, slug).map_err(|e| refuse(ErrorKind::Internal, e.to_string(), ""))? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("project {slug} is being fetched already"),
            "wait for the notice that it is done",
        ));
    }
    // Issue 2324: the tool groups named at registration, each a key of the fixed table; their
    // folders are checked as `setup apply` checks them and stored after those already kept.
    let reads = reads_named(w, slug, groups)?;
    if let Some(value) = &hosts {
        write_event(
            w,
            "config_set",
            actor,
            None,
            &json!({"project": slug, "key": HOSTS_KEY, "value": value}),
        )
        .map_err(|e| refuse(ErrorKind::Internal, e.to_string(), ""))?;
    }
    if let Some(value) = &reads {
        set_reads(w, actor, slug, value)
            .map_err(|e| refuse(ErrorKind::Internal, e.to_string(), ""))?;
    }
    Ok(json!({"slug": slug, "repo": repo, "status": "accepted"}))
}

/// Issue 2324: the `read_paths` value of `slug` once the groups `groups` are added, `None` when
/// they add nothing. An unknown group, a folder `read_scope::crossing` refuses in makibad's home,
/// or no home refuses the call, as `setup apply` does.
fn reads_named(
    w: &StateWriter,
    slug: &str,
    groups: &[String],
) -> std::result::Result<Option<String>, DoorError> {
    use crate::agents::read_scope;
    if groups.is_empty() {
        return Ok(None);
    }
    let mut entries = Vec::new();
    for g in groups {
        let paths = read_scope::paths_of(g).ok_or_else(|| {
            refuse(
                ErrorKind::Usage,
                format!("{g:?} is no tool group; nothing registered"),
                "",
            )
        })?;
        entries.extend(paths.iter().map(|e| read_scope::spelled(e)));
    }
    let home = read_scope::home().ok_or_else(|| {
        refuse(
            ErrorKind::Unavailable,
            "no home folder is known: the tool groups' folders are read in it; nothing registered",
            "",
        )
    })?;
    let mut value =
        reads_of(w.conn(), slug).map_err(|e| refuse(ErrorKind::Internal, e.to_string(), ""))?;
    let before = value.len();
    for s in entries {
        if let Some(why) = read_scope::crossing(&s, &home) {
            return Err(refuse(
                ErrorKind::Conflict,
                format!("{why}; nothing registered"),
                "",
            ));
        }
        if !value.contains(&s) {
            value.push(s);
        }
    }
    Ok((value.len() > before).then(|| value.join(",")))
}

// ---- the pass ---------------------------------------------------------------------------------

struct Job {
    id: i64,
    slug: String,
    repo: String,
    /// `setup` sent it, having told the person about CI itself.
    ci_reported: bool,
    /// A command `setup`: a preparation the secretary asked for (Issue 1584), not a fetch.
    prepare: bool,
    /// A fetch `makibad` started for a worker's "base is stale" (Issue 1788).
    stale: Option<Stale>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<std::result::Result<Value, DoorError>>,
}

impl Job {
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct Projects {
    repos: PathBuf,
    url: Option<String>,
    gh: String,
    jobs: Vec<Job>,
}

impl Projects {
    /// `repos` is the repositories folder; `$MAKIBA_GIT_URL` and `$MAKIBA_GH` are read here, once.
    pub fn from_env(repos: PathBuf) -> Projects {
        Projects {
            repos,
            url: std::env::var(GIT_URL_ENV).ok().filter(|v| !v.is_empty()),
            gh: super::gh::program(),
            jobs: Vec::new(),
        }
    }

    /// Finish what a thread answered; start a thread for every `accepted` command without one.
    pub fn pass(&mut self, w: &StateWriter) -> Result<()> {
        let mut i = 0;
        while i < self.jobs.len() {
            let r = match self.jobs[i].rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(refuse(
                    ErrorKind::Internal,
                    "the fetch ended without an answer",
                    "",
                )),
            };
            let mut job = self.jobs.remove(i);
            job.stop();
            if job.prepare {
                finish_prepare(w, &job, r)?;
            } else if let Some(stale) = &job.stale {
                finish_stale(w, &job, stale, r)?;
            } else {
                finish(w, &job, r)?;
            }
        }
        let rows: Vec<(i64, String, String)> = {
            let mut st = w.conn().prepare(
                "SELECT id, verb, args_json FROM commands
                 WHERE verb IN ('project', 'setup') AND status = 'accepted' ORDER BY id",
            )?;
            st.query_map([], |r| r.try_into())?
                .collect::<std::result::Result<_, _>>()?
        };
        for (id, verb, args) in rows {
            if self.jobs.iter().any(|j| j.id == id) {
                continue;
            }
            let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
            let slug = args["slug"].as_str().unwrap_or_default().to_string();
            let repo = args["repo"].as_str().unwrap_or_default().to_string();
            let cancel = Arc::new(AtomicBool::new(false));
            let (tx, rx) = channel();
            let prepare = verb == "setup";
            let stale = Stale::from_args(&args);
            let handle = if prepare {
                let known = Known::read(w, args["slug"].as_str(), &repo)?;
                let asked = args["slug"].as_str().map(String::from);
                let (gh, repo, cancel) = (self.gh.clone(), repo.clone(), Arc::clone(&cancel));
                std::thread::spawn(move || {
                    let r = read_for_secretary(&gh, &repo, asked.as_deref(), &known, &cancel);
                    if !cancel.load(Ordering::SeqCst) {
                        let _ = tx.send(r);
                    }
                })
            } else {
                let (repos, url, gh) = (self.repos.clone(), self.url.clone(), self.gh.clone());
                let (slug, repo, cancel) = (slug.clone(), repo.clone(), Arc::clone(&cancel));
                let asked = stale.clone();
                std::thread::spawn(move || {
                    let r = fetch(&repos, url.as_deref(), &gh, id, &slug, &repo, &cancel).map(
                        |mut v| {
                            if let Some(s) = &asked {
                                v["reached"] =
                                    s.reached(&repos, url.as_deref(), &gh, &slug, &cancel);
                            }
                            v
                        },
                    );
                    if !cancel.load(Ordering::SeqCst) {
                        let _ = tx.send(r);
                    }
                })
            };
            self.jobs.push(Job {
                id,
                slug,
                repo,
                ci_reported: args["ci_reported"] == json!(true),
                prepare,
                stale,
                cancel,
                handle: Some(handle),
                rx,
            });
        }
        Ok(())
    }
}

impl Drop for Projects {
    /// A stop: every git under way is killed and its thread joined; the command stays `accepted`
    /// and the next start carries it out again.
    fn drop(&mut self) {
        for j in &mut self.jobs {
            j.stop();
        }
    }
}

/// The command `done` with the project row, or `failed`; and the notice. One transaction.
fn finish(w: &StateWriter, job: &Job, r: std::result::Result<Value, DoorError>) -> Result<()> {
    let line = super::door::line(&r).to_string();
    w.transaction(|w| {
        let body = match &r {
            Ok(v) => {
                let (owner, name) = parse_repo(&job.repo).unwrap_or_default();
                let first: bool = w.conn().query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM projects
                                        WHERE slug = ?1 AND origin_url IS NOT NULL)",
                    [&job.slug],
                    |r| r.get(0),
                )?;
                // The two exclude each other: only a repository with a workflow only publishes.
                let found = if v["no_ci"] == json!(true) {
                    Some(("Its default branch holds no CI file", "setup.no_ci"))
                } else if v["publish_only"] == json!(true) {
                    Some((
                        "The workflows of its default branch start only once a change is in",
                        "setup.publish_only",
                    ))
                } else {
                    None
                };
                let tell = match found.filter(|_| first && !job.ci_reported) {
                    Some((what, word)) => {
                        let lang = super::language::conversation_language(w.conn())?;
                        let words = crate::words::Words::new(lang.as_deref().unwrap_or("en"));
                        format!(
                            " {what} and this is its first registration. Tell the person once, in these words: {}",
                            words.get(word)
                        )
                    }
                    None => String::new(),
                };
                let tell = if first {
                    tell + &hosts_word(w, &job.slug, &v["groups"])?
                } else {
                    tell
                };
                w.ensure_project(&job.slug, None, Some(&origin_of(owner, name)))?;
                w.conn().execute(
                    "UPDATE projects SET origin_url = ?2, default_branch = ?3 WHERE slug = ?1",
                    params![
                        job.slug,
                        origin_of(owner, name),
                        v["default_branch"].as_str()
                    ],
                )?;
                super::door::set_kept_asking(w, &job.slug, &job.repo)?;
                format!(
                    "Project {} ({}) is {}: {} is at {}. You may dispatch into it.{tell}",
                    job.slug,
                    job.repo,
                    if v["action"] == "clone" {
                        "cloned"
                    } else {
                        "fetched"
                    },
                    v["default_branch"].as_str().unwrap_or("?"),
                    v["head"].as_str().unwrap_or("?"),
                )
            }
            Err(e) => format!(
                "Project {} ({}) could not be fetched: {}",
                job.slug, job.repo, e.message
            ),
        };
        settle(w, job, &line, r.as_ref().err(), Some(&body))
    })
}

/// Issue 2745: what a first registration adds to the notice when the project has a tool group
/// and none of the usual hosts of its packages is listed; empty otherwise. The groups are those
/// the clone's files show (`shown`) and those of its `read_paths`, as a worker's launch reopens
/// both. Nothing is listed here: only the person does that.
fn hosts_word(w: &StateWriter, slug: &str, shown: &Value) -> Result<String> {
    use crate::agents::tool_groups::{GROUPS, spelled, without_package_hosts};
    let reads = reads_of(w.conn(), slug)?;
    let groups: Vec<&str> = GROUPS
        .iter()
        .filter(|(g, entries)| {
            shown.as_array().is_some_and(|a| a.iter().any(|s| s == g))
                || entries.iter().any(|e| reads.contains(&spelled(e)))
        })
        .map(|(g, _)| *g)
        .collect();
    let mut list = hosts_of(w.conn(), slug)?;
    let without = without_package_hosts(&groups, &list);
    if without.is_empty() {
        return Ok(String::new());
    }
    for h in without.iter().flat_map(|(_, hosts)| hosts.iter()) {
        if !list.iter().any(|l| l == h) {
            list.push(h.to_string());
        }
    }
    let hosts: Vec<String> = without
        .iter()
        .map(|(g, hosts)| format!("{g}: {}", hosts.join(", ")))
        .collect();
    let lang = super::language::conversation_language(w.conn())?;
    let words = crate::words::Words::new(lang.as_deref().unwrap_or("en"));
    Ok(format!(
        " No usual package host of its tool groups is listed. Tell the person once, in these words: {}",
        words.fill(
            "setup.no_hosts",
            &[
                ("slug", slug.to_string()),
                ("hosts", hosts.join("; ")),
                ("list", list.join(",")),
            ],
        )
    ))
}

/// The command `done` or `failed` with its line, and the notice to the secretary.
fn settle(
    w: &StateWriter,
    job: &Job,
    line: &str,
    failed: Option<&DoorError>,
    body: Option<&str>,
) -> Result<()> {
    w.conn().execute(
        "UPDATE commands SET status = ?2, result_json = ?3, error_kind = ?4,
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1 AND status = 'accepted'",
        params![
            job.id,
            if failed.is_none() { "done" } else { "failed" },
            line,
            failed.map(|e| e.kind.as_str())
        ],
    )?;
    if let Some(body) = body {
        super::door::notice_untasked(w, AGENT_SECRETARY, body)?;
    }
    Ok(())
}

// ---- a worker's "base is stale" (Issue 1788) ---------------------------------------------------

/// What a worker asked for: `origin/<branch>` at or after `need`, or the latest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stale {
    task: String,
    branch: String,
    need: Option<String>,
}

/// The worker's fixed sentence (its rules): `base is stale: need origin/<branch> at or after
/// <sha>`, or `... at or after the latest`. The branch and the sha are checked so that git can
/// take them as they are.
pub fn parse_stale(text: &str) -> Option<(String, Option<String>)> {
    let rest = text
        .trim()
        .strip_prefix("base is stale: need origin/")?
        .trim_end_matches('.');
    let (branch, need) = rest.split_once(" at or after ")?;
    let branch_ok = !branch.is_empty()
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.contains("..")
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    let need = need.trim();
    let need = if need == "the latest" {
        None
    } else if (7..=40).contains(&need.len()) && need.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(need.to_ascii_lowercase())
    } else {
        return None;
    };
    branch_ok.then(|| (branch.to_string(), need))
}

impl Stale {
    fn from_args(args: &Value) -> Option<Stale> {
        Some(Stale {
            task: args["stale_for"].as_str()?.to_string(),
            branch: args["branch"].as_str()?.to_string(),
            need: args["need"].as_str().map(String::from),
        })
    }

    /// After the fetch: the clone's `<branch>` and whether it holds what was asked.
    fn reached(
        &self,
        repos: &Path,
        url: Option<&str>,
        gh: &str,
        slug: &str,
        cancel: &AtomicBool,
    ) -> Value {
        let git = Git {
            gh,
            seam: url,
            cancel,
        };
        let dest = repos.join(slug);
        // The fetch advances the default branch only: any other branch is not known to be current.
        if git
            .run(Some(&dest), &["symbolic-ref", "--short", "HEAD"])
            .ok()
            .as_deref()
            != Some(self.branch.as_str())
        {
            return json!({"head": null, "ok": false});
        }
        let reference = format!("refs/heads/{}", self.branch);
        let Ok(head) = git.run(Some(&dest), &["rev-parse", "--verify", &reference]) else {
            return json!({"head": null, "ok": false});
        };
        let ok = match &self.need {
            None => true,
            Some(sha) => git
                .run(
                    Some(&dest),
                    &[
                        "merge-base",
                        "--is-ancestor",
                        &format!("{sha}^{{commit}}"),
                        &reference,
                    ],
                )
                .is_ok(),
        };
        json!({"head": head, "ok": ok})
    }

    fn asked(&self) -> String {
        format!(
            "{} asked for origin/{} at or after {}",
            crate::spec::worker_agent_id(&self.task),
            self.branch,
            self.need.as_deref().unwrap_or("the latest")
        )
    }
}

/// The door's half, for a worker's send to the secretary: when the text is the fixed sentence and
/// the worker's project can be fetched, the `project` command is recorded `accepted` for the
/// pass, and the send is answered without a message to the secretary. `None` leaves the send as
/// it is: another text, another role, a project with no repository, or a fetch under way.
pub(super) fn base_stale(
    w: &StateWriter,
    role: Role,
    actor: &str,
    to: &str,
    text: &str,
) -> Result<Option<Value>> {
    if role != Role::Worker || to != AGENT_SECRETARY {
        return Ok(None);
    }
    let Some((branch, need)) = parse_stale(text) else {
        return Ok(None);
    };
    let Some(task) = actor.strip_prefix(crate::spec::WORKER_AGENT_PREFIX) else {
        return Ok(None);
    };
    let found: Option<(String, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT p.slug, p.origin_url FROM runs r JOIN projects p ON p.id = r.project_id
             WHERE r.task_id = ?1",
            [task],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((slug, Some(url))) = found else {
        return Ok(None);
    };
    let Some(repo) = super::triage::owner_repo_from_url(&url).filter(|r| parse_repo(r).is_some())
    else {
        return Ok(None);
    };
    // The checks of the secretary's own `project`: an owner the person has not allowed, a slug
    // that is another repository and a fetch under way leave the send as it is.
    if accept(w, role, actor, &slug, &repo, None, &[]).is_err() {
        return Ok(None);
    }
    let args = json!({"slug": slug, "repo": repo, "task": task, "stale_for": task,
                      "branch": branch, "need": need});
    let answer = json!({"slug": slug, "status": "accepted",
                        "base_stale": "makibad fetches the project and tells you when origin is updated"});
    // Not recorded: no fetch is queued, so the send goes to the secretary as it would have.
    Ok(super::door::insert_command(
        w,
        actor,
        "project",
        &args,
        None,
        "accepted",
        &Ok(answer.clone()),
    )
    .map(|_| answer))
}

/// The command `done` or `failed`. The worker is told by `makibad` when its base is there; the
/// secretary is told in every other case.
fn finish_stale(
    w: &StateWriter,
    job: &Job,
    stale: &Stale,
    r: std::result::Result<Value, DoorError>,
) -> Result<()> {
    let line = super::door::line(&r).to_string();
    w.transaction(|w| {
        let asked = stale.asked();
        let body = match &r {
            Err(e) => Some(format!(
                "Project {} ({}) could not be fetched: {}. {asked}: it waits for you.",
                job.slug, job.repo, e.message
            )),
            Ok(v) if v["reached"]["ok"] == json!(true) => {
                let head = v["reached"]["head"].as_str().unwrap_or_default();
                let told = super::push::tell_worker(
                    w,
                    &stale.task,
                    &format!(
                        "origin/{} is updated to {head}: run git fetch origin.",
                        stale.branch
                    ),
                )?;
                (!told).then(|| {
                    format!(
                        "Project {} is fetched: {asked}, and origin/{} is at {head}. makibad did not tell the worker (its run is parked, held or closed): send it \"origin/{} is updated to {head}: run git fetch origin\" if it needs it.",
                        job.slug, stale.branch, stale.branch
                    )
                })
            }
            Ok(v) => Some(format!(
                "Project {} is fetched, but {asked} and origin/{} is {}. The worker waits for you.",
                job.slug,
                stale.branch,
                v["reached"]["head"]
                    .as_str()
                    .map_or("not in the clone".to_string(), |h| format!("at {h}"))
            )),
        };
        settle(w, job, &line, r.as_ref().err(), body.as_deref())
    })
}

// ---- the preparation the secretary asks for (Issue 1584) --------------------------------------

/// What [`super::setup::read_proposal`] asks the door, read on the loop before its thread starts.
struct Known {
    owners: String,
    /// `status`'s `projects` and `conversation_language`.
    status: Value,
    /// `network_hosts` of every slug the reading can choose.
    hosts: std::collections::HashMap<String, String>,
    /// Issue 1865: `required_checks` of every slug the reading can choose.
    checks: std::collections::HashMap<String, String>,
    /// Issue 1996: `read_paths` of every slug the reading can choose, `None` while unset.
    reads: std::collections::HashMap<String, Option<String>>,
}

impl Known {
    fn read(w: &StateWriter, slug: Option<&str>, repo: &str) -> Result<Known> {
        let conn = w.conn();
        let setting = |project: &str, key: &str| {
            Ok::<_, rusqlite::Error>(super::language::get(conn, project, key)?.unwrap_or_default())
        };
        let projects: Vec<(String, Option<String>)> = {
            let mut st =
                conn.prepare("SELECT slug, origin_url FROM projects WHERE status = 'active'")?;
            st.query_map([], |r| r.try_into())?
                .collect::<std::result::Result<_, _>>()?
        };
        let name = parse_repo(repo).map(|(_, n)| n.to_ascii_lowercase());
        let mut hosts = std::collections::HashMap::new();
        let mut checks = std::collections::HashMap::new();
        let mut reads = std::collections::HashMap::new();
        let slugs = projects.iter().map(|(s, _)| s.as_str());
        for s in slugs.chain(slug).chain(name.as_deref()) {
            hosts.insert(s.to_string(), setting(s, HOSTS_KEY)?);
            checks.insert(s.to_string(), setting(s, super::required_checks::KEY)?);
            reads.insert(s.to_string(), super::language::get(conn, s, READS_KEY)?);
        }
        let listed: Vec<Value> = projects
            .iter()
            .map(|(s, url)| json!({"slug": s, "repo": url}))
            .collect();
        let lang = super::language::conversation_language(conn)?;
        Ok(Known {
            owners: setting("", OWNERS_KEY)?,
            status: json!({"projects": listed, "conversation_language": lang}),
            hosts,
            checks,
            reads,
        })
    }
}

/// The thread of a preparation: the proposal as `setup` reads it, with the word of how a change is
/// checked there. The goal ledger is not read: only `setup`'s report says it.
fn read_for_secretary(
    gh: &str,
    repo: &str,
    slug: Option<&str>,
    known: &Known,
    cancel: &AtomicBool,
) -> std::result::Result<Value, DoorError> {
    let mut door = |verb: &str, args: Value| match (verb, args["key"].as_str()) {
        ("config", Some(OWNERS_KEY)) => Ok(json!({"value": known.owners})),
        ("config", Some(HOSTS_KEY)) => {
            let project = args["project"].as_str().unwrap_or_default();
            Ok(json!({"value": known.hosts.get(project)}))
        }
        ("config", Some(super::required_checks::KEY)) => {
            let project = args["project"].as_str().unwrap_or_default();
            Ok(json!({"value": known.checks.get(project)}))
        }
        ("config", Some(READS_KEY)) => {
            let project = args["project"].as_str().unwrap_or_default();
            Ok(json!({"value": known.reads.get(project).cloned().flatten()}))
        }
        ("status", _) => Ok(known.status.clone()),
        _ => Err((ErrorKind::Unavailable, format!("{verb} is not read here"))),
    };
    let (mut record, ci_words) = super::setup::read_kept(repo, slug, gh, &mut door, cancel)
        .map_err(|(kind, why)| refuse(kind, why, ""))?;
    if let Some(word) = ci_words {
        record["ci_words"] = word.into();
    }
    Ok(record)
}

/// The proposal kept with the command `done`, or `failed`; and the notice. One transaction.
fn finish_prepare(
    w: &StateWriter,
    job: &Job,
    r: std::result::Result<Value, DoorError>,
) -> Result<()> {
    // Checked as the person's own `propose` is.
    let r = r.and_then(|record| super::door::setup_checked(&record));
    let repo = &job.repo;
    w.transaction(|w| {
        let (answer, body) = match &r {
            Ok(record) => {
                let read = super::door::keep_asked_setup(w, record)?;
                // Issue 1865: the pull request a commit that could not be read left out.
                let unread = record["pull_unread"].as_str().map(|why| {
                    format!(
                        " The pull request of .github/trust-paths and the approval key's line is not offered: {why}. Prepare again to offer it."
                    )
                });
                let mut body = match record["slug"].as_str() {
                    None => format!(
                        "The preparation of {repo} (read {read}) could not choose a project name. The person's screen says why and offers no approval. Ask the person for a name and prepare again with slug."
                    ),
                    Some(_)
                        if super::setup::item_lines(record).is_empty()
                            && super::setup::after_lines(record).is_empty() =>
                    {
                        format!(
                            "The preparation of {repo} found nothing to apply: nothing waits for the person."
                        )
                    }
                    Some(slug) => format!(
                        "The preparation of {repo} is ready (read {read}, project {slug}). Nothing is set or registered yet. Only the person approves it: on their screen, or with makiba setup {repo} --slug {slug} --read {read} in their own shell. Tell them it waits for their approval."
                    ),
                };
                if record["slug"].is_string() {
                    body.push_str(unread.as_deref().unwrap_or_default());
                }
                // Issue 2328: each requirement of the repository, in the words every surface uses.
                let lines = super::setup_requirements::lines(
                    &record["requirements"],
                    &crate::words::Words::new("en"),
                );
                if !lines.is_empty() {
                    body.push_str("\nWhat the repository has of what makiba asks for:");
                    for l in lines {
                        body.push_str(&format!("\n- {l}"));
                    }
                }
                (Ok(json!({"read": read})), body)
            }
            Err(e) => (
                Err(refuse(e.kind, e.message.clone(), "")),
                format!("The preparation of {repo} failed: {}", e.message),
            ),
        };
        let line = super::door::line(&answer).to_string();
        settle(w, job, &line, answer.as_ref().err(), Some(&body))
    })
}

// ---- the thread -------------------------------------------------------------------------------

/// Clone into `<repos>/<slug>` when it is missing, else fetch and fast-forward its default branch.
fn fetch(
    repos: &Path,
    url: Option<&str>,
    gh: &str,
    id: i64,
    slug: &str,
    repo: &str,
    cancel: &AtomicBool,
) -> std::result::Result<Value, DoorError> {
    let failed = |m: String| refuse(ErrorKind::Unavailable, m, "");
    let conflict = |m: String| refuse(ErrorKind::Conflict, m, "");
    let (owner, name) = parse_repo(repo).ok_or_else(|| failed(format!("bad repo {repo:?}")))?;
    let git = Git {
        gh,
        seam: url,
        cancel,
    };
    let remote = match url {
        Some(base) => format!("{}/{owner}/{name}.git", base.trim_end_matches('/')),
        None => {
            let ssh = super::gh::run_gh(
                gh,
                &["config", "get", "git_protocol", "-h", "github.com"],
                cancel,
            )
            .is_ok_and(|p| p.trim() == "ssh");
            if ssh {
                format!("git@github.com:{owner}/{name}.git")
            } else {
                format!("https://github.com/{owner}/{name}.git")
            }
        }
    };
    let dest = repos.join(slug);
    let action = if dest.exists() {
        let origin = git.run(Some(&dest), &["remote", "get-url", "origin"])?;
        let want = format!("{owner}/{name}").to_ascii_lowercase();
        if origin != remote
            && super::triage::owner_repo_from_url(&origin).as_deref() != Some(want.as_str())
        {
            return Err(conflict(format!(
                "{} is a clone of {origin}, not of {repo}; it is left as it is",
                dest.display()
            )));
        }
        git.run(
            Some(&dest),
            &["fetch", "--no-recurse-submodules", "--prune", "origin"],
        )?;
        // The remote's own default branch, asked anew: a fetch does not move origin/HEAD, and a
        // clone made by hand may not record it at all.
        git.run(Some(&dest), &["remote", "set-head", "origin", "--auto"])?;
        let default = git.run(
            Some(&dest),
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        )?;
        let default = default.strip_prefix("origin/").unwrap_or(&default);
        let head = git.run(Some(&dest), &["symbolic-ref", "--short", "HEAD"])?;
        if default != head {
            return Err(conflict(format!(
                "{} is on {head}, not on the default branch {default}",
                dest.display()
            )));
        }
        if !git
            .run(
                Some(&dest),
                &["status", "--porcelain", "--untracked-files=no"],
            )?
            .is_empty()
        {
            return Err(conflict(format!(
                "{} has uncommitted changes",
                dest.display()
            )));
        }
        git.run(
            Some(&dest),
            &["merge", "--ff-only", &format!("origin/{head}")],
        )?;
        "fetch"
    } else {
        std::fs::create_dir_all(repos).map_err(|e| failed(e.to_string()))?;
        let partial = repos.join(format!(".{slug}.partial-{id}"));
        // Left by an earlier try of this very command (a restart); it is ours.
        if partial.exists() {
            std::fs::remove_dir_all(&partial).map_err(|e| failed(e.to_string()))?;
        }
        let p = partial.to_string_lossy().into_owned();
        let cloned = git.run(
            None,
            &["clone", "--no-recurse-submodules", "--", &remote, &p],
        );
        if let Err(e) = cloned {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(e);
        }
        std::fs::rename(&partial, &dest).map_err(|e| failed(e.to_string()))?;
        "clone"
    };
    let default_branch = git.run(Some(&dest), &["symbolic-ref", "--short", "HEAD"])?;
    let head = git.run(Some(&dest), &["rev-parse", "HEAD"])?;
    // A read that fails fails the command, so the retry is still the first registration.
    let listing = git.run(Some(&dest), &["ls-tree", "-r", "-z", "HEAD"])?;
    let entries: Vec<Value> = listing
        .split('\0')
        .filter_map(|rec| {
            let (meta, path) = rec.split_once('\t')?;
            let mut f = meta.split_whitespace();
            let (mode, kind, sha) = (f.next()?, f.next()?, f.next()?);
            Some(json!({"path": path, "type": kind, "mode": mode, "sha": sha}))
        })
        .collect();
    let no_ci = !entries
        .iter()
        .filter_map(|e| e["path"].as_str())
        .any(super::setup::ci_file);
    let mut unread = None;
    let publishes = super::setup::only_publishes(
        &entries.iter().collect::<Vec<_>>(),
        &default_branch,
        |sha| {
            // Untrimmed: the form is judged on the file as it is, as the merge gate judges it.
            git.raw(Some(&dest), &["cat-file", "blob", sha])
                .map_err(|e| {
                    let message = e.message.clone();
                    unread = Some(e);
                    message
                })
        },
    );
    if let Some(e) = unread {
        return Err(e);
    }
    // A required check keeps the rules for CI, as `setup` reads it; a read that fails is none.
    let publish_only = publishes == Some(true)
        && !super::setup::required(&super::required_checks::readiness(
            gh,
            repo,
            &default_branch,
            cancel,
        ));
    let files: Vec<&str> = entries
        .iter()
        .filter(|e| e["type"] == json!("blob"))
        .filter_map(|e| e["path"].as_str())
        .collect();
    let groups: Vec<&str> = crate::agents::tool_groups::recognise(&files)
        .into_keys()
        .collect();
    Ok(json!({"slug": slug, "repo": repo, "action": action,
              "default_branch": default_branch, "head": head, "no_ci": no_ci,
              "publish_only": publish_only, "groups": groups}))
}

struct Git<'a> {
    gh: &'a str,
    /// The test seam's URL: its scheme is allowed too.
    seam: Option<&'a str>,
    cancel: &'a AtomicBool,
}

impl Git<'_> {
    /// One git call: stdout trimmed, or the failure with git's own words.
    fn run(&self, dir: Option<&Path>, args: &[&str]) -> std::result::Result<String, DoorError> {
        self.raw(dir, args).map(|out| out.trim().to_string())
    }

    /// [`Git::run`] with stdout as git wrote it.
    fn raw(&self, dir: Option<&Path>, args: &[&str]) -> std::result::Result<String, DoorError> {
        let failed = |m: String| refuse(ErrorKind::Unavailable, m, "");
        let mut c = Command::new("git");
        if let Some(d) = dir {
            c.arg("-C").arg(d);
        }
        let mut cfg = vec![
            "core.hooksPath=/dev/null".to_string(),
            "protocol.allow=never".into(),
            "protocol.https.allow=always".into(),
            "protocol.ssh.allow=always".into(),
            "submodule.recurse=false".into(),
            // github.com only: the login never goes to a host a rewrite names.
            format!(
                "credential.https://github.com.helper=!\"{}\" auth git-credential",
                self.gh
            ),
        ];
        if let Some(scheme) = self.seam.and_then(|u| u.split_once("://")).map(|s| s.0) {
            cfg.push(format!("protocol.{scheme}.allow=always"));
        }
        for v in &cfg {
            c.arg("-c").arg(v);
        }
        let mut child = c
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| failed(format!("cannot run git: {e}")))?;
        let reader = |mut p: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut s = Vec::new();
                let _ = p.read_to_end(&mut s);
                String::from_utf8_lossy(&s).into_owned()
            })
        };
        let out = reader(Box::new(child.stdout.take().expect("piped")));
        let err = reader(Box::new(child.stderr.take().expect("piped")));
        let deadline = Instant::now() + GIT_TIMEOUT;
        let status = loop {
            if let Ok(Some(s)) = child.try_wait() {
                break s;
            }
            let stop = if self.cancel.load(Ordering::SeqCst) {
                Some("cancelled: makibad is stopping")
            } else if Instant::now() >= deadline {
                Some("git timed out")
            } else {
                None
            };
            if let Some(why) = stop {
                // SAFETY: a signal to the group of a child this function started.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return Err(failed(format!("git {}: {why}", args[0])));
            }
            std::thread::sleep(super::gh::SLICE);
        };
        let (out, err) = (
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
        );
        if status.success() {
            Ok(out)
        } else {
            Err(failed(format!("git {} failed: {}", args[0], err.trim())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_owner_slash_name_is_a_repository() {
        assert_eq!(parse_repo("acme/widget"), Some(("acme", "widget")));
        assert_eq!(parse_repo("acme/.github"), Some(("acme", ".github")));
        for bad in [
            "acme",
            "acme/widget/x",
            "acme/widget.git",
            "-x/widget",
            "acme/..",
            "acme/-x",
            "https://github.com/acme/widget",
            "git@github.com:acme/widget",
            "../acme/widget",
            "acme/wid get",
        ] {
            assert_eq!(parse_repo(bad), None, "{bad}");
        }
        assert_eq!(owners_value("Acme, other").as_deref(), Some("acme,other"));
        assert_eq!(owners_value("acme,"), None);
        assert_eq!(owners_value(" ").as_deref(), Some(""));
        assert_eq!(owners_value("a/b"), None);
    }
}
