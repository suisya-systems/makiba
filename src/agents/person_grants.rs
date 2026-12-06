//! What the person's own Claude Code settings open for writing is not opened to the secretary's
//! commands (Issue 1085). The secretary keeps the person's settings (M6-2), and Claude Code adds
//! the write grants of every settings source to its sandbox's write surface, with no prompt
//! (measured on 2.1.337). `denyWrite` wins over them, so the secretary's settings deny each one.
//!
//! Known limits:
//! - A grant above one of the secretary's own folders (the home folder, `/`) stays open: denying
//!   it would take the secretary's own folders too.
//! - A grant the person adds while the secretary runs is open until its next launch.
//! - `sandbox.excludedCommands`, managed settings and the settings that loosen the sandbox in
//!   other ways (`enableWeakerNestedSandbox`, Unix sockets, `allowRead`) are not touched.

use crate::hooks::worker_boundary::resolve;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};

/// Deny, in the secretary's prepared settings file at `path`, what the person's settings in
/// `config` open for writing, and turn off the two switches that undo the sandbox's file rules.
/// `home` is the secretary's home folder and `cwd` its working folder. With no file at `path`
/// there is nothing to do; applied twice, nothing more is added.
pub fn deny(path: &Path, config: &Path, home: &Path, cwd: &Path) -> io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut settings: Value = serde_json::from_str(&text).map_err(io::Error::other)?;
    // Settings Claude Code cannot read open nothing.
    let person: Value = std::fs::read_to_string(config.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // Where the secretary writes (as prepared), and where every command does.
    let kept: Vec<PathBuf> = strings(&settings, "/sandbox/filesystem/allowWrite")
        .map(Path::new)
        .chain([Path::new("/dev")])
        .map(resolve)
        .collect();
    let denied: Vec<String> = grants(&person, config, home, cwd)
        .into_iter()
        .filter(|g| !kept.iter().any(|k| k.starts_with(g) || g.starts_with(k)))
        .map(|g| g.display().to_string())
        .collect();
    settings["sandbox"]["allowNestedUserNamespaces"] = false.into();
    let fs = &mut settings["sandbox"]["filesystem"];
    fs["disabled"] = false.into();
    if !fs["denyWrite"].is_array() {
        fs["denyWrite"] = json!([]);
    }
    let list = fs["denyWrite"].as_array_mut().expect("an array");
    for d in denied {
        if !list.iter().any(|v| v.as_str() == Some(&d)) {
            list.push(d.into());
        }
    }
    // Renamed into place: the launch is prepared once, so a file cut short would stay so.
    let new = path.with_extension("json.new");
    std::fs::write(&new, format!("{settings}\n"))?;
    std::fs::rename(&new, path)
}

/// The strings of the list at `pointer`, without what is not a string.
fn strings<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a str> {
    let list = v.pointer(pointer).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(Value::as_str)
}

/// Every place `person` opens for writing, resolved as Claude Code reads its spelling: at least as
/// wide as the grant, since a pattern counts as the folder before its first wildcard.
fn grants(person: &Value, config: &Path, home: &Path, cwd: &Path) -> Vec<PathBuf> {
    let sandbox = strings(person, "/sandbox/filesystem/allowWrite")
        .map(|s| place(s, home, "/".as_ref(), config));
    let added = strings(person, "/permissions/additionalDirectories")
        .map(|s| place(s, home, "/".as_ref(), cwd));
    // In a rule of the user's settings, one leading slash is the settings' own folder.
    let rules = strings(person, "/permissions/allow")
        .filter_map(|r| r.strip_prefix("Edit(")?.strip_suffix(')'))
        .map(|s| place(s, home, config, cwd));
    sandbox.chain(added).chain(rules).collect()
}

/// The folder or file `spelling` names: `~` in `home`, `//x` absolute, `/x` in `root`, anything
/// else in `relative`.
fn place(spelling: &str, home: &Path, root: &Path, relative: &Path) -> PathBuf {
    let (from, rest) = if let Some(r) = spelling.strip_prefix("//") {
        (Path::new("/"), r)
    } else if let Some(r) = spelling.strip_prefix('/') {
        (root, r)
    } else if let Some(r) = spelling.strip_prefix("~/") {
        (home, r)
    } else if spelling == "~" {
        (home, "")
    } else {
        (relative, spelling)
    };
    let plain = rest
        .split('/')
        .filter(|c| !c.is_empty())
        .take_while(|c| !c.contains(['*', '?', '[', '{']));
    resolve(&from.join(plain.collect::<PathBuf>()))
}
