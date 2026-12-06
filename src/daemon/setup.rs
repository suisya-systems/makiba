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
//! - Only `y` or `yes` applies. Each setting is set with `expect`, the value it was read as, so
//!   the door refuses it when it changed in between (a set replaces the whole value).

use super::gh::{GhError, run_gh};
use crate::spec::ErrorKind;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::sync::atomic::AtomicBool;

/// A refusal or failure: its kind and message.
pub type Failure = (ErrorKind, String);

/// The lockfiles whose hosts are not read: each found is a question.
const UNREAD_LOCKFILES: &[&str] = &[
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "Gemfile.lock",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "go.sum",
    "composer.lock",
    "requirements.txt",
];

/// The `source` values of `Cargo.lock` that name crates.io.
const CRATES_IO_SOURCES: &[&str] = &[
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];

/// The hosts Cargo reaches for crates.io: the sparse index and the downloads.
const CRATES_IO_HOSTS: &[&str] = &["index.crates.io", "static.crates.io"];

/// What the read derived for the network hosts.
#[derive(Default)]
struct Hosts {
    /// Host to the sources that name it.
    proposed: BTreeMap<String, BTreeSet<String>>,
    /// Host to the source and why it cannot be listed.
    refused: BTreeMap<String, (String, String)>,
    questions: Vec<String>,
}

impl Hosts {
    fn add(&mut self, host: &str, source: String) {
        let host = host.to_ascii_lowercase();
        match super::project::host_ok(&host) {
            Ok(()) => {
                self.proposed.entry(host).or_default().insert(source);
            }
            Err(why) => {
                self.refused.entry(host).or_insert((source, why));
            }
        }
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
fn shown(s: &str) -> String {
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
            hosts.ask(ask(format!("not JSON makiba can read ({e})")));
            return;
        }
    };
    if !matches!(v["lockfileVersion"].as_i64(), Some(2 | 3)) {
        hosts.ask(ask("makiba reads only lockfileVersion 2 or 3".into()));
        return;
    }
    let Some(packages) = v["packages"].as_object() else {
        hosts.ask(ask("it has no packages object".into()));
        return;
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (key, p) in packages {
        let Some(resolved) = p.get("resolved") else {
            continue;
        };
        match resolved.as_str().and_then(https_host) {
            Some(h) => *counts.entry(h.to_ascii_lowercase()).or_default() += 1,
            None => hosts.ask(format!(
                "{path}: package {key:?} is resolved from {resolved}, a form makiba does not read; which host does it need?"
            )),
        }
    }
    for (h, n) in counts {
        let packages = if n == 1 { "package" } else { "packages" };
        hosts.add(&h, format!("resolved in {path} ({n} {packages})"));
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
                    hosts.add(h, format!("crates.io, named in {path}"));
                }
            }
            (_, Some(Some(h))) => hosts.add(h, format!("a git source in {path}")),
            _ => hosts.ask(format!(
                "{path}: {} is a source makiba does not read; which hosts does it need?",
                shown(rest)
            )),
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

/// Read the repository's default branch and derive its hosts.
fn read_github(gh: &str, repo: &str) -> Result<(String, Hosts), Failure> {
    let cancel = AtomicBool::new(false);
    let api = |args: &[&str]| run_gh(gh, args, &cancel).map_err(gh_error);
    let unavailable = |e: String| (ErrorKind::Unavailable, e);
    let path = format!("repos/{repo}");
    let info: Value = serde_json::from_str(
        &api(&["api", &path]).map_err(|e| unavailable(format!("reading {path}: {e}")))?,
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
        &api(&["api", &path]).map_err(|e| unavailable(format!("reading {path}: {e}")))?,
    )
    .map_err(|e| unavailable(format!("{path}: the answer is not JSON: {e}")))?;
    if tree["truncated"] == json!(true) {
        hosts.ask(
            "GitHub's file list of the repository is cut short, so lockfiles past it were not read: which hosts do they need?".into(),
        );
    }
    let files: Vec<&str> = tree["tree"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == json!("blob"))
        .filter_map(|e| e["path"].as_str())
        .filter(|p| !p.split('/').any(|c| c == "node_modules"))
        .collect();
    for p in files {
        let name = file_name(p);
        let pp = shown(p);
        if UNREAD_LOCKFILES.contains(&name) {
            hosts.ask(format!(
                "{pp}: makiba does not read this lockfile; which hosts does its install reach?"
            ));
            continue;
        }
        if name == "rust-toolchain" || name == "rust-toolchain.toml" {
            hosts.add(
                "static.rust-lang.org",
                format!("rustup downloads the toolchain {pp} pins"),
            );
            continue;
        }
        let npm = name == "package-lock.json" || name == "npm-shrinkwrap.json";
        if !npm && name != "Cargo.lock" {
            continue;
        }
        let content = format!(
            "repos/{repo}/contents/{}?ref={}",
            path_part(p),
            path_part(&branch)
        );
        let text = match api(&["api", "-H", "Accept: application/vnd.github.raw", &content]) {
            Ok(t) => t,
            Err(e) => {
                hosts.ask(format!(
                    "{pp}: cannot read it from GitHub ({}); which hosts does its install reach?",
                    shown(&e)
                ));
                continue;
            }
        };
        if npm {
            npm_lock(&pp, &text, &mut hosts);
        } else {
            cargo_lock(&pp, &text, &mut hosts);
        }
    }
    hosts.ask(
        "Does the build or a test fetch anything else (web fonts, a CDN, an API)? makiba cannot tell from the files.".into(),
    );
    Ok((branch, hosts))
}

/// One item proposed: its line and the door call that applies it.
struct Item {
    lines: Vec<String>,
    verb: &'static str,
    args: Value,
}

fn stored(v: &Value) -> String {
    v["value"].as_str().unwrap_or_default().to_string()
}

/// Read, propose, ask once, apply. `door` sends one request with the caller's key and gives its
/// result or its refusal; `gh` is the program that reads GitHub. Ok when nothing was refused.
pub fn run(
    repo: &str,
    slug: Option<&str>,
    gh: &str,
    door: &mut dyn FnMut(&str, Value) -> Result<Value, Failure>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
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
                p["repo"].as_str().unwrap_or_default().to_ascii_lowercase(),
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
    // The slug, and why; None when it cannot be chosen.
    let chosen: Option<(String, &str)> = match (slug, &registered) {
        (Some(s), Some(r)) if s != r => {
            questions.push(format!(
                "{repo} is registered as project {r}, not {s}: which slug is meant?"
            ));
            None
        }
        (_, Some(r)) => Some((r.clone(), "registered")),
        (Some(s), None) => match projects.iter().find(|(p, _)| p == s) {
            Some((_, other)) => {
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
                    questions.push(format!(
                        "{name} cannot be a slug: name one with --slug (letters, digits, '.', '_' and '-')"
                    ));
                    None
                }
                (Ok(()), Some((_, other))) => {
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

    let (branch, hosts) = read_github(gh, repo)?;
    questions.extend(hosts.questions.iter().cloned());

    // The items.
    let mut items: Vec<Item> = Vec::new();
    let listed: Vec<&str> = owners.split(',').filter(|o| !o.is_empty()).collect();
    if !listed.contains(&owner_lc.as_str()) {
        let value = if owners.is_empty() {
            owner_lc.clone()
        } else {
            format!("{owners},{owner_lc}")
        };
        items.push(Item {
            lines: vec![format!(
                "allowed_repo_owners: {value} ({owner_lc} added: the secretary may then register and fetch it again; this allows every repository of {owner_lc})"
            )],
            verb: "config",
            args: json!({"action": "set", "key": "allowed_repo_owners", "value": value,
                         "expect": owners}),
        });
    }
    if let Some((s, why)) = &chosen {
        if registered.is_none() {
            items.push(Item {
                lines: vec![format!("project {s} for {repo} ({why})")],
                verb: "project",
                args: json!({"slug": s, "repo": repo}),
            });
        }
        let had = stored_hosts.clone().unwrap_or_default();
        let kept: Vec<&str> = had.split(',').filter(|h| !h.is_empty()).collect();
        let new: Vec<(&String, &BTreeSet<String>)> = hosts
            .proposed
            .iter()
            .filter(|(h, _)| !kept.contains(&h.as_str()))
            .collect();
        if !new.is_empty() {
            let mut all: Vec<&str> = kept.clone();
            all.extend(new.iter().map(|(h, _)| h.as_str()));
            let value = all.join(",");
            let mut lines = vec![format!("network_hosts of {s}: {value}")];
            if !kept.is_empty() {
                lines.push(format!("   - {}: already listed", kept.join(", ")));
            }
            for (h, sources) in &new {
                let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
                lines.push(format!("   - {h}: {}", sources.join("; ")));
            }
            items.push(Item {
                lines,
                verb: "config",
                args: json!({"action": "set", "key": "network_hosts", "project": s,
                             "value": value, "expect": had}),
            });
        }
    }

    // The report.
    let mut text = format!(
        "makiba setup {repo}: read from GitHub at {}; nothing changed yet.\n\n",
        shown(&branch)
    );
    if items.is_empty() {
        text.push_str("Nothing to apply.\n");
    } else {
        text.push_str("Proposed, applied together on yes:\n");
        for (i, item) in items.iter().enumerate() {
            text.push_str(&format!("{}. {}\n", i + 1, item.lines[0]));
            for l in &item.lines[1..] {
                text.push_str(&format!("{l}\n"));
            }
        }
    }
    if !hosts.refused.is_empty() {
        text.push_str("Not proposed:\n");
        for (h, (source, why)) in &hosts.refused {
            text.push_str(&format!("- {h}: {source}; {why}\n"));
        }
    }
    if !questions.is_empty() {
        text.push_str("Questions for you (not guessed):\n");
        for q in &questions {
            text.push_str(&format!("- {q}\n"));
        }
    }
    if items.is_empty() {
        let _ = out.write_all(shown_lines(&text).as_bytes());
        let _ = out.flush();
        return Ok(());
    }
    let which = if items.len() == 1 {
        "1".to_string()
    } else {
        format!("1 to {}", items.len())
    };
    text.push_str(&format!("Apply {which}? [y/N] "));
    // A proposal the person could not see is not put to them: nothing is read or applied.
    out.write_all(shown_lines(&text).as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| {
            (
                ErrorKind::Unavailable,
                format!("cannot show the proposal ({e}); nothing applied"),
            )
        })?;

    let mut answer = String::new();
    let yes = input.read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if !yes {
        let _ = writeln!(out, "\nNothing applied.");
        return Ok(());
    }
    for (i, item) in items.into_iter().enumerate() {
        if let Err((kind, e)) = door(item.verb, item.args) {
            let _ = writeln!(
                out,
                "Not applied {}: {}: {e}\nRun makiba setup again.",
                i + 1,
                kind.as_str()
            );
            return Err((kind, e));
        }
        let _ = writeln!(out, "Applied {}.", i + 1);
    }
    Ok(())
}
