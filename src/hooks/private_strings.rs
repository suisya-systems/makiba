//! The strings makibad knows to be private to the person's machine (Issue 2010, line L-K14): the
//! home folder path, git's global `user.name` and `user.email`, and the host name.
//!
//! makibad derives the list at its start (`refresh`) and writes it to `FILE` in its hooks folder
//! (`<state>/git-hooks`), outside every agent's write surface; its push reads it there (`read`)
//! and refuses a commit that raises a known value's count, a commit message or a branch name
//! holding one (`daemon::push`). The code run's git hooks read it too, from the folder a run's
//! `core.hooksPath` names, and refuse the same at the commit (Issue 2052, `git_hook`). A refusal
//! names the kind of string, never its value: every path or name a refusal shows goes through
//! `redact` first.
//!
//! Strict forms only: exact byte matches of the values as derived, nothing guessed. A value
//! shorter than `MIN_LEN` bytes, and a host named `localhost` or `localhost.localdomain`, is left
//! out, since it would match ordinary text.
//!
//! No error of this module names a path or quotes git's own words: the hooks folder may lie under
//! the home folder, and git's errors name the config files it read, while these errors reach the
//! push's refusals.

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};

/// The file of the list in makibad's hooks folder.
pub const FILE: &str = "private-strings";

/// A value shorter than this (in bytes) is left out.
pub const MIN_LEN: usize = 6;

/// Host names that are no one's own.
const GENERIC_HOSTS: [&str; 2] = ["localhost", "localhost.localdomain"];

/// The kinds of known string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Home,
    GitName,
    GitEmail,
    Host,
}

impl Kind {
    /// What a refusal says for this kind.
    pub fn words(self) -> &'static str {
        match self {
            Kind::Home => "the home folder path",
            Kind::GitName => "git's user.name",
            Kind::GitEmail => "git's user.email",
            Kind::Host => "the host name",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Kind::Home => "home",
            Kind::GitName => "git_user_name",
            Kind::GitEmail => "git_user_email",
            Kind::Host => "host",
        }
    }

    fn from_key(key: &str) -> Option<Kind> {
        [Kind::Home, Kind::GitName, Kind::GitEmail, Kind::Host]
            .into_iter()
            .find(|k| k.key() == key)
    }
}

/// One known string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub kind: Kind,
    pub value: String,
}

/// The list from what was read: `home` without a trailing `/`, each value without a trailing
/// newline; short values and generic host names left out; a value already listed under an
/// earlier kind not listed again.
pub fn derive(
    home: Option<&Path>,
    name: Option<String>,
    email: Option<String>,
    host: Option<String>,
) -> Vec<Known> {
    let home = home.map(|h| {
        let h = h.to_string_lossy().into_owned();
        let trimmed = h.trim_end_matches('/');
        if trimmed.is_empty() {
            h
        } else {
            trimmed.to_string()
        }
    });
    let host = host.filter(|h| !GENERIC_HOSTS.contains(&h.trim_end_matches(['\r', '\n'])));
    let mut out: Vec<Known> = Vec::new();
    for (kind, value) in [
        (Kind::Home, home),
        (Kind::GitName, name),
        (Kind::GitEmail, email),
        (Kind::Host, host),
    ] {
        let Some(value) = value else { continue };
        let value = value.trim_end_matches(['\r', '\n']).to_string();
        if value.len() < MIN_LEN || out.iter().any(|k| k.value == value) {
            continue;
        }
        out.push(Known { kind, value });
    }
    out
}

/// git's global value of `key`, include directives followed; `None` when it is unset.
fn global_git(key: &str) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .args(["config", "--global", "--includes", "--get", key])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git config: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
        Some(1) => Ok(None),
        code => Err(format!(
            "git config --global --get {key} failed (exit {})",
            code.map_or("by a signal".to_string(), |c| c.to_string())
        )),
    }
}

/// The host name: Linux's `/proc/sys/kernel/hostname`, else `uname -n` (macOS has no `/proc`).
fn host_name() -> Option<String> {
    if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        return Some(name);
    }
    let out = Command::new("uname")
        .arg("-n")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The list as makibad sees its own machine: `HOME`, git's global identity, the host name.
pub fn derive_here() -> Result<Vec<Known>, String> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let name = global_git("user.name")?;
    let email = global_git("user.email")?;
    let host = host_name();
    Ok(derive(home.as_deref(), name, email, host))
}

/// Write `list` to `FILE` in `dir` (made if missing), readable by its owner only, through a
/// temporary name renamed into place.
pub fn write(dir: &Path, list: &[Known]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make the hooks folder: {e}"))?;
    let strings: Vec<Value> = list
        .iter()
        .map(|k| json!({"kind": k.kind.key(), "value": k.value}))
        .collect();
    let text = json!({ "strings": strings }).to_string();
    let tmp = dir.join(format!("{FILE}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write the list in the hooks folder: {e}"));
    }
    std::fs::rename(&tmp, dir.join(FILE)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot put the list in place in the hooks folder: {e}")
    })
}

/// The list in `dir`. An absent or unreadable file, or one that is not the list, is an error.
pub fn read(dir: &Path) -> Result<Vec<Known>, String> {
    let path = dir.join(FILE);
    let text =
        std::fs::read(&path).map_err(|e| format!("cannot read {FILE} in the hooks folder: {e}"))?;
    let bad = || format!("{FILE} in the hooks folder is not a list of known private strings");
    let v: Value = serde_json::from_slice(&text).map_err(|_| bad())?;
    let items = v.get("strings").and_then(Value::as_array).ok_or_else(bad)?;
    items
        .iter()
        .map(|item| {
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .and_then(Kind::from_key);
            let value = item.get("value").and_then(Value::as_str);
            match (kind, value) {
                (Some(kind), Some(value)) if !value.is_empty() => Ok(Known {
                    kind,
                    value: value.to_string(),
                }),
                _ => Err(bad()),
            }
        })
        .collect()
}

/// Derive the list and write it to `dir`. When either fails, the old file is removed if it can
/// be, and the reason is returned: the caller keeps it and refuses what would read the list.
pub fn refresh(dir: &Path) -> Result<(), String> {
    let done = derive_here().and_then(|list| write(dir, &list));
    if done.is_err() {
        let _ = std::fs::remove_file(dir.join(FILE));
    }
    done
}

/// The non-overlapping occurrences of `value` in `bytes`.
pub fn count(bytes: &[u8], value: &str) -> usize {
    let v = value.as_bytes();
    if v.is_empty() || bytes.len() < v.len() {
        return 0;
    }
    let (mut n, mut i) = (0, 0);
    while i + v.len() <= bytes.len() {
        if &bytes[i..i + v.len()] == v {
            n += 1;
            i += v.len();
        } else {
            i += 1;
        }
    }
    n
}

/// The byte offset of the first occurrence of `value` in `bytes`.
fn position(bytes: &[u8], value: &str) -> Option<usize> {
    let v = value.as_bytes();
    if v.is_empty() {
        return None;
    }
    bytes.windows(v.len()).position(|w| w == v)
}

/// The 1-based line of byte offset `at`.
fn line_of(bytes: &[u8], at: usize) -> usize {
    bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1
}

/// The first line in `bytes` holding a value of `kind`.
pub fn line_of_kind(bytes: &[u8], list: &[Known], kind: Kind) -> Option<usize> {
    list.iter()
        .filter(|k| k.kind == kind)
        .filter_map(|k| position(bytes, &k.value))
        .min()
        .map(|at| line_of(bytes, at))
}

/// The earliest known value in `bytes`: its kind and its 1-based line.
pub fn first(bytes: &[u8], list: &[Known]) -> Option<(Kind, usize)> {
    list.iter()
        .filter_map(|k| position(bytes, &k.value).map(|at| (at, k.kind)))
        .min()
        .map(|(at, kind)| (kind, line_of(bytes, at)))
}

/// The occurrences of each kind's values in `bytes`, by kind.
pub fn counts(bytes: &[u8], list: &[Known]) -> Vec<(Kind, usize)> {
    let mut out: Vec<(Kind, usize)> = Vec::new();
    for k in list {
        let n = count(bytes, &k.value);
        match out.iter_mut().find(|(kind, _)| *kind == k.kind) {
            Some((_, total)) => *total += n,
            None => out.push((k.kind, n)),
        }
    }
    out
}

/// `text` with each known value replaced by `<` and its kind's words and `>`, longest first.
pub fn redact(text: &str, list: &[Known]) -> String {
    let mut sorted: Vec<&Known> = list.iter().collect();
    sorted.sort_by_key(|k| std::cmp::Reverse(k.value.len()));
    let mut out = text.to_string();
    for k in sorted {
        out = out.replace(&k.value, &format!("<{}>", k.kind.words()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn derive_trims_and_leaves_out_short_generic_and_repeated_values() {
        let list = derive(
            Some(Path::new("/home/standin/")),
            s("abc\n"),
            s("person@example.com\n"),
            s("localhost\n"),
        );
        assert_eq!(
            list,
            vec![
                Known {
                    kind: Kind::Home,
                    value: "/home/standin".into()
                },
                Known {
                    kind: Kind::GitEmail,
                    value: "person@example.com".into()
                },
            ]
        );
        assert!(derive(Some(Path::new("/root")), None, None, None).is_empty());
        let twice = derive(None, s("standin-box"), None, s("standin-box"));
        assert_eq!(twice.len(), 1);
        assert_eq!(twice[0].kind, Kind::GitName);
    }

    #[test]
    fn count_first_and_redact_read_exact_bytes() {
        let list = derive(
            Some(Path::new("/home/standin")),
            s("standin"),
            s("standin@example.com"),
            None,
        );
        let text = b"a\nb /home/standin/x\nstandin@example.com\n";
        assert_eq!(count(text, "standin"), 2);
        assert_eq!(first(text, &list), Some((Kind::Home, 2)));
        assert_eq!(line_of_kind(text, &list, Kind::GitEmail), Some(3));
        assert_eq!(first(b"nothing here", &list), None);
        let shown = redact("/home/standin/standin@example.com.txt", &list);
        assert_eq!(
            shown, "<the home folder path>/<git's user.email>.txt",
            "the longest value goes first, so the e-mail is not cut by the name"
        );
        assert!(!shown.contains("standin"));
    }

    #[test]
    fn the_file_round_trips_and_anything_else_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).is_err(), "an absent list is an error");
        let list = derive(None, s("standin-person"), s("person@example.com"), None);
        write(dir.path(), &list).unwrap();
        assert_eq!(read(dir.path()).unwrap(), list);
        std::fs::write(
            dir.path().join(FILE),
            "{\"strings\":[{\"kind\":\"x\",\"value\":\"y\"}]}",
        )
        .unwrap();
        assert!(read(dir.path()).is_err());
    }

    /// Diff review round 1: the hooks folder may lie under the home folder, and these errors
    /// reach the push's refusals, so none names the folder.
    #[test]
    fn no_error_names_the_hooks_folder() {
        let top = tempfile::tempdir().unwrap();
        let dir = top.path().join("home-standin-folder");
        let shown = dir.display().to_string();
        let absent = read(&dir).unwrap_err();
        assert!(!absent.contains(&shown), "{absent}");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(FILE), "not json").unwrap();
        let bad = read(&dir).unwrap_err();
        assert!(!bad.contains(&shown), "{bad}");
        // A file where the folder should be: the folder cannot be made.
        let blocked = top.path().join("a-file-standin");
        std::fs::write(&blocked, "").unwrap();
        let unmade = write(&blocked.join("hooks"), &[]).unwrap_err();
        assert!(!unmade.contains(&blocked.display().to_string()), "{unmade}");
    }

    /// Diff review round 1: the host name is found where there is no `/proc` too (macOS), by
    /// `uname -n`; here it is found at all.
    #[test]
    fn the_host_name_is_found() {
        let name = host_name().expect("a host name");
        assert!(!name.trim().is_empty());
    }
}
