//! Issue 2050 (line L-K15): the curator's file tools add no string makibad knows to be private
//! (`private_strings`) to its curated notes or to `skill-candidates.md`.
//!
//! `worker-boundary` calls `check` for every file tool call. It acts only when the hook's command
//! names `VAR` (makibad sets it in the curator's settings alone, `agents::set_private_strings_dir`)
//! and only on Edit, Write, MultiEdit and NotebookEdit whose target lies under `<root>/curated/` or
//! is `<root>/skill-candidates.md`, as spelled or as resolved, `root` being `CLAUDE_PROJECT_DIR`
//! (the curator's knowledge folder). There:
//!
//! - a target that is, or passes through, a symbolic link below the root is refused, so no other
//!   path carries content past the check (makibad also refuses the curator's launch while such an
//!   alias exists, `daemon::prepare`);
//! - an absent or unreadable list is refused (fail closed);
//! - the text the tool would leave is compared with the file's text now, by the push's delta rule
//!   (Issue 2010): a kind whose known values occur more often after than before (a new file's path
//!   below the root counted too) is refused, naming the kind and never the value.
//!
//! The curator's commands are kept out of the same places by its sandbox's `denyWrite`, set by
//! makibad (`agents::deny_sandbox_write`); that half is not measured here.

use super::Refusal;
use super::private_strings::{self, Kind, Known, Tally};
use super::worker_boundary::resolve;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The variable of the hook's command that names the folder of the list (`private_strings::FILE`).
pub const VAR: &str = "MAKIBA_PRIVATE_STRINGS_DIR";

/// The curated notes' folder in the knowledge folder.
pub const CURATED: &str = "curated";

/// The file of skill candidates in the knowledge folder.
pub const CANDIDATES: &str = "skill-candidates.md";

/// The tools that write a file.
const WRITERS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Whether the call `payload` writing `path` (as the tool was given it) may go on, with `root`
/// the agent's folder. Without `VAR` in the environment, every call goes on.
pub fn check(payload: &Value, path: &str, root: &str) -> Result<(), Refusal> {
    let Some(dir) = std::env::var_os(VAR).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !WRITERS.contains(&tool) || root.is_empty() || path.is_empty() {
        return Ok(());
    }
    let given = lexical(Path::new(path));
    let resolved = resolve(Path::new(path));
    let spelled_root = lexical(Path::new(root));
    let real_root = resolve(Path::new(root));
    // The part below the root, as spelled.
    let rel = given
        .strip_prefix(&spelled_root)
        .or_else(|_| given.strip_prefix(&real_root))
        .ok()
        .map(Path::to_path_buf);
    let protected_rel = |rel: &Path| {
        let mut parts = rel.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(first)), Some(_)) => first == CURATED,
            (Some(Component::Normal(only)), None) => only == CANDIDATES,
            _ => false,
        }
    };
    let curated_dirs = [real_root.join(CURATED), resolve(&real_root.join(CURATED))];
    let candidates = [
        real_root.join(CANDIDATES),
        resolve(&real_root.join(CANDIDATES)),
    ];
    let resolved_in = curated_dirs
        .iter()
        .any(|d| resolved.starts_with(d) && resolved != *d)
        || candidates.contains(&resolved);
    let in_scope = rel.as_deref().is_some_and(protected_rel) || resolved_in;
    if !in_scope {
        return Ok(());
    }
    let shown_rel = rel
        .clone()
        .or_else(|| {
            resolved
                .strip_prefix(&real_root)
                .ok()
                .map(Path::to_path_buf)
        })
        .map(|r| r.display().to_string())
        .unwrap_or_else(|| "a file".into());
    let list = private_strings::read(Path::new(&dir)).map_err(|why| {
        Refusal::new(
            crate::lines::L_K15,
            "the list of known private strings",
            format!(
                "{why}; writes under {CURATED}/ and to {CANDIDATES} are refused until makibad writes the list again"
            ),
        )
    })?;
    let shown = private_strings::redact(&shown_rel, &list);
    let through_link = match &rel {
        Some(rel) => resolved != real_root.join(rel),
        None => true,
    };
    if through_link {
        return Err(Refusal::new(
            crate::lines::L_K15,
            shown.clone(),
            format!(
                "{shown} is or passes through a symbolic link; writes through a link are refused under {CURATED}/ and to {CANDIDATES}: write the file at its own path"
            ),
        ));
    }
    let before = match std::fs::read(&resolved) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(Refusal::new(
                crate::lines::L_K15,
                shown.clone(),
                format!(
                    "{shown} cannot be read to compare ({}), so it is not written",
                    e.kind()
                ),
            ));
        }
    };
    let old = String::from_utf8_lossy(before.as_deref().unwrap_or_default()).into_owned();
    let new = after(tool, payload, &old);
    // By tally (Issue 2051): one private repository's name taken out makes no room for another's.
    let mut rise: Vec<(Tally, i64)> = Vec::new();
    let mut add = |pairs: Vec<(Tally, usize)>, sign: i64| {
        for (t, n) in pairs {
            match rise.iter_mut().find(|(tally, _)| *tally == t) {
                Some((_, total)) => *total += sign * n as i64,
                None => rise.push((t, sign * n as i64)),
            }
        }
    };
    add(private_strings::counts(new.as_bytes(), &list), 1);
    if before.is_none() {
        add(private_strings::counts(shown_rel.as_bytes(), &list), 1);
    }
    add(private_strings::counts(old.as_bytes(), &list), -1);
    rise.sort();
    match rise.iter().find(|(_, d)| *d > 0) {
        None => Ok(()),
        Some(&((kind, _), _)) => Err(refused(&shown, kind, new.as_bytes(), &list)),
    }
}

/// The refusal of a write that adds a value of `kind`.
fn refused(shown: &str, kind: Kind, after: &[u8], list: &[Known]) -> Refusal {
    let place = private_strings::line_of_kind(after, list, kind)
        .map(|n| format!(" (first at line {n})"))
        .unwrap_or_default();
    Refusal::new(
        crate::lines::L_K15,
        shown.to_string(),
        format!(
            "{shown} would gain {}{place}; keep operator-private content out of the curated notes and {CANDIDATES} (the curator's rules, item 11)",
            kind.words()
        ),
    )
}

/// The file's text after the call, from its text `before`. Conservative where the tool's own
/// result cannot be known here: an Edit whose old text is not found adds its new text; a
/// NotebookEdit adds its new source.
fn after(tool: &str, payload: &Value, before: &str) -> String {
    let input = payload.get("tool_input").cloned().unwrap_or(Value::Null);
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let edit = |now: String, e: &Value| -> String {
        let (old, new) = (text(e, "old_string"), text(e, "new_string"));
        let all = e
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if old.is_empty() || !now.contains(&old) {
            format!("{now}{new}")
        } else if all {
            now.replace(&old, &new)
        } else {
            now.replacen(&old, &new, 1)
        }
    };
    match tool {
        "Write" => text(&input, "content"),
        "Edit" => edit(before.to_string(), &input),
        "MultiEdit" => input
            .get("edits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .fold(before.to_string(), edit),
        _ => format!("{before}{}", text(&input, "new_source")),
    }
}

/// `path` made absolute (from the current folder) with `.` and `..` applied, links not followed.
fn lexical(path: &Path) -> PathBuf {
    let mut out = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    for c in path.components() {
        match c {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn after_applies_each_tool_as_it_would() {
        let p = |tool: &str, input: Value| json!({"tool_name": tool, "tool_input": input});
        assert_eq!(
            after("Write", &p("Write", json!({"content": "n"})), "o"),
            "n"
        );
        let e = json!({"old_string": "a", "new_string": "b"});
        assert_eq!(after("Edit", &p("Edit", e.clone()), "aa"), "ba");
        let all = json!({"old_string": "a", "new_string": "b", "replace_all": true});
        assert_eq!(after("Edit", &p("Edit", all), "aa"), "bb");
        let missing = json!({"old_string": "z", "new_string": "b"});
        assert_eq!(after("Edit", &p("Edit", missing), "aa"), "aab");
        let multi = json!({"edits": [e, {"old_string": "b", "new_string": "c"}]});
        assert_eq!(after("MultiEdit", &p("MultiEdit", multi), "a"), "c");
        let nb = json!({"new_source": "s"});
        assert_eq!(after("NotebookEdit", &p("NotebookEdit", nb), "o"), "os");
    }

    #[test]
    fn lexical_applies_dots_without_following_links() {
        assert_eq!(lexical(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
    }
}
