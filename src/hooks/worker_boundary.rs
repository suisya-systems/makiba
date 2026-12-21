//! `makiba hook worker-boundary` (M4-3): a `PreToolUse` hook on the file tools (Edit, Write,
//! MultiEdit, NotebookEdit) that lets them write only inside the agent's own folder and
//! `~/.claude/plans/`, and never the Claude Code settings or MCP configuration in that folder
//! (inventory HK-6, lines L-K4 and L-K5). Ported from claude-org-ja's
//! `.hooks/check-worker-boundary.sh` with the cases of its test.
//!
//! The folder is `CLAUDE_PROJECT_DIR`, which Claude Code gives its hooks: the folder the agent was
//! started in, a worker's worktree. Without it the hook refuses. Paths are compared after
//! resolving symbolic links and `..` (as `realpath -m`), so a path that climbs out is refused.
//! Unlike the original, nothing outside the folder takes a note: a worker hands its note in its
//! done report.
//!
//! A Bash command that writes is bounded by the sandbox's write surface; Issue 2006 adds, through
//! `tracked_write`, the refusal of a Bash write of a file git tracks and of making the keep
//! folder where it is missing, and the file tools' refusal of a write under that missing folder
//! (step S-27).
//!
//! Issue 2050 (line L-K15): for the curator, whose hook command names `private_writes::VAR`, a
//! write under its `curated/` or of its `skill-candidates.md` is also held to `private_writes`.
//!
//! Issue 1995: for the tools that read (Read, Grep, Glob), the hook applies the `allowRead` and
//! `denyRead` lists of the settings file `read_scope::VAR` names, as the sandbox applies them to
//! Bash: a file is read only where those lists let it, and a search only from a folder that holds
//! no denied place. A search pattern that climbs (`..`) is refused. Without the variable or the
//! file, a read is refused. Not measured: whether Claude Code's Glob follows links when it lists
//! (a Read of what it found is checked again).
//!
//! A plan under `~/.claude/plans`, which the file tools may write, is read back beside those
//! lists, but never one with a credential-named part, as spelled or resolved
//! (`read_scope::credential_path`, Issue 2110).
//!
//! Issue 2517: Codex's file tool, `apply_patch`, is held to the folder and the locked files by
//! every path its patch names (`apply_patch::targets`); `~/.claude/plans/` is not open to it.

use super::Refusal;
use crate::agents::read_scope::{self, Lists};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// Files in the folder that configure the agent itself.
pub(crate) const LOCKED: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
];

/// Whether `file` (resolved) is one of the agent's locked files of the folder `root` (resolved):
/// a locked path, or the file a locked path links to. The file tools' check and makibad's `place`
/// (Issue 2461) both judge by it.
pub fn locked(root: &Path, file: &Path) -> bool {
    LOCKED
        .iter()
        .any(|l| file == root.join(l) || file == resolve(&root.join(l)))
}

/// The path the file tool will open, byte for byte (a trimmed name could be another file):
/// `file_path`, or `notebook_path` when `file_path` is absent, null or empty; empty when neither
/// is given. A key read whose value is not a string is refused. `worker-boundary` and
/// `secretary-boundary` both read the path here (Issue 1090).
pub fn tool_path(payload: &Value) -> Result<String, Refusal> {
    let given = |key: &str| match payload.pointer(&format!("/tool_input/{key}")) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            format!("the file tool's {key} is not a string"),
        )),
    };
    let path = given("file_path")?;
    if path.is_empty() {
        return given("notebook_path");
    }
    Ok(path)
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    match payload.get("tool_name").and_then(Value::as_str) {
        Some(tool @ ("Read" | "Grep" | "Glob")) => return check_read(tool, payload),
        // Issue 2006: a Bash command that writes a tracked file, or makes the keep folder.
        Some("Bash") => return super::tracked_write::check(payload),
        // Issue 2517: Codex's file tool.
        Some(super::apply_patch::TOOL) => return check_patch(payload),
        _ => {}
    }
    let path = tool_path(payload)?;
    let root = agent_root()?;
    if path.is_empty() {
        return Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            "the file tool's payload has no file_path",
        ));
    }
    // Issue 2050: the curator's curated notes and skill candidates gain no known private string.
    super::private_writes::check(payload, &path, &root)?;
    let file = resolve(Path::new(&path));
    let root = resolve(Path::new(&root));
    // A locked file may be a link to another file in the folder: that file is locked too.
    if locked(&root, &file) {
        return Err(locked_refusal(&path));
    }
    if file.starts_with(&root) && file != root {
        // Issue 2006: a write under the keep folder where makibad did not make it.
        let keep = root.join(super::tracked_write::KEEP);
        if file.starts_with(&keep) && std::fs::symlink_metadata(&keep).is_err() {
            return Err(super::tracked_write::keep_refusal(&path));
        }
        return Ok(());
    }
    if let Some(home) = std::env::var_os("HOME") {
        let plans = resolve(&Path::new(&home).join(".claude/plans"));
        if file.starts_with(&plans) && file != plans {
            return Ok(());
        }
    }
    Err(outside_refusal(&path, &root))
}

/// The agent's folder, as `CLAUDE_PROJECT_DIR` spells it; refused when it is not set.
fn agent_root() -> Result<String, Refusal> {
    match std::env::var("CLAUDE_PROJECT_DIR") {
        Ok(root) if !root.is_empty() => Ok(root),
        _ => Err(Refusal::new(
            crate::lines::L_K4,
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the agent's folder is not known",
        )),
    }
}

fn locked_refusal(path: &str) -> Refusal {
    Refusal::new(
        crate::lines::L_K5,
        path,
        format!(
            "{path} configures this agent (its settings carry the guard hooks); ask the secretary instead"
        ),
    )
}

fn outside_refusal(path: &str, root: &Path) -> Refusal {
    Refusal::new(
        crate::lines::L_K4,
        path,
        format!(
            "{path} is outside this agent's folder {}; write only inside it",
            root.display()
        ),
    )
}

/// Issue 2517: whether Codex's `apply_patch` may run: every path its patch names, where it stands
/// and where it leads, lies in the agent's folder and is no locked file. One that does not refuses
/// the whole patch, and so does a patch that is not in the accepted form.
fn check_patch(payload: &Value) -> Result<(), Refusal> {
    let root = agent_root()?;
    // The check of the curator's notes needs the text a call would leave, which no one computes
    // for a patch.
    if std::env::var_os(super::private_writes::VAR).is_some_and(|v| !v.is_empty()) {
        return Err(Refusal::new(
            crate::lines::L_K15,
            super::apply_patch::TOOL,
            "what a patch would leave is not computed, so it cannot be checked for known private strings",
        ));
    }
    let root = resolve(Path::new(&root));
    let targets = super::apply_patch::targets(payload).map_err(|why| {
        Refusal::new(
            super::FAIL_CLOSED,
            "the patch",
            format!("the patch is not in the form this hook accepts, and nothing of it ran: {why}"),
        )
    })?;
    let keep = root.join(super::tracked_write::KEEP);
    let keep_missing = std::fs::symlink_metadata(&keep).is_err();
    for t in &targets {
        for file in [&t.stands, &t.lands] {
            if locked(&root, file) {
                return Err(locked_refusal(&t.name));
            }
            if !file.starts_with(&root) || *file == root {
                return Err(outside_refusal(&t.name, &root));
            }
            if keep_missing && file.starts_with(&keep) {
                return Err(super::tracked_write::keep_refusal(&t.name));
            }
        }
    }
    Ok(())
}

/// Issue 1995: whether the reading tool `tool` may read what `payload` names.
fn check_read(tool: &str, payload: &Value) -> Result<(), Refusal> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let Some(root) = var("CLAUDE_PROJECT_DIR") else {
        return Err(Refusal::new(
            crate::lines::L_K4,
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the agent's folder is not known",
        ));
    };
    let unknown = |why: String| Refusal::new(crate::lines::L_K4, read_scope::VAR, why);
    let file = var(read_scope::VAR).ok_or_else(|| {
        unknown(format!(
            "{} is not set, so this task's read scope is not known",
            read_scope::VAR
        ))
    })?;
    let home = read_scope::home().ok_or_else(|| unknown("no home folder is known".into()))?;
    let settings: Value = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| unknown(format!("the read scope {file} cannot be read")))?;
    let cwd = payload_cwd(tool, payload, &root)?;
    let (home, root) = (Path::new(&home), Path::new(&cwd));
    let lists = Lists::of(&settings, home);
    let outside = |shown: &str| {
        Refusal::new(
            crate::lines::L_K4,
            shown.to_string(),
            format!("{shown} is outside this task's read scope; ask the secretary"),
        )
    };
    match read_target(tool, payload, home, root, &outside)? {
        Target::File { path, shown } => {
            // A plan the file tools may write (`~/.claude/plans/`, as `check` allows) is read back:
            // only when that folder is no link (it resolves to its own spelling), and never under
            // a specific deny, nor when a part of it, as the tool spelled it or resolved, is a
            // credential name (Issue 2110: such a path is read only where the lists let it).
            let plans = resolve(&home.join(".claude/plans"));
            if plans == resolve(home).join(".claude/plans")
                && path.starts_with(&plans)
                && path != plans
                && !lists.denies_specifically(&path)
                && read_scope::credential_path(&read_scope::unresolved(&shown, home, root), home)
                    .is_none()
            {
                return Ok(());
            }
            match lists.may_read(&path) {
                true => Ok(()),
                false => Err(outside(&shown)),
            }
        }
        Target::Search { root, shown } => match lists.may_search(&root) {
            true => Ok(()),
            false => Err(outside(&shown)),
        },
    }
}

/// The folder a reading tool runs in: the payload's `cwd`, which follows the session's changes of
/// folder; `default` (the agent's folder) when it is absent. A `cwd` that is not an absolute path
/// is refused. `worker-boundary` and `secretary-boundary` both read it here (Issue 2011).
pub(crate) fn payload_cwd(tool: &str, payload: &Value, default: &str) -> Result<String, Refusal> {
    match payload.get("cwd") {
        None | Some(Value::Null) => Ok(default.to_string()),
        Some(Value::String(c)) if Path::new(c).is_absolute() => Ok(c.clone()),
        Some(_) => Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            format!("the {tool} tool's cwd is not an absolute path"),
        )),
    }
}

/// What a reading tool reads: a file (expanded and resolved), or the tree under a folder; with
/// the spelling to show in a refusal.
pub(crate) enum Target {
    File { path: PathBuf, shown: String },
    Search { root: PathBuf, shown: String },
}

/// What the reading tool `tool` (Read, Grep or Glob) of `payload` reads, a relative input read in
/// `cwd` and `~` in `home` (Issue 1995; shared with `secretary-boundary`, Issue 2011). A search
/// filter that climbs (`..`) is refused by `outside`.
pub(crate) fn read_target(
    tool: &str,
    payload: &Value,
    home: &Path,
    cwd: &Path,
    outside: &dyn Fn(&str) -> Refusal,
) -> Result<Target, Refusal> {
    let text = |key: &str| match payload.pointer(&format!("/tool_input/{key}")) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(Refusal::new(
            super::FAIL_CLOSED,
            "the hook payload",
            format!("the {tool} tool's {key} is not a string"),
        )),
    };
    let climbs = |p: &str| p.split('/').any(|c| c == "..");
    if tool == "Read" {
        let path = tool_path(payload)?;
        if path.is_empty() {
            return Err(Refusal::new(
                super::FAIL_CLOSED,
                "the hook payload",
                "the Read tool's payload has no file_path",
            ));
        }
        return Ok(Target::File {
            path: read_scope::expand(&path, home, cwd),
            shown: path,
        });
    }
    let path = text("path")?;
    let filter = text(if tool == "Grep" { "glob" } else { "pattern" })?;
    if climbs(&filter) {
        return Err(outside(&filter));
    }
    // An absolute Glob pattern searches from its part before the first wildcard.
    let wild = |c: &str| c.contains(['*', '?', '[', '{']);
    let from = if tool == "Glob" && (filter.starts_with('/') || filter.starts_with("~/")) {
        let fixed: Vec<&str> = filter.split('/').take_while(|c| !wild(c)).collect();
        match fixed.join("/") {
            s if s.is_empty() => "/".to_string(),
            s => s,
        }
    } else if path.is_empty() {
        cwd.display().to_string()
    } else {
        path
    };
    Ok(Target::Search {
        root: read_scope::expand(&from, home, cwd),
        shown: from,
    })
}

/// `path` made absolute, with symbolic links of its existing part resolved and `.` and `..`
/// applied, as `realpath -m` does.
pub fn resolve(path: &Path) -> PathBuf {
    resolve_links(path, 0)
}

/// `resolve`, following at most 40 links that point to a missing file, as the kernel does.
fn resolve_links(path: &Path, depth: usize) -> PathBuf {
    let mut out = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let mut exists = true;
    for c in path.components() {
        match c {
            Component::Normal(name) => {
                out.push(name);
                if exists {
                    match std::fs::canonicalize(&out) {
                        Ok(real) => out = real,
                        // A link to a missing file: a write creates its target, so the path is
                        // the target's (makiba's addition; `realpath -m` follows it too).
                        Err(_) => match std::fs::read_link(&out) {
                            Ok(target) if depth < 40 => {
                                let parent = out.parent().unwrap_or(Path::new("/")).to_path_buf();
                                out = resolve_links(&parent.join(target), depth + 1);
                                exists = false;
                            }
                            _ => exists = false,
                        },
                    }
                }
            }
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}
