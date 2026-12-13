//! The registered projects' repositories in the list of known private strings (Issue 2051, line
//! L-K14): the `OWNER/NAME` of every repository not known to be public joins the machine's strings
//! in `private_strings::FILE`. This is no hook: it is the pass of `makibad` that writes the file,
//! kept beside the list's reader.
//!
//! - Targets: every project with an origin, whatever its status. A github.com repository is one
//!   target whatever the letter case and however many projects name it; any other origin is one of
//!   its own, never read and never public.
//! - The read, `gh api --hostname github.com repos/OWNER/NAME` on a thread, one at a time: once
//!   per start and then `MAKIBA_VISIBILITY_INTERVAL_MS` (default ten minutes) after the last. Only
//!   `"visibility": "public"` is public; a read that fails is private.
//! - A reading that differs from the repository's newest one is recorded (`repo_visibility_read`).
//!   A repository not yet read by this start goes by that record; with none it is private.
//! - The file is written at the start and whenever what it should hold changes. A write that fails
//!   takes the file away if it can and is tried again, and until one succeeds push refuses.
//! - Beside the strings the file holds, for each project, the name a run of it reads the list
//!   without (`own_left_out`, Issue 2084): its git hooks run where state.db cannot be read.

use super::private_strings::{self, Kind, Known, MIN_LEN};
use crate::daemon::gh;
use crate::db::writer::{NewEvent, StateWriter};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The event of a repository's changed reading.
pub const EVENT: &str = "repo_visibility_read";
/// Test seam: the time from one read of a repository to its next.
pub const INTERVAL_ENV: &str = "MAKIBA_VISIBILITY_INTERVAL_MS";
/// A read that takes longer is ended and counts as private.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// `OWNER/NAME` of an origin on github.com, in the URL's letter case.
fn github_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((_, after)) => after.split_once('/')?,
        None => url.split_once(':')?,
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if !host.eq_ignore_ascii_case("github.com")
        || path.trim_end_matches('/').split('/').count() != 2
    {
        return None;
    }
    // Both parts go into an API path as they are.
    let part = |p: &str| {
        !p.bytes().all(|b| b == b'.')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    private_strings::owner_name(path).filter(|r| r.split('/').all(part))
}

/// Which repository a target is: on github.com (`true`) its lowercased `OWNER/NAME`, else
/// (`false`) its whole origin, which therefore never shares a github.com repository's reading.
type Identity = (bool, String);

/// One repository of the registered projects.
struct Target {
    /// `OWNER/NAME` to read on github.com; `None` for any other origin.
    github: Option<String>,
    /// What the list holds while it is not public.
    name: Option<String>,
    /// The newest recorded reading: `(ok, private)`.
    recorded: Option<(bool, bool)>,
    /// This start's newest reading; it differs from `recorded` until it is written.
    seen: Option<(bool, bool)>,
    /// When this start's last read of it ended.
    read_at: Option<Instant>,
}

impl Target {
    /// Public only by a record saying so that no newer reading contradicts.
    fn public(&self) -> bool {
        let says_public = |r: (bool, bool)| !r.1;
        self.recorded.is_some_and(says_public) && self.seen.is_none_or(says_public)
    }
}

struct Job {
    identity: Identity,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<(bool, bool)>,
}

/// The pass of the loop.
pub struct PrivateRepos {
    dir: PathBuf,
    /// The machine's strings, derived at the start; why not, when they could not be.
    machine: Result<Vec<Known>, String>,
    gh: String,
    interval: Duration,
    targets: BTreeMap<Identity, Target>,
    job: Option<Job>,
    /// The list in the file and its map of each project's own name, as this start last wrote
    /// them.
    written: Option<(Vec<Known>, BTreeMap<String, String>)>,
    /// Whether this start wrote the file at all.
    wrote: bool,
    /// The last failure said on stderr.
    said: Option<String>,
}

impl PrivateRepos {
    /// The pass over the hooks folder `dir`; the machine's strings are derived here.
    pub fn from_env(dir: PathBuf) -> PrivateRepos {
        let interval = std::env::var(INTERVAL_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(600), Duration::from_millis);
        PrivateRepos {
            dir,
            machine: private_strings::derive_here(),
            gh: gh::program(),
            interval,
            targets: BTreeMap::new(),
            job: None,
            written: None,
            wrote: false,
            said: None,
        }
    }

    /// The machine's strings every write of this start puts in the file, as derived at the start;
    /// `None` when they could not be (Issue 2050: the curator's launch compares them with now's).
    pub fn machine(&self) -> Option<Vec<Known>> {
        self.machine.as_ref().ok().cloned()
    }

    /// Take in what was read, start the next read due and bring the file up to date. The error is
    /// why the file does not hold what it should: while there is one, nothing may trust it.
    pub fn pass(&mut self, w: &StateWriter) -> Result<(), String> {
        self.harvest(w);
        let done = self.publish(w);
        self.start();
        done
    }

    /// Bring the file up to date with the projects and their readings, without reading GitHub.
    pub fn publish(&mut self, w: &StateWriter) -> Result<(), String> {
        let done = self.write_list(w);
        if let Err(why) = &done
            && self.said.as_ref() != Some(why)
        {
            eprintln!("makibad: the list of known private strings: {why}");
        }
        self.said = done.as_ref().err().cloned();
        done
    }

    fn write_list(&mut self, w: &StateWriter) -> Result<(), String> {
        let file = self.dir.join(private_strings::FILE);
        // No list without the machine's strings: a reader of the file would trust it.
        if let Err(why) = &self.machine {
            let _ = std::fs::remove_file(&file);
            return Err(format!(
                "they could not be derived at makibad's start ({why}); restart makibad once \
                 they can be"
            ));
        }
        let list = self.wanted(w)?;
        // Issue 2084: each project's own name, for its runs' git hooks, which cannot read the
        // projects themselves.
        let origins = origins(w.conn()).map_err(|e| {
            format!("the registered projects cannot be read ({e}); makibad retries")
        })?;
        let own: BTreeMap<String, String> = origins
            .iter()
            .filter_map(|(slug, _)| Some((slug.clone(), own_left_out(&origins, slug)?)))
            .collect();
        let wanted = (list, own);
        if self.written.as_ref() == Some(&wanted) {
            return Ok(());
        }
        if let Err(why) = private_strings::write_with_own(&self.dir, &wanted.0, &wanted.1) {
            let _ = std::fs::remove_file(&file);
            self.written = None;
            let when = if self.wrote {
                "the list could not be brought up to date"
            } else {
                "the list could not be written at makibad's start"
            };
            return Err(format!("{when} ({why}); makibad retries"));
        }
        self.written = Some(wanted);
        self.wrote = true;
        Ok(())
    }

    /// What the file should hold now: the machine's strings, then the repositories' names.
    fn wanted(&mut self, w: &StateWriter) -> Result<Vec<Known>, String> {
        let mut wanted = self.machine.clone()?;
        self.sync(w).map_err(|e| {
            format!("the registered projects cannot be read ({e}); makibad retries")
        })?;
        for t in self.targets.values() {
            // Listed once as a repository's name, whatever a machine string is spelled like:
            // only a repository's entry matches in any letter case.
            if let Some(name) = t
                .name
                .as_ref()
                .filter(|n| !t.public() && n.len() >= MIN_LEN)
                && !wanted
                    .iter()
                    .any(|k| k.kind == Kind::PrivateRepo && k.value.eq_ignore_ascii_case(name))
            {
                wanted.push(Known {
                    kind: Kind::PrivateRepo,
                    value: name.clone(),
                });
            }
        }
        Ok(wanted)
    }

    /// The targets as the `projects` table has them now; a new one takes its newest record.
    fn sync(&mut self, w: &StateWriter) -> rusqlite::Result<()> {
        let urls: Vec<String> = w
            .conn()
            .prepare("SELECT origin_url FROM projects WHERE origin_url IS NOT NULL ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // A failure part way leaves every target, and what this start read of it, as it was.
        let mut registered = BTreeSet::new();
        for url in urls {
            let github = github_repo(&url);
            let identity = match &github {
                Some(repo) => (true, repo.to_ascii_lowercase()),
                None => (false, url.clone()),
            };
            if !self.targets.contains_key(&identity) {
                let target = Target {
                    recorded: match &github {
                        Some(_) => newest(w, &identity.1)?,
                        None => None,
                    },
                    name: github.clone().or_else(|| private_strings::owner_name(&url)),
                    github,
                    seen: None,
                    read_at: None,
                };
                self.targets.insert(identity.clone(), target);
            }
            registered.insert(identity);
        }
        self.targets
            .retain(|identity, _| registered.contains(identity));
        Ok(())
    }

    /// Take in what the thread read, and record every reading not yet recorded.
    fn harvest(&mut self, w: &StateWriter) {
        self.take_read();
        self.record(w);
    }

    fn take_read(&mut self) {
        let Some(job) = &mut self.job else { return };
        let reading = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => (false, true),
        };
        if let Some(h) = job.handle.take() {
            let _ = h.join();
        }
        let identity = job.identity.clone();
        self.job = None;
        let Some(t) = self.targets.get_mut(&identity) else {
            return;
        };
        t.read_at = Some(Instant::now());
        t.seen = Some(reading);
    }

    /// Write each reading that differs from its repository's newest record; one that cannot be
    /// written is tried again at the next pass.
    fn record(&mut self, w: &StateWriter) {
        for (identity, t) in &mut self.targets {
            let Some((ok, private)) = t.seen.filter(|r| t.recorded != Some(*r)) else {
                continue;
            };
            // Only a github.com repository is read, so only one has a reading.
            let payload = json!({"repo": identity.1, "ok": ok, "private": private});
            let appended = w.append_event(&NewEvent {
                kind: EVENT,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            });
            match appended {
                Ok(_) => t.recorded = Some((ok, private)),
                Err(e) => eprintln!("makibad: cannot record a repository's visibility: {e}"),
            }
        }
    }

    /// Start the read due longest: one never read by this start first.
    fn start(&mut self) {
        if self.job.is_some() {
            return;
        }
        let due = self
            .targets
            .iter()
            .filter(|(_, t)| t.read_at.is_none_or(|at| at.elapsed() >= self.interval))
            .filter_map(|(identity, t)| Some((t.read_at, identity, t.github.as_ref()?)))
            .min_by_key(|(at, _, _)| *at);
        let Some((_, identity, repo)) = due else {
            return;
        };
        let (identity, path) = (identity.clone(), format!("repos/{repo}"));
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (gh, stop) = (self.gh.clone(), Arc::clone(&cancel));
        let handle = std::thread::spawn(move || {
            let args = ["api", "--hostname", "github.com", &path];
            let answer = gh::run_gh_for(&gh, &args, &stop, READ_TIMEOUT)
                .ok()
                .and_then(|out| serde_json::from_str::<Value>(&out).ok());
            let visibility = answer.as_ref().and_then(|v| v["visibility"].as_str());
            let _ = tx.send((visibility.is_some(), visibility != Some("public")));
        });
        self.job = Some(Job {
            identity,
            cancel,
            handle: Some(handle),
            rx,
        });
    }
}

impl Drop for PrivateRepos {
    fn drop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(h) = job.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// Where the repository at an origin is: for a URL of a host, the host and the whole path on it
/// (in one letter case on github.com, whose names have none); else the origin itself.
fn place(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let parts = match url.split_once("://") {
        Some((_, after)) => after.split_once('/'),
        None => url.split_once(':').filter(|(a, _)| !a.contains('/')),
    };
    let Some((authority, path)) = parts else {
        return url.to_string();
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.to_ascii_lowercase();
    match host.as_str() {
        "" => url.to_string(),
        "github.com" => format!("{host}/{}", path.to_ascii_lowercase()),
        _ => format!("{host}/{path}"),
    }
}

/// The list as makibad would write it now (Issue 2049): for a reader that finds no file to read.
/// The machine's strings are derived here and the repositories' names go by their records.
pub fn list_now(w: &StateWriter) -> Result<Vec<Known>, String> {
    PrivateRepos::from_env(PathBuf::new()).wanted(w)
}

/// `list` as a run of `project` reads it: without the name of its own repository, which it may
/// write. The name stays where a registered repository somewhere else, on another host or path,
/// has the same one: written, it would name that one too. Every reader of the list for a run goes
/// through `own_left_out`: the push here, the code run's git hooks through the map the file holds
/// (Issue 2084, `private_strings::read_for`).
pub fn without_own(list: Vec<Known>, c: &Connection, project: &str) -> Vec<Known> {
    // What cannot be read leaves the run's own name in: the reader is then stricter.
    let Ok(origins) = origins(c) else {
        return list;
    };
    let Some(name) = own_left_out(&origins, project) else {
        return list;
    };
    list.into_iter()
        .filter(|k| k.kind != Kind::PrivateRepo || !k.value.eq_ignore_ascii_case(&name))
        .collect()
}

/// The name a run of `project` reads the list without, given every project's slug and origin:
/// its own repository's `OWNER/NAME`, unless a registered repository somewhere else has the same
/// one; none when it has no origin or the origin no such name.
fn own_left_out(origins: &[(String, String)], project: &str) -> Option<String> {
    let (_, own) = origins.iter().find(|(slug, _)| slug == project)?;
    let name = private_strings::owner_name(own)?;
    let own = place(own);
    let shared = origins.iter().any(|(_, url)| {
        private_strings::owner_name(url).is_some_and(|n| n.eq_ignore_ascii_case(&name))
            && place(url) != own
    });
    (!shared).then_some(name)
}

/// Each project's slug and origin, of those that have one.
fn origins(c: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    c.prepare("SELECT slug, origin_url FROM projects WHERE origin_url IS NOT NULL ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The newest recorded reading of `repo`: `(ok, private)`.
fn newest(w: &StateWriter, repo: &str) -> rusqlite::Result<Option<(bool, bool)>> {
    let payload: Option<String> = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events
             WHERE kind = ?1 AND json_extract(payload_json, '$.repo') = ?2
             ORDER BY id DESC LIMIT 1",
            [EVENT, repo],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload.map(|p| {
        let v: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
        // Anything but a plain `false` is private.
        (
            v["ok"] == json!(true),
            v["private"].as_bool().unwrap_or(true),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_github_com_origin_is_read() {
        for url in [
            "https://github.com/Stand-In/Repo.One",
            "https://github.com/Stand-In/Repo.One.git",
            "git@github.com:Stand-In/Repo.One.git",
            "ssh://git@github.com/Stand-In/Repo.One",
        ] {
            assert_eq!(
                github_repo(url).as_deref(),
                Some("Stand-In/Repo.One"),
                "{url}"
            );
        }
        for url in [
            "https://example.com/stand-in/repo",
            "https://github.com/stand-in",
            "https://github.com/stand-in/repo/more",
            "https://github.com/stand-in/..",
            "/srv/git/stand-in/repo",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    /// A pass over `dir` with no machine string and nothing read yet.
    fn pass_over(dir: &std::path::Path) -> PrivateRepos {
        let mut p = PrivateRepos::from_env(dir.to_path_buf());
        p.machine = Ok(Vec::new());
        p
    }

    /// Hand `p` the reading `(ok, private)` of `identity` as its thread would.
    fn read(p: &mut PrivateRepos, w: &StateWriter, identity: &str, reading: (bool, bool)) {
        let (tx, rx) = channel();
        tx.send(reading).unwrap();
        p.job = Some(Job {
            identity: (true, identity.into()),
            cancel: Arc::new(AtomicBool::new(false)),
            handle: None,
            rx,
        });
        p.harvest(w);
    }

    /// Diff review round 3: a run may write its own repository's name, but not where another
    /// registered repository, on another host or path, has the same `OWNER/NAME`.
    #[test]
    fn a_same_named_repository_elsewhere_keeps_the_runs_own_name_listed() {
        let own = "https://github.com/stand-in/repo-one";
        let list = vec![Known {
            kind: Kind::PrivateRepo,
            value: "stand-in/repo-one".into(),
        }];
        let cases = [
            // The same repository under another slug, spelled another way: still the run's own.
            ("git@github.com:Stand-In/Repo-One.git", false),
            ("https://github.com/stand-in/other-repo", false),
            ("https://git.example.com/stand-in/repo-one", true),
            ("git@git.example.com:Stand-In/repo-one.git", true),
            ("https://git.example.com/group/stand-in/repo-one", true),
            ("/srv/git/stand-in/repo-one", true),
            ("stand-in/repo-one", true),
        ];
        for (other, stays) in cases {
            let dir = tempfile::tempdir().unwrap();
            let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            w.ensure_project("p", None, Some(own)).unwrap();
            w.ensure_project("q", None, Some(other)).unwrap();
            let kept = without_own(list.clone(), w.conn(), "p");
            assert_eq!(!kept.is_empty(), stays, "{other}");
        }
    }

    /// The repositories' names in the list in `dir`.
    fn names(dir: &std::path::Path) -> Vec<String> {
        private_strings::read(dir)
            .unwrap()
            .into_iter()
            .filter(|k| k.kind == Kind::PrivateRepo)
            .map(|k| k.value)
            .collect()
    }

    /// Diff review round 2: an origin that is only a path, spelled as a github.com repository's
    /// name, is a target of its own in either order of registration.
    #[test]
    fn another_origin_never_shares_a_github_repositorys_reading() {
        let urls = ["https://github.com/stand-in/repo-one", "stand-in/repo-one"];
        for order in [urls, [urls[1], urls[0]]] {
            let dir = tempfile::tempdir().unwrap();
            let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            w.append_event(&NewEvent {
                kind: EVENT,
                payload: Some(&json!({"repo": "stand-in/repo-one", "ok": true, "private": false})),
                ..Default::default()
            })
            .unwrap();
            for (slug, url) in ["a", "b"].into_iter().zip(order) {
                w.ensure_project(slug, None, Some(url)).unwrap();
            }
            let hooks = dir.path().join("hooks");
            pass_over(&hooks).publish(&w).unwrap();
            assert_eq!(names(&hooks), ["stand-in/repo-one"], "{order:?}");
        }
    }

    /// Diff review round 2: a repository's name is listed as one though a string of the machine
    /// is spelled the same, so it still matches in any letter case.
    #[test]
    fn a_name_spelled_as_a_machine_string_is_still_listed_as_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("q", None, Some("https://github.com/stand-in/repo-one"))
            .unwrap();
        let hooks = dir.path().join("hooks");
        let mut p = pass_over(&hooks);
        p.machine = Ok(vec![Known {
            kind: Kind::GitName,
            value: "stand-in/repo-one".into(),
        }]);
        p.publish(&w).unwrap();
        assert_eq!(names(&hooks), ["stand-in/repo-one"]);
    }

    /// Diff review round 1: a private reading whose record could not be written is written by a
    /// later pass, so a restart does not go by the older public record.
    #[test]
    fn a_reading_that_could_not_be_recorded_is_recorded_later() {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.ensure_project("q", None, Some("https://github.com/stand-in/repo-one"))
            .unwrap();
        let hooks = dir.path().join("hooks");
        let mut p = pass_over(&hooks);
        p.publish(&w).unwrap();
        read(&mut p, &w, "stand-in/repo-one", (true, false));
        w.conn()
            .execute_batch(
                "CREATE TRIGGER no_events BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'no room'); END",
            )
            .unwrap();
        read(&mut p, &w, "stand-in/repo-one", (true, true));
        w.conn().execute_batch("DROP TRIGGER no_events").unwrap();
        // The next pass, with no read of its own.
        p.harvest(&w);
        let mut restarted = pass_over(&hooks);
        restarted.publish(&w).unwrap();
        let list = private_strings::read(&hooks).unwrap();
        assert!(
            list.iter().any(|k| k.value == "stand-in/repo-one"),
            "{list:?}"
        );
    }
}
