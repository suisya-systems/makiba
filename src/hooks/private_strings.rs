//! The strings makibad knows to be private (Issue 2010, line L-K14): of the person's machine the
//! home folder path, git's global `user.name` and `user.email`, and the host name; and of the
//! registered projects the `OWNER/NAME` of each repository not known to be public (Issue 2051,
//! `hooks::private_repos`).
//!
//! makibad derives the machine's strings at its start and writes them, with the repositories'
//! names, to `FILE` in its hooks folder (`<state>/git-hooks`), outside every agent's write
//! surface; its push reads it there (`read`), leaves out the run's own repository
//! (`private_repos::without_own`) and refuses a commit that raises a known value's count, a commit
//! message or a branch name holding one (`daemon::push`). The code run's git hooks read it too,
//! from the folder a run's `core.hooksPath` names, and refuse the same at the commit (Issue 2052,
//! `git_hook`), each without its own repository's name: makibad writes, beside the strings, the
//! name `without_own` leaves out for each project (`write_with_own`), and a run's hooks read the
//! list for the project its git config names (`read_for`, Issue 2084). A refusal names the kind
//! of string, never its value: every path or name a refusal shows goes through `redact` first.
//!
//! Strict forms only, nothing guessed. The machine's strings are exact byte matches of the values
//! as derived. A repository's name matches in any letter case, as GitHub's names do, and only
//! where no letter, digit, `_` or `-` stands before or after it. A value shorter than `MIN_LEN`
//! bytes, and a host named `localhost` or `localhost.localdomain`, is left out, since it would
//! match ordinary text.
//!
//! No error of this module names a path or quotes git's own words: the hooks folder may lie under
//! the home folder, and git's errors name the config files it read, while these errors reach the
//! push's refusals.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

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
    /// `OWNER/NAME` of a registered project's repository not known to be public (Issue 2051).
    PrivateRepo,
}

/// What a count is kept for: a kind, and for a repository's name its place in the list, so that
/// one private name taken out does not make room for another.
pub type Tally = (Kind, Option<usize>);

impl Kind {
    /// What a refusal says for this kind.
    pub fn words(self) -> &'static str {
        match self {
            Kind::Home => "the home folder path",
            Kind::GitName => "git's user.name",
            Kind::GitEmail => "git's user.email",
            Kind::Host => "the host name",
            Kind::PrivateRepo => "the name of another project's repository not known to be public",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Kind::Home => "home",
            Kind::GitName => "git_user_name",
            Kind::GitEmail => "git_user_email",
            Kind::Host => "host",
            Kind::PrivateRepo => "private_repo",
        }
    }

    fn from_key(key: &str) -> Option<Kind> {
        [
            Kind::Home,
            Kind::GitName,
            Kind::GitEmail,
            Kind::Host,
            Kind::PrivateRepo,
        ]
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

/// How long `git` or `uname` may take, and how long what it started may hold its output after it.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const OUTPUT_GRACE: Duration = Duration::from_millis(500);

/// `program`'s exit and stdout, never waited for without an end (Issue 2049: the door reads the
/// list while a request holds its lock). It runs in a process group of its own: past
/// `RUN_TIMEOUT`, or when something it started still holds its output `OUTPUT_GRACE` after it
/// exited, the group is ended.
fn bounded(program: &str, args: &[&str]) -> Result<(ExitStatus, Vec<u8>), String> {
    let mut child = Command::new(program)
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let group = -(child.id() as i32);
    let end_group = || {
        // SAFETY: a signal to the group of a child this function started.
        unsafe { libc::kill(group, libc::SIGKILL) };
    };
    let mut pipe = child.stdout.take().expect("stdout is piped");
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        pipe.read_to_end(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + RUN_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            waited => {
                end_group();
                let why = match waited {
                    Err(e) => format!("cannot wait for {program}: {e}"),
                    Ok(_) => format!("{program} timed out"),
                };
                // A killed process may not end at once (uninterruptible I/O): past the grace it
                // is reaped on a thread of its own.
                let until = Instant::now() + OUTPUT_GRACE;
                while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if matches!(child.try_wait(), Ok(None)) {
                    std::thread::spawn(move || child.wait());
                }
                return Err(why);
            }
        }
    };
    for end in [true, false] {
        let until = Instant::now() + OUTPUT_GRACE;
        while !reader.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        if reader.is_finished() {
            break;
        }
        if end {
            end_group();
        }
    }
    if !reader.is_finished() {
        return Err(format!("the output of {program} was not closed"));
    }
    match reader.join() {
        Ok(Ok(out)) => Ok((status, out)),
        _ => Err(format!("cannot read the output of {program}")),
    }
}

/// git's global value of `key`, include directives followed; `None` when it is unset.
fn global_git(key: &str) -> Result<Option<String>, String> {
    let (status, stdout) = bounded("git", &["config", "--global", "--includes", "--get", key])?;
    match status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&stdout).into_owned())),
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
    let (status, stdout) = bounded("uname", &["-n"]).ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&stdout).into_owned())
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
/// temporary name renamed into place, with no run's own name left out (`write_with_own`).
pub fn write(dir: &Path, list: &[Known]) -> Result<(), String> {
    write_with_own(dir, list, &BTreeMap::new())
}

/// Write `list` to `FILE` in `dir`, with `own`: for each project's slug, the repository name a
/// run of that project reads the list without (Issue 2084, `private_repos::own_left_out`). Made
/// readable by its owner only, through a temporary name renamed into place.
pub fn write_with_own(
    dir: &Path,
    list: &[Known],
    own: &BTreeMap<String, String>,
) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make the hooks folder: {e}"))?;
    let strings: Vec<Value> = list
        .iter()
        .map(|k| json!({"kind": k.kind.key(), "value": k.value}))
        .collect();
    let text = json!({ "strings": strings, OWN_KEY: own }).to_string();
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

/// The key of the file's map of each project's own repository name (Issue 2084).
const OWN_KEY: &str = "own";

/// What is not the list.
fn not_the_list() -> String {
    format!("{FILE} in the hooks folder is not a list of known private strings")
}

/// The file in `dir`, parsed. An absent or unreadable file, or one that is not JSON, is an error.
fn read_value(dir: &Path) -> Result<Value, String> {
    let text = std::fs::read(dir.join(FILE))
        .map_err(|e| format!("cannot read {FILE} in the hooks folder: {e}"))?;
    serde_json::from_slice(&text).map_err(|_| not_the_list())
}

/// The strings of the parsed file.
fn strings_of(v: &Value) -> Result<Vec<Known>, String> {
    let items = v
        .get("strings")
        .and_then(Value::as_array)
        .ok_or_else(not_the_list)?;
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
                _ => Err(not_the_list()),
            }
        })
        .collect()
}

/// The list in `dir`. An absent or unreadable file, or one that is not the list, is an error.
pub fn read(dir: &Path) -> Result<Vec<Known>, String> {
    strings_of(&read_value(dir)?)
}

/// The list in `dir` as a run of `project` reads it (Issue 2084): without the repository name the
/// file's map gives for `project`, in any letter case. No project, no map (a file of an older
/// makibad) or no entry for it: the whole list. A map that is not an object of non-empty strings
/// is not the list.
pub fn read_for(dir: &Path, project: Option<&str>) -> Result<Vec<Known>, String> {
    let v = read_value(dir)?;
    let list = strings_of(&v)?;
    let own = match v.get(OWN_KEY) {
        None => return Ok(list),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(not_the_list()),
    };
    let mut left_out = None;
    for (slug, name) in own {
        let name = name
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(not_the_list)?;
        if Some(slug.as_str()) == project {
            left_out = Some(name);
        }
    }
    let Some(name) = left_out else {
        return Ok(list);
    };
    Ok(list
        .into_iter()
        .filter(|k| k.kind != Kind::PrivateRepo || !k.value.eq_ignore_ascii_case(name))
        .collect())
}

/// `OWNER/NAME` of a repository's origin URL, in the URL's own letter case: its last two path
/// parts, a trailing `.git` cut.
pub fn owner_name(url: &str) -> Option<String> {
    let path = url.trim().trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.rsplit(['/', ':']);
    let name = parts.next().filter(|p| !p.is_empty())?;
    let owner = parts.next().filter(|p| !p.is_empty())?;
    Some(format!("{owner}/{name}"))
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

/// The byte offset of the first occurrence of `k` in `bytes`, at or after `from`, as its kind
/// matches: a repository's name in any letter case between bytes that are no part of a name,
/// every other value byte for byte.
fn find(bytes: &[u8], k: &Known, from: usize) -> Option<usize> {
    let v = k.value.as_bytes();
    if v.is_empty() {
        return None;
    }
    let part = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || b"_-".contains(b));
    (from..(bytes.len() + 1).saturating_sub(v.len())).find(|&at| {
        let found = &bytes[at..at + v.len()];
        if k.kind != Kind::PrivateRepo {
            return found == v;
        }
        found.eq_ignore_ascii_case(v)
            && !part(at.checked_sub(1).and_then(|i| bytes.get(i)))
            && !part(bytes.get(at + v.len()))
    })
}

/// The non-overlapping occurrences of `k` in `bytes`.
fn occurrences(bytes: &[u8], k: &Known) -> usize {
    let (mut n, mut from) = (0, 0);
    while let Some(at) = find(bytes, k, from) {
        n += 1;
        from = at + k.value.len();
    }
    n
}

/// The 1-based line of byte offset `at`.
fn line_of(bytes: &[u8], at: usize) -> usize {
    bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1
}

/// The first line in `bytes` holding a value of `kind`.
pub fn line_of_kind(bytes: &[u8], list: &[Known], kind: Kind) -> Option<usize> {
    list.iter()
        .filter(|k| k.kind == kind)
        .filter_map(|k| find(bytes, k, 0))
        .min()
        .map(|at| line_of(bytes, at))
}

/// The earliest known value in `bytes`: its kind and its 1-based line.
pub fn first(bytes: &[u8], list: &[Known]) -> Option<(Kind, usize)> {
    list.iter()
        .filter_map(|k| find(bytes, k, 0).map(|at| (at, k.kind)))
        .min()
        .map(|(at, kind)| (kind, line_of(bytes, at)))
}

/// The occurrences of the list's values in `bytes`, by tally: one for each kind of the machine's
/// strings, one for each repository's name.
pub fn counts(bytes: &[u8], list: &[Known]) -> Vec<(Tally, usize)> {
    let mut out: Vec<(Tally, usize)> = Vec::new();
    for (i, k) in list.iter().enumerate() {
        let tally = (k.kind, (k.kind == Kind::PrivateRepo).then_some(i));
        let n = occurrences(bytes, k);
        match out.iter_mut().find(|(t, _)| *t == tally) {
            Some((_, total)) => *total += n,
            None => out.push((tally, n)),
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
        let words = format!("<{}>", k.kind.words());
        out = if k.kind == Kind::PrivateRepo {
            replace_any_case(&out, &k.value, &words)
        } else {
            out.replace(&k.value, &words)
        };
    }
    out
}

/// `text` with `value` in any ASCII letter case replaced by `words`, part of a longer word or
/// not: for what is shown, a repository's name shown is worse than a word cut.
pub(crate) fn replace_any_case(text: &str, value: &str, words: &str) -> String {
    let value = value.to_ascii_lowercase();
    let (mut cut, mut last) = (String::new(), 0);
    // ASCII lowercasing keeps every byte offset.
    for (at, _) in text.to_ascii_lowercase().match_indices(&value) {
        cut.push_str(&text[last..at]);
        cut.push_str(words);
        last = at + value.len();
    }
    cut.push_str(&text[last..]);
    cut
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

    /// Issue 2049: what a program started may hold its output open: the program's own output
    /// is still read, and nothing waits for the other's end (a minute here).
    #[test]
    fn a_held_output_does_not_hold_the_read() {
        let started = Instant::now();
        let (status, out) = bounded("sh", &["-c", "echo name; sleep 60 & exit 0"]).unwrap();
        assert!(status.success());
        assert_eq!(out, b"name\n");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    /// Issue 2049: a program that does not end is ended and is an error.
    #[test]
    fn a_program_that_does_not_end_is_an_error() {
        let why = bounded("sleep", &["60"]).unwrap_err();
        assert!(why.contains("timed out"), "{why}");
    }

    /// Diff review round 1: the host name is found where there is no `/proc` too (macOS), by
    /// `uname -n`; here it is found at all.
    #[test]
    fn the_host_name_is_found() {
        let name = host_name().expect("a host name");
        assert!(!name.trim().is_empty());
    }
}
