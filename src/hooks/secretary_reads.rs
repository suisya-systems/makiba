//! The secretary's reads (Issue 2011): `hook secretary-boundary`, matched also on the Read, Grep
//! and Glob tools, lets them read only
//!
//! - the secretary's own folder (`CLAUDE_PROJECT_DIR`), its memory folder
//!   (`secretary_boundary::MEMORY_VAR`, in the hook's command), its launch's temporary folder
//!   (`TMPDIR`) and the copies of the person's attachments (`attachments::ENV`);
//! - the places of its scope (`SCOPE_VAR`, which makibad writes into the launch's settings): the
//!   workers folder, the docs folder and the knowledge folder;
//! - the clone `<repos>/<slug>` of each registered project whose status is `active`, read from
//!   state.db at each call;
//! - each path the person named in the setting `PATHS_KEY`, read from state.db at each call:
//!   `config` is the person's verb alone, so the secretary cannot name one itself; a named path
//!   with a credential-named part, or in a place no read list reaches, is left out (`checked`,
//!   Issue 2101);
//! - the folder of this conversation (`transcript_path` of the payload, without `.jsonl`), where
//!   Claude Code keeps a tool output too large to show.
//!
//! The scope's `deny` (keys, the base's folders, state.db, credential files) is never read, even
//! inside one of these places, and a search whose root holds one is refused. Without the scope,
//! every read is refused; with state.db unreadable, no clone and no named path is let through.
//! The hook only refuses or passes: every deny rule of the settings still applies.
//!
//! The secretary's Bash reads are not judged here: its sandbox holds them (Issue 2032,
//! `Prepare::secretary_read_scope`), denying the home folder and `/mnt` (on macOS `/Volumes`) and
//! reopening its places.
//! The home folder is therefore not among the scope's `deny`.

use super::Refusal;
use super::worker_boundary::{Target, payload_cwd, read_target, resolve};
use crate::agents::read_scope::{self, Lists};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

/// The variable of the secretary's settings that holds its read scope, as JSON.
pub const SCOPE_VAR: &str = "MAKIBA_SECRETARY_READS";

/// The setting that holds the paths the person named for the secretary to read.
pub const PATHS_KEY: &str = "secretary_read_paths";

/// The step a refused read names.
const LINE: crate::lines::Id = crate::lines::S_24;

/// What makibad decides of the secretary's reads at its launch.
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub state_db: PathBuf,
    pub repos: PathBuf,
    pub places: Vec<PathBuf>,
    pub deny: Vec<PathBuf>,
}

impl Scope {
    pub fn to_json(&self) -> Value {
        let list = |v: &[PathBuf]| {
            v.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        };
        json!({
            "state_db": self.state_db.display().to_string(),
            "repos": self.repos.display().to_string(),
            "places": list(&self.places),
            "deny": list(&self.deny),
        })
    }

    /// The scope of `v`, when each field is there, of its type, and every path absolute.
    pub fn from_json(v: &Value) -> Option<Scope> {
        let path = |key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let list = |key: &str| -> Option<Vec<PathBuf>> {
            v.get(key)?
                .as_array()?
                .iter()
                .map(|s| s.as_str().map(PathBuf::from).filter(|p| p.is_absolute()))
                .collect()
        };
        Some(Scope {
            state_db: path("state_db")?,
            repos: path("repos")?,
            places: list("places")?,
            deny: list("deny")?,
        })
    }
}

/// The value `config set secretary_read_paths` stores for `text`: a comma list of absolute paths,
/// each trimmed, empty parts and repeats dropped. A part that is not absolute, holds a `.` or `..`
/// component or a control character is refused, and nothing is set. Empty clears the list.
pub fn paths_value(text: &str) -> Result<String, String> {
    let mut out: Vec<&str> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part.chars().any(char::is_control) {
            return Err(format!("{part:?} holds a control character"));
        }
        if !part.starts_with('/') {
            return Err(format!("{part:?} is not an absolute path"));
        }
        if part.split('/').any(|c| c == "." || c == "..") {
            return Err(format!(
                "{part:?} holds a . or .. part; write the path in full"
            ));
        }
        if !out.contains(&part) {
            out.push(part);
        }
    }
    Ok(out.join(","))
}

/// The paths a stored value of `PATHS_KEY` names.
pub fn named(value: &str) -> Vec<PathBuf> {
    value
        .split(',')
        .map(str::trim)
        .filter(|p| p.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

/// The named paths `paths` the secretary may be granted, and those left out with why (Issue
/// 2101): a path `read_scope::granted_crossing` refuses, for a credential-named part or a place no
/// read list reaches, is left out; `home` stands for `~`. Its Bash sandbox and its file tools both
/// read the named paths through this.
pub fn checked(paths: &[PathBuf], home: &Path) -> (Vec<PathBuf>, Vec<(String, String)>) {
    let mut kept = Vec::new();
    let mut left = Vec::new();
    for p in paths {
        let shown = p.to_string_lossy().into_owned();
        match read_scope::granted_crossing(&shown, home) {
            Some(why) => left.push((shown, why)),
            None => kept.push(p.clone()),
        }
    }
    (kept, left)
}

/// The clones of the active projects and the paths the person named that `checked` keeps (`home`
/// for `~`), from the state.db at `db`; none of either when it cannot be read.
fn recorded(db: &Path, repos: &Path, home: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return (Vec::new(), Vec::new());
    };
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    let slugs: Vec<String> = conn
        .prepare("SELECT slug FROM projects WHERE status = 'active'")
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    let clones = slugs
        .iter()
        .filter(|s| {
            let p = Path::new(s.as_str());
            matches!(
                p.components().collect::<Vec<_>>()[..],
                [Component::Normal(_)]
            )
        })
        .map(|s| repos.join(s))
        .collect();
    let paths = crate::daemon::language::get(&conn, "", PATHS_KEY)
        .ok()
        .flatten()
        .map(|v| checked(&named(&v), home).0)
        .unwrap_or_default();
    (clones, paths)
}

/// The conversation's own folder: `transcript_path` without its `.jsonl`, when it is absolute.
fn conversation(payload: &Value) -> Option<PathBuf> {
    let t = payload.get("transcript_path")?.as_str()?;
    let folder = t.strip_suffix(".jsonl").filter(|f| !f.is_empty())?;
    Path::new(folder)
        .is_absolute()
        .then(|| PathBuf::from(folder))
}

/// Whether the reading tool `tool` may read what `payload` names, with the environment the hook
/// was given.
pub fn file_tool(tool: &str, payload: &Value) -> Result<(), Refusal> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let Some(root) = var("CLAUDE_PROJECT_DIR") else {
        return Err(Refusal::new(
            LINE,
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the secretary's folder is not known",
        ));
    };
    let unknown = |why: String| Refusal::new(LINE, SCOPE_VAR, why);
    let scope = var(SCOPE_VAR).ok_or_else(|| {
        unknown(format!(
            "{SCOPE_VAR} is not set, so the secretary's read scope is not known"
        ))
    })?;
    let scope = serde_json::from_str::<Value>(&scope)
        .ok()
        .as_ref()
        .and_then(Scope::from_json)
        .ok_or_else(|| unknown(format!("{SCOPE_VAR} cannot be read")))?;
    let home = read_scope::home().ok_or_else(|| unknown("no home folder is known".into()))?;
    let cwd = payload_cwd(tool, payload, &root)?;
    let mut allow: Vec<PathBuf> = [
        Some(root.clone()),
        var(super::secretary_boundary::MEMORY_VAR),
        var("TMPDIR"),
        var(crate::daemon::attachments::ENV),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .collect();
    allow.extend(scope.places.iter().cloned());
    let (clones, paths) = recorded(&scope.state_db, &scope.repos, Path::new(&home));
    allow.extend(clones);
    allow.extend(paths);
    allow.extend(conversation(payload));
    let allow = allow.iter().map(|p| resolve(p)).collect();
    let specific = scope.deny.iter().map(|p| resolve(p)).collect();
    let lists = Lists::new(allow, specific);
    let outside = |shown: &str| {
        Refusal::new(
            LINE,
            shown.to_string(),
            format!(
                "{shown} is outside the secretary's places (its own folders, makiba's folders, the registered projects' clones); a folder of the person's is read only when the person names it with `makiba config set {PATHS_KEY} <path>`"
            ),
        )
    };
    let (home, cwd) = (Path::new(&home), Path::new(&cwd));
    match read_target(tool, payload, home, cwd, &outside)? {
        Target::File { path, shown } => match lists.may_read(&path) {
            true => Ok(()),
            false => Err(outside(&shown)),
        },
        Target::Search { root, shown } => match lists.may_search(&root) {
            true => Ok(()),
            false => Err(outside(&shown)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_of_named_paths_keeps_absolute_paths_and_refuses_the_rest() {
        assert_eq!(paths_value(" /a , /b,,/a ").as_deref(), Ok("/a,/b"));
        assert_eq!(paths_value("").as_deref(), Ok(""));
        for bad in ["a/b", "~/x", "/a/../b", "/a/./b", "/a\nb"] {
            assert!(paths_value(bad).is_err(), "{bad:?} was taken");
        }
    }

    #[test]
    fn a_scope_reads_back_what_it_wrote_and_refuses_a_relative_path() {
        let s = Scope {
            state_db: "/s/state.db".into(),
            repos: "/r".into(),
            places: vec!["/w".into()],
            deny: vec!["/k".into()],
        };
        assert_eq!(Scope::from_json(&s.to_json()), Some(s.clone()));
        let mut v = s.to_json();
        v["places"] = json!(["w"]);
        assert_eq!(Scope::from_json(&v), None);
    }
}
