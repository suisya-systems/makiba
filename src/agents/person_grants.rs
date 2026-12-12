//! What the person's own Claude Code settings open for writing is not opened to the secretary's
//! commands (Issue 1085). The secretary keeps the person's settings (M6-2), and Claude Code adds
//! the write grants of every settings source to its sandbox's write surface, with no prompt
//! (measured on 2.1.337). `denyWrite` wins over them, so the secretary's settings deny each one.
//!
//! A command the person's `sandbox.excludedCommands` takes out of the sandbox is asked about first
//! (Issue 1461): the secretary's settings hold an ask rule per entry, which Claude Code reads as it
//! reads the entry and which prompts for Bash and for Monitor, in auto mode too (measured on
//! 2.1.337).
//!
//! Known limits:
//! - A grant above one of the secretary's own folders (the home folder, `/`) stays open: denying
//!   it would take the secretary's own folders too.
//! - A grant or an exclusion the person adds while the secretary runs is open until its next
//!   launch.
//! - A wide exclusion (`git *`) also asks about commands that would have stayed in the sandbox.
//!   Not measured: an entry with parentheses, and `*`, whose rule is a bare `Bash` rule.
//! - Managed settings and the settings that loosen the sandbox in other ways
//!   (`enableWeakerNestedSandbox`, Unix sockets, `allowRead`) are not touched, but for one case:
//!   a read grant of the person's settings that names one of the places every agent is denied, or
//!   a path inside one, refuses the launch (Issue 1999). A read grant in managed settings or in a
//!   project's settings file is not read.

use crate::hooks::worker_boundary::resolve;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};

/// Deny, in the secretary's prepared settings file at `path`, what the person's settings in
/// `config` open for writing, turn off the two switches that undo the sandbox's file rules, and
/// ask about the commands the person's settings take out of the sandbox.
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
    let person: Value = std::fs::read(config.join("settings.json"))
        .ok()
        .and_then(|b| {
            let t = String::from_utf8_lossy(&b);
            serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()
        })
        .unwrap_or_default();
    reopened(&person, config, home)?;
    // Where the secretary writes (as prepared), and where every command does.
    let kept: Vec<PathBuf> = strings(&settings, "/sandbox/filesystem/allowWrite")
        .map(Path::new)
        .chain([Path::new("/dev")])
        .map(resolve)
        .collect();
    let denied: Vec<String> = grants(&person, config, home, cwd)
        .into_iter()
        .filter(|g| {
            // A folder of exactly this name is what Claude Code reads on Linux, whatever pattern
            // the name would make: it is refused unless it meets the secretary's folders itself.
            let literal = g.is_dir();
            !kept.iter().any(|k| match literal {
                true => k.starts_with(g) || g.starts_with(k),
                false => may_meet(g, k),
            })
        })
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
    for rule in asks(&person) {
        let ask = &mut settings["permissions"]["ask"];
        if !ask.is_array() {
            *ask = json!([]);
        }
        let list = ask.as_array_mut().expect("an array");
        if !list.iter().any(|v| v.as_str() == Some(&rule)) {
            list.push(rule.into());
        }
    }
    // Renamed into place: the launch is prepared once, so a file cut short would stay so.
    let new = path.with_extension("json.new");
    std::fs::write(&new, format!("{settings}\n"))?;
    std::fs::rename(&new, path)
}

/// Refuse when a read grant of `person` names one of the places every agent is denied, or a path
/// inside one (Issue 1999): Claude Code reads `allowRead` as re-allowing reading inside a
/// `denyRead`, and lists merge across settings sources, so no entry of ours can take it back. A
/// grant above a place (`/`, `~`) is left: a narrower `denyRead` stays inside a broader
/// `allowRead` (Claude Code's settings reference). An entry is read as `allowWrite` entries are.
fn reopened(person: &Value, config: &Path, home: &Path) -> io::Result<()> {
    let top = Path::new("/");
    for entry in strings(person, "/sandbox/filesystem/allowRead") {
        let opened = places(entry.trim(), home, top, config);
        for place in super::PRIVATE_PLACES {
            let at = match place.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(place),
            };
            let at = [resolve(&at), at];
            if opened.iter().any(|g| at.iter().any(|p| may_lie_in(g, p))) {
                return Err(io::Error::other(format!(
                    "the person's settings at {} re-allow reading {entry}, which meets {place}, denied to every agent (Issue 1999); remove that entry from sandbox.filesystem.allowRead",
                    config.join("settings.json").display()
                )));
            }
        }
    }
    Ok(())
}

/// Whether the place `grant`, which may be a pattern, can be `place` or lie inside it: no when it
/// is shallower, or when one of its names cannot be the same.
fn may_lie_in(grant: &Path, place: &Path) -> bool {
    let g: Vec<_> = grant.components().collect();
    for (i, p) in place.components().enumerate() {
        let Some(g) = g.get(i) else { return false };
        let (g, p) = (
            g.as_os_str().to_string_lossy(),
            p.as_os_str().to_string_lossy(),
        );
        if g.contains("**") {
            return true;
        }
        if g != p && !may_name(&g, &p) {
            return false;
        }
    }
    true
}

/// The strings of the list at `pointer`, without what is not a string.
fn strings<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a str> {
    let list = v.pointer(pointer).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(Value::as_str)
}

/// One rule for each command `person` takes out of the sandbox. Claude Code skips a rule it cannot
/// read: an empty one, or one whose marks are not escaped.
fn asks(person: &Value) -> impl Iterator<Item = String> {
    strings(person, "/sandbox/excludedCommands")
        .filter(|e| !e.trim().is_empty())
        .map(|e| {
            let marks = e.replace('\\', r"\\").replace('(', r"\(");
            format!("Bash({})", marks.replace(')', r"\)"))
        })
}

/// The characters Claude Code's sandbox reads as a pattern.
const WILD: [char; 4] = ['*', '?', '[', ']'];

/// The places every write grant of `person` opens, resolved as Claude Code reads its spelling.
fn grants(person: &Value, config: &Path, home: &Path, cwd: &Path) -> Vec<PathBuf> {
    let top = Path::new("/");
    let sandbox = strings(person, "/sandbox/filesystem/allowWrite").map(|s| (s, top, config));
    let added = strings(person, "/permissions/additionalDirectories").map(|s| (s, top, cwd));
    // In a rule of the user's settings, one leading slash is the settings' own folder.
    let rules = strings(person, "/permissions/allow")
        .filter_map(|r| r.strip_prefix("Edit(")?.strip_suffix(')'))
        .map(|s| (s, config, cwd));
    sandbox
        .chain(added)
        .chain(rules)
        .flat_map(|(s, root, relative)| places(s.trim(), home, root, relative))
        .collect()
}

/// What `spelling` opens: `~` in `home`, `//x` absolute, `/x` in `root`, anything else in
/// `relative`. A pattern gives the folder before its first wildcard, and the pattern itself, which
/// Claude Code reads in `denyWrite` as it read it in the grant: as a pattern, or as a plain name,
/// whose link is then resolved.
fn places(spelling: &str, home: &Path, root: &Path, relative: &Path) -> Vec<PathBuf> {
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
    let names: Vec<&str> = rest.split('/').filter(|c| !c.is_empty()).collect();
    let plain = names.iter().take_while(|c| !c.contains(WILD));
    let folder = resolve(&from.join(plain.collect::<PathBuf>()));
    let whole = match names.split_last() {
        Some((&"**", before)) => before,
        _ => &names[..],
    };
    let pattern = resolve(&from.join(whole.iter().collect::<PathBuf>()));
    vec![folder, pattern]
}

/// Whether the place `grant`, which may be a pattern, can be, hold or be inside the folder `own`:
/// no only when one of their names cannot be the same.
fn may_meet(grant: &Path, own: &Path) -> bool {
    for (g, o) in grant.components().zip(own.components()) {
        let (g, o) = (
            g.as_os_str().to_string_lossy(),
            o.as_os_str().to_string_lossy(),
        );
        if g.contains("**") {
            return true;
        }
        if g != o && !may_name(&g, &o) {
            return false;
        }
    }
    true
}

/// Whether the pattern `g` of one name may match the name `o`: `*`, `?` and `[...]` as a shell
/// reads them. One that cannot be read as that may match.
fn may_name(g: &str, o: &str) -> bool {
    let mut re = String::from("^");
    let mut rest = g.chars();
    while let Some(c) = rest.next() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '[' => {
                let Some((class, after)) = rest.as_str().split_once(']') else {
                    return true;
                };
                let (not, class) = match class.strip_prefix(['!', '^']) {
                    Some(class) => ("^", class),
                    None => ("", class),
                };
                // A hyphen keeps its meaning of a range.
                re.push_str(&format!(
                    "[{not}{}]",
                    regex::escape(class).replace("\\-", "-")
                ));
                rest = after.chars();
            }
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    regex::Regex::new(&format!("(?s){re}$")).map_or(true, |r| r.is_match(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name with brackets, or a pattern, beside the secretary's folder under the home folder: it
    /// is denied as it is, however it is opened; the home folder, and a pattern that the
    /// secretary's folder may match, are not.
    #[test]
    fn a_pattern_beside_the_secretarys_folder_is_denied_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let own = home.join("secretary");
        let config = home.join(".claude");
        let file = home.join("prepared.json");
        std::fs::create_dir_all(&config).unwrap();
        let person = json!({
            "sandbox": {"filesystem": {"allowWrite": [
                "~/opened[1]", "~/braced{1}", "~/private*", "~/*/deep", "~/sec*", "~/*tary/in", "~/**/x",
            ]}},
            "permissions": {
                "additionalDirectories": ["~/added[1]"],
                "allow": ["Edit(~/edited[1]/**)"],
            },
        });
        std::fs::write(config.join("settings.json"), person.to_string()).unwrap();
        let prepared = json!({"sandbox": {"filesystem": {"allowWrite": [own]}}});
        std::fs::write(&file, prepared.to_string()).unwrap();
        deny(&file, &config, &home, &own).unwrap();
        deny(&file, &config, &home, &own).unwrap();
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let want: Vec<PathBuf> = [
            "opened[1]",
            "braced{1}",
            "private*",
            "added[1]",
            "edited[1]",
        ]
        .iter()
        .map(|n| home.join(n))
        .collect();
        assert_eq!(got["sandbox"]["filesystem"]["denyWrite"], json!(want));
    }

    /// A pattern meets a folder only when every name of the two that stand together may be one.
    #[test]
    fn a_pattern_meets_only_what_it_may_match() {
        let own = Path::new("/home/u/secretary");
        for (grant, meets) in [
            ("/home/u/[ab]", false),
            ("/home/u/[!s]*", false),
            ("/home/u/[a-r]ecretary", false),
            ("/home/u/secretar?", true),
            ("/home/u/secretar??", false),
            ("/home/u/s?", false),
            ("/home/u/[p-t]ecretary", true),
            ("/home/u/[!a]*", true),
            ("/home/u/*/x", true),
            ("/home/*/other", false),
            ("/home/u/a.b", false),
            ("/home/u/[", true),
            ("/home/u/[z-a]", true),
            ("/home/u/**/x", true),
            ("/home", true),
            ("/home/u/secretary/in", true),
        ] {
            assert_eq!(may_meet(Path::new(grant), own), meets, "{grant}");
        }
    }

    /// A link whose own name holds brackets: what it points to is denied, beside the folder that
    /// holds the link. The person's file may start with a byte order mark.
    #[test]
    fn the_target_of_a_link_with_brackets_in_its_name_is_denied() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for f in ["links", "private", "home"] {
            std::fs::create_dir(root.join(f)).unwrap();
        }
        let link = root.join("links/[work]");
        std::os::unix::fs::symlink(root.join("private"), &link).unwrap();
        let home = root.join("home");
        let person = json!({"permissions": {"additionalDirectories": [link]}});
        std::fs::write(home.join("settings.json"), format!("\u{feff}{person}")).unwrap();
        let file = root.join("prepared.json");
        let prepared = json!({"sandbox": {"filesystem": {"allowWrite": [home]}}});
        std::fs::write(&file, prepared.to_string()).unwrap();
        deny(&file, &home, &home, &home).unwrap();
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            got["sandbox"]["filesystem"]["denyWrite"],
            json!([root.join("links"), root.join("private")])
        );
    }

    /// A folder whose name is a pattern the secretary's folder matches is denied when it is there,
    /// and a pattern that names no folder is not; nor is such a folder that holds the secretary's.
    #[test]
    fn a_folder_named_like_a_pattern_is_denied_only_when_it_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        for f in ["secretary", "sec*", "[r-t]ecretary", "own*/secretary"] {
            std::fs::create_dir_all(home.join(f)).unwrap();
        }
        let grants = [
            "~/sec*",
            "~/[r-t]ecretary/**",
            "~/own*",
            "~/*",
            "~/se*",
            "~/secretar?",
        ];
        let person = json!({"sandbox": {"filesystem": {"allowWrite": grants}}});
        std::fs::write(home.join("settings.json"), person.to_string()).unwrap();
        let file = home.join("prepared.json");
        let own = [home.join("secretary"), home.join("own*/secretary")];
        let prepared = json!({"sandbox": {"filesystem": {"allowWrite": own}}});
        std::fs::write(&file, prepared.to_string()).unwrap();
        deny(&file, &home, &home, &home).unwrap();
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            got["sandbox"]["filesystem"]["denyWrite"],
            json!([home.join("sec*"), home.join("[r-t]ecretary")])
        );
    }
}
