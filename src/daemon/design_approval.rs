//! A design approved by makibad itself (Issue 1422, docs/design/design-auto-approval.md).
//!
//! At `pending escalate` of a design entry (`context_json.kind` `design`), makibad answers it
//! `yes` itself, instead of escalating it to the person, only when all of these hold (`decide`):
//! the entry names no `edits_tests` and carries no `owner` mark; its task was not dispatched
//! `design_first`; the task has no design entry makibad answered already; the task's newest design
//! review round (also one started and not yet answered, Issue 1651) passed with no blocker and no
//! major; that round's note lists the design's files
//! in the strict form `Files:` then `- <path>` lines (`files_of`); and none of those files touches
//! a trust boundary (`touches`), read at the round's base in the project's clone. Anything else
//! escalates as before.
//!
//! Issue 2417: the newest design answer may also be `fix-unread` (`fix_unread`): the design
//! states a fix for each Major its last round left, and no Blocker was left. It stands for that
//! round, Majors and all, under every other condition above; the approval says `fix_unread`, and
//! the task's diff rounds read each fix.
//!
//! Issue 2429: nor is a design whose listed files hold a place that writes a pending entry, as
//! the project's `ENTRY_WORDS_TEST` lists them, unless they also name that test and both
//! `SCREEN_WORDS` files, or its note says `NO_PENDING_WRITER` (`entry_words_missing`); the door
//! refuses to put such a design to the person too.
//!
//! Issue 2504: the door refuses to put to the person a design whose listed files hold a path under
//! `.github/` beside a path that needs a test placed first (`github_step`): the hooks would refuse
//! that step at the test commit, so it lands first on main as its own change.
//!
//! Issue 1758: a design whose listed files that touch, and whose `edits_tests`, are all everyday
//! existing tests (`everyday_test`) is approved too, when that round's reader also said
//! `SAME-CHECKS: yes` and `PERSON-WORDS: none` of the design (`same_checks` true, `adds_words`
//! false); the approval names those tests in `everyday_tests`, and the push lets their edits go.
//! The merge gate judges the edits as before: it counts no answer of makibad's.
//!
//! The worker's list is only a claim: the push of a task whose one design approval is makibad's
//! judges the branch's real changes by the same rule (`push_refusal`), and refuses a change that
//! touches a trust boundary, so the person is asked.
//!
//! Issue 2812 (line L-K13): a design is also what opens the hold of a task whose real changes touch
//! the project's hold list (`HOLD_FILES`, `hold_list`), whoever started it: `keep` records the
//! held paths of the worktree, `hold_wait` keeps the test commit from being made and pushed, and
//! the push judges every commit that would go (`hold_refusal`). The person's, the operator's or
//! makibad's yes opens it, makibad's only for the files it approved and only while the list can be
//! read. A change of the lists alone is not held: the merge gate puts it to the person.
//!
//! A trust boundary is a path under `.github/`, `.claude/` or `.makiba/`, `.mcp.json`, an existing
//! test, or an entry of the project's trust list at the base: `.github/trust-paths` and, Issue
//! 2330, `.makiba/trust-paths`, the union of those there. A base without a readable trust list (no
//! place holds one, or one place holds one that cannot be read) gives no approval by makibad (fail
//! closed). Issue 2053: the list also holds every test file the base's `src/lines.rs` names, where
//! there is such a file (`lines_names`).

use super::gate;
use super::run_repo;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// The project's trust list, read at a base.
pub const TRUST_FILE: &str = ".github/trust-paths";
/// Issue 2330: the folder where a project may keep makiba's own lists instead of `.github/`.
pub const MAKIBA_DIR: &str = ".makiba/";
/// Issue 2330: the places of the trust list; the list is their union (`trust_list`).
pub const TRUST_FILES: [&str; 2] = [TRUST_FILE, ".makiba/trust-paths"];
/// Issue 2900: the places of the list of files whose change holds a task until its design is
/// approved (Issue 2812).
pub const HOLD_FILES: [&str; 2] = [".github/design-hold", ".makiba/design-hold"];
/// Issue 2053: the registry whose named tests are on the trust list without being written there.
pub(crate) const LINES_FILE: &str = "src/lines.rs";
/// Trust boundaries of every project, whatever its list says.
pub(crate) const BUILT_IN: &[&str] = &[".github/", ".claude/", ".mcp.json", MAKIBA_DIR];

/// Issue 2330: one place of one of makiba's lists at a base.
pub(crate) enum Place {
    /// The tree does not hold the file.
    Absent,
    /// Its entries: one plain path, or folder ending in `/`, per line; blank lines and lines
    /// starting with `#` say nothing.
    Read(Vec<String>),
    /// The file is there but cannot be read: git failed, it is not a regular file (a symlink, a
    /// submodule, a folder), its bytes are not UTF-8, or a line is neither a plain path, a `#`
    /// line nor blank.
    Unreadable,
}

/// Issue 2330: the list `file` at `rev`, read as every one of makiba's lists is read, git only.
pub(crate) fn place(repo: &Path, rev: &str, file: &str) -> Place {
    let Some(entry) = git(repo, &["ls-tree", "-z", rev, "--", file]) else {
        return Place::Unreadable;
    };
    if entry.is_empty() {
        return Place::Absent;
    }
    if !entry.starts_with(b"100644 ") && !entry.starts_with(b"100755 ") {
        return Place::Unreadable;
    }
    let Some(text) = git(repo, &["cat-file", "blob", &format!("{rev}:{file}")])
        .and_then(|t| String::from_utf8(t).ok())
    else {
        return Place::Unreadable;
    };
    parse_list(&text)
}

/// The entries of a list's `text` (a file's, or Issue 2394 a value set at the door): one plain
/// path or folder per line, blank and `#` lines saying nothing; unreadable on any other line.
pub(crate) fn parse_list(text: &str) -> Place {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if !plain(line) {
            return Place::Unreadable;
        }
        out.push(line.to_string());
    }
    Place::Read(out)
}

/// Issue 2394: the keys of the four lists a project may also set at the door (`config set <key>
/// --project <slug>`), by the person alone; each is the list's file name.
pub const DOOR_TRUST: &str = "trust-paths";
pub const DOOR_CHECK: &str = "check-paths";
pub const DOOR_SERIAL: &str = "serial-folders";
pub const DOOR_ACCEPTANCE: &str = "acceptance-check";
/// The four door keys.
pub const DOOR_KEYS: [&str; 4] = [DOOR_TRUST, DOOR_CHECK, DOOR_SERIAL, DOOR_ACCEPTANCE];

/// The name of a list's door place, as a verdict text says where an entry came from.
pub fn door_place(key: &str) -> &'static str {
    match key {
        DOOR_TRUST => "door:trust-paths",
        DOOR_CHECK => "door:check-paths",
        DOOR_SERIAL => "door:serial-folders",
        _ => "door:acceptance-check",
    }
}

/// Issue 2394: the four lists a project's person set at the door, read once by the project-aware
/// owner of a judgement and handed down; no reader loads it. An empty value is no value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Door {
    pub trust: Option<String>,
    pub check: Option<String>,
    pub serial: Option<String>,
    pub acceptance: Option<String>,
}

impl Door {
    /// No list set at the door.
    pub fn none() -> Door {
        Door::default()
    }

    /// The stored values of project `slug` (the newest `config_set` of each key).
    pub fn load(c: &Connection, slug: &str) -> rusqlite::Result<Door> {
        let get = |key: &str| -> rusqlite::Result<Option<String>> {
            Ok(super::language::get(c, slug, key)?.filter(|v| !v.is_empty()))
        };
        Ok(Door {
            trust: get(DOOR_TRUST)?,
            check: get(DOOR_CHECK)?,
            serial: get(DOOR_SERIAL)?,
            acceptance: get(DOOR_ACCEPTANCE)?,
        })
    }

    /// The id of the newest `config_set` of one of the four keys of `slug`, 0 when none: a
    /// judgement cached against an unchanged base is read again when it changes.
    pub fn stamp(c: &Connection, slug: &str) -> rusqlite::Result<i64> {
        c.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM events
             WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ?1
               AND json_extract(payload_json, '$.key') IN (?2, ?3, ?4, ?5)",
            rusqlite::params![slug, DOOR_TRUST, DOOR_CHECK, DOOR_SERIAL, DOOR_ACCEPTANCE],
            |r| r.get(0),
        )
    }

    /// The door's value of list `key` with the name of its place.
    fn of(&self, key: &str) -> Option<(&'static str, &str)> {
        let v = match key {
            DOOR_TRUST => &self.trust,
            DOOR_CHECK => &self.check,
            DOOR_SERIAL => &self.serial,
            _ => &self.acceptance,
        };
        v.as_deref().map(|t| (door_place(key), t))
    }
}

/// Issue 2330: a list read from each of `files` at `rev`, each entry with the file that holds it:
/// `Ok(None)` when no place holds it, `Err(file)` naming the first place that cannot be read.
pub(crate) fn places(
    repo: &Path,
    rev: &str,
    files: &[&'static str],
) -> Result<Option<Vec<(String, &'static str)>>, &'static str> {
    places_with(repo, rev, files, None)
}

/// `places` with the list's value set at the door as a third place (Issue 2394), `door` being
/// `Door::of`'s: a value that cannot be read closes the list as a file does.
pub(crate) fn places_with(
    repo: &Path,
    rev: &str,
    files: &[&'static str],
    door: Option<(&'static str, &str)>,
) -> Result<Option<Vec<(String, &'static str)>>, &'static str> {
    let mut out: Option<Vec<(String, &'static str)>> = None;
    for file in files {
        match place(repo, rev, file) {
            Place::Absent => {}
            Place::Unreadable => return Err(file),
            Place::Read(entries) => out
                .get_or_insert_with(Vec::new)
                .extend(entries.into_iter().map(|e| (e, *file))),
        }
    }
    if let Some((name, text)) = door {
        match parse_list(text) {
            Place::Unreadable => return Err(name),
            Place::Read(entries) => out
                .get_or_insert_with(Vec::new)
                .extend(entries.into_iter().map(|e| (e, name))),
            Place::Absent => {}
        }
    }
    Ok(out)
}
/// Who answers a design entry it approves itself.
pub const BY: &str = "makibad";

/// `git -C <repo> <args>` with no hook and no prompt: its output, or `None` when it fails.
pub(crate) fn git(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", run_repo::HOOKS_OFF])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// A repository-relative path of plain components, or a folder of them ending in `/`.
pub(crate) fn plain(p: &str) -> bool {
    let body = p.strip_suffix('/').unwrap_or(p);
    !body.is_empty()
        && !p.starts_with('/')
        && !p
            .chars()
            .any(|c| c.is_whitespace() || "*?[`\\".contains(c) || c.is_control())
        && body
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..")
}

/// The design's files from its note, in the strict accepted form: exactly one line that is
/// `Files:` alone, then one or more lines `- <path>` up to the first blank line or the end. Any
/// other shape is `None` (the person is asked).
pub fn files_of(note: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = note.lines().collect();
    let heads: Vec<usize> = (0..lines.len()).filter(|i| lines[*i] == "Files:").collect();
    let [head] = heads[..] else { return None };
    let mut files = Vec::new();
    for line in &lines[head + 1..] {
        if line.is_empty() {
            break;
        }
        let path = line.strip_prefix("- ")?;
        if !plain(path) {
            return None;
        }
        files.push(path.to_string());
    }
    (!files.is_empty()).then_some(files)
}

/// Issue 2429: the test that lists every place writing a pending entry, with the cases of the
/// words its entries take.
pub const ENTRY_WORDS_TEST: &str = "tests/entry_words_2138.rs";
/// Issue 2429: the screen word files those cases need rows in, one per language.
pub const SCREEN_WORDS: [&str; 2] = ["roles/locale/screen/en.tsv", "roles/locale/screen/ja.tsv"];
/// Issue 2429: the line of a design note saying the design adds no place that writes a pending
/// entry and no new case of one.
pub const NO_PENDING_WRITER: &str = "Pending writers: none";

/// Issue 2429: the files `ENTRY_WORDS_TEST` at `base` lists as writing a pending entry (the
/// `("<path under src/>", <n>),` lines of its `const INSERTS` block), as paths under `src/`; none
/// when the base holds no such file as a regular one, or it has no such block.
fn pending_writers(repo: &Path, base: &str) -> Vec<String> {
    if !regular_at(repo, base, ENTRY_WORDS_TEST) {
        return Vec::new();
    }
    let Some(text) = git(
        repo,
        &["cat-file", "blob", &format!("{base}:{ENTRY_WORDS_TEST}")],
    ) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&text);
    let mut lines = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("const INSERTS"))
        .skip(1);
    let mut out = Vec::new();
    for line in lines.by_ref() {
        let line = line.trim();
        if line == "];" {
            break;
        }
        let path = line
            .strip_prefix("(\"")
            .and_then(|l| l.split_once("\","))
            .map(|(p, _)| p);
        if let Some(p) = path.filter(|p| plain(p) && !p.ends_with('/')) {
            out.push(format!("src/{p}"));
        }
    }
    out
}

/// Issue 2429: whether the listed path `path` is a place that writes a pending entry, for a writer
/// `writer` (a file under `src/`): it covers the file, or is a folder covering or under the file's
/// module folder, or a Rust file other than `tests.rs` under that folder.
fn writer_place(path: &str, writer: &str) -> bool {
    if overlaps(path, writer) {
        return true;
    }
    let Some(stem) = writer.strip_suffix(".rs") else {
        return false;
    };
    let folder = format!("{stem}/");
    if path.ends_with('/') {
        return overlaps(path, &folder);
    }
    path.starts_with(&folder)
        && path.ends_with(".rs")
        && Path::new(path).file_name().is_some_and(|n| n != "tests.rs")
}

/// Issue 2429: for a design whose note is `note`, at `base` of the project's clone `repo`: the first
/// listed path that is a place writing a pending entry (`ENTRY_WORDS_TEST` lists them), and which
/// of that test and `SCREEN_WORDS` no listed path names. `None` when the note has no `Files:` in
/// the strict form, lists no such place, names all three, or says `NO_PENDING_WRITER` on a line of
/// its own.
pub fn entry_words_missing(
    note: &str,
    repo: &Path,
    base: &str,
) -> Option<(String, Vec<&'static str>)> {
    let files = files_of(note)?;
    if note.lines().any(|l| l.trim() == NO_PENDING_WRITER) {
        return None;
    }
    let writers = pending_writers(repo, base);
    let place = files
        .iter()
        .find(|f| writers.iter().any(|w| writer_place(f, w)))?;
    let missing: Vec<&'static str> = std::iter::once(ENTRY_WORDS_TEST)
        .chain(SCREEN_WORDS)
        .filter(|n| !files.iter().any(|f| overlaps(f, n)))
        .collect();
    (!missing.is_empty()).then(|| (place.clone(), missing))
}

/// Issue 2429: `entry_words_missing` for the design entry `id` (open or escalated), on its task's
/// newest done design round, its note and base, in its project's clone under `repos`; `None`
/// when `id` is no design entry or that round, note or base is missing.
pub fn design_entry_words(
    c: &Connection,
    repos: &Path,
    id: i64,
) -> rusqlite::Result<Option<(String, Vec<&'static str>)>> {
    let Some((project, note, Some(base))) = newest_design(c, id)? else {
        return Ok(None);
    };
    Ok(entry_words_missing(&note, &repos.join(&project), &base))
}

/// Issue 2504: for a design whose note is `note`, the first listed path under `.github/` and the
/// first listed path whose change needs a test placed first (`push::needs_test_first`, the
/// push's own rule): a task's branch may change `.github/` neither in its test commit nor after
/// it, so such a design cannot be built as approved. `None` when the note has no `Files:` in the
/// strict form, or lacks either path: a `.github/` step beside only documents, tests and
/// manifests is a change of its own with no test commit, which the push admits.
pub fn github_step(note: &str) -> Option<(String, String)> {
    let files = files_of(note)?;
    let github = files.iter().find(|f| overlaps(f, ".github/"))?;
    let other = files.iter().find(|f| super::push::needs_test_first(f))?;
    Some((github.clone(), other.clone()))
}

/// Issue 2504: `github_step` for the design entry `id` (open or escalated), on its task's newest
/// done design round's note; `None` when `id` is no design entry or that round or note is missing.
pub fn design_github_step(c: &Connection, id: i64) -> rusqlite::Result<Option<(String, String)>> {
    Ok(newest_design(c, id)?.and_then(|(_, note, _)| github_step(&note)))
}

/// The design entry `id` (open or escalated, `context_json.kind` `design`): its project's slug,
/// and its task's newest done design round's note and base (`None` when empty or missing).
/// `None` when `id` is no such entry, or that round or its note is missing.
fn newest_design(
    c: &Connection,
    id: i64,
) -> rusqlite::Result<Option<(String, String, Option<String>)>> {
    let entry: Option<(String, String)> = c
        .query_row(
            "SELECT r.task_id, pr.slug FROM pending p
             JOIN runs r ON r.id = p.run_id JOIN projects pr ON pr.id = r.project_id
             WHERE p.id = ?1 AND p.kind = 'question' AND p.status IN ('open', 'escalated')
               AND json_valid(p.context_json)
               AND json_extract(p.context_json, '$.kind') = 'design'",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((task, project)) = entry else {
        return Ok(None);
    };
    let round: Option<(String, String)> = c
        .query_row(
            "SELECT args_json, result_json FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'design'
             ORDER BY id DESC LIMIT 1",
            [crate::spec::worker_agent_id(&task)],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((args, result)) = round else {
        return Ok(None);
    };
    let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
    let result: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
    let Some(note) = args["note"].as_str() else {
        return Ok(None);
    };
    let base = result["result"]["base"]
        .as_str()
        .filter(|b| !b.is_empty())
        .map(str::to_string);
    Ok(Some((project, note.to_string(), base)))
}

/// Issue 2053: every quoted `tests/` file path in `LINES_FILE` as the tree `rev` holds it, none
/// when it holds no such file. A text scan, so it also takes a path a comment quotes (more is
/// asked, never less); `tests/gate_lines_trust_names.rs` holds that it takes every name the
/// registry has. `None` when git fails or the file held is not a regular one.
fn lines_names(repo: &Path, rev: &str) -> Option<Vec<String>> {
    let entry = git(repo, &["ls-tree", "-z", rev, "--", LINES_FILE])?;
    if entry.is_empty() {
        return Some(Vec::new());
    }
    if !entry.starts_with(b"100") {
        return None;
    }
    let text = git(repo, &["cat-file", "blob", &format!("{rev}:{LINES_FILE}")])?;
    let text = String::from_utf8_lossy(&text);
    let names = text.match_indices("\"tests/").filter_map(|(at, _)| {
        let (name, _) = text[at + 1..].split_once('"')?;
        // A file only: a quoted folder would cover every test under it.
        (plain(name) && !name.ends_with('/')).then(|| name.to_string())
    });
    Some(names.collect())
}

/// Issue 2053: whether `head` no longer names a test that `LINES_FILE` names at a merge base of
/// `base` and `head`. Every merge base is read: one of a criss-cross history may hold the file as
/// `head` does while another names more. A read that fails is "yes": the person is asked.
pub(crate) fn drops_lines_name(repo: &Path, base: &str, head: &str) -> bool {
    let entry = |rev: &str| git(repo, &["ls-tree", "-z", rev, "--", LINES_FILE]);
    let read = || {
        let bases = git(repo, &["merge-base", "--all", base, head])?;
        let at_head = entry(head)?;
        for mb in String::from_utf8_lossy(&bases).split_whitespace() {
            // The same entry names the same tests.
            if entry(mb)? == at_head {
                continue;
            }
            let kept = lines_names(repo, head)?;
            if lines_names(repo, mb)?.iter().any(|n| !kept.contains(n)) {
                return Some(true);
            }
        }
        Some(false)
    };
    read().unwrap_or(true)
}

/// The trust list of the project at `base`: the entries of its files (`TRUST_FILES`, Issue 2330:
/// their union), and the tests its `LINES_FILE` names (`lines_names`); `None` when no place holds
/// the file, when one place holds one that cannot be read (`Place::Unreadable`), or when
/// `LINES_FILE` cannot be read.
pub fn trust_list(repo: &Path, base: &str) -> Option<Vec<String>> {
    trust_list_with(repo, base, &Door::none())
}

/// `trust_list` with the trust list set at the door (Issue 2394) as a third place.
pub fn trust_list_with(repo: &Path, base: &str, door: &Door) -> Option<Vec<String>> {
    Some(
        trust_list_sourced(repo, base, door)
            .ok()?
            .into_iter()
            .map(|(e, _)| e)
            .collect(),
    )
}

/// The `Err` of `trust_list_sourced` when no place holds a trust list.
pub const NO_LIST: &str = "no trust list";

/// Issue 2394: the trust list with the place that holds each entry (a file, `LINES_FILE`, or
/// `door:trust-paths`); `Err` names the place that cannot be read, which `trust_list_with` reads
/// as no list.
pub fn trust_list_sourced(
    repo: &Path,
    base: &str,
    door: &Door,
) -> Result<Vec<(String, &'static str)>, &'static str> {
    // No place holds a trust list: no list (fail closed), as a file that is not there has always
    // been.
    let mut out = places_with(repo, base, &TRUST_FILES, door.of(DOOR_TRUST))?.ok_or(NO_LIST)?;
    let names = lines_names(repo, base).ok_or(LINES_FILE)?;
    out.extend(names.into_iter().map(|n| (n, LINES_FILE)));
    Ok(out)
}

/// Issue 2330: the trust list file, of `TRUST_FILES`, that a pull request whose own paths are
/// `paths` changes; the first place when it changes both.
pub fn trust_list_changed(paths: &[String]) -> Option<&'static str> {
    TRUST_FILES
        .into_iter()
        .find(|f| paths.iter().any(|p| p == f))
}

/// Issue 2900: each file of `HOLD_FILES` that `head` holds otherwise than a merge base of `base` and
/// `head` does. Every merge base is read, as in `drops_lines_name`: in a criss-cross history one
/// may lack a file that another holds and `head` deleted. `None` when git fails.
pub(crate) fn hold_lists_changed(repo: &Path, base: &str, head: &str) -> Option<Vec<&'static str>> {
    let bases = git(repo, &["merge-base", "--all", base, head])?;
    let bases = String::from_utf8_lossy(&bases);
    let mut out = Vec::new();
    for file in HOLD_FILES {
        let entry = |rev: &str| git(repo, &["ls-tree", "-z", rev, "--", file]);
        let at_head = entry(head)?;
        for mb in bases.split_whitespace() {
            if entry(mb)? != at_head {
                out.push(file);
                break;
            }
        }
    }
    Some(out)
}

/// Whether two entries (a path, or a folder ending in `/`) name a common path.
pub(crate) fn overlaps(a: &str, b: &str) -> bool {
    a == b || (a.ends_with('/') && b.starts_with(a)) || (b.ends_with('/') && a.starts_with(b))
}

/// Whether `path` touches a trust boundary under `list`; `existing_test` says whether `path` is,
/// or (a folder) holds, an existing test.
pub fn touches(path: &str, list: &[String], existing_test: &dyn Fn(&str) -> bool) -> bool {
    BUILT_IN.iter().any(|b| overlaps(b, path))
        || list.iter().any(|e| overlaps(e, path))
        || existing_test(path)
}

/// Whether `path` is a test the gate counts as one that `base` holds, or, for a folder (ending in
/// `/`), whether `base` holds such a test under it. A tree that cannot be read counts as holding
/// one (the person is asked).
pub(crate) fn existing_test(repo: &Path, base: &str, path: &str) -> bool {
    match path.strip_suffix('/') {
        None => {
            gate::is_test(path)
                && git(repo, &["cat-file", "-e", &format!("{base}:{path}")]).is_some()
        }
        Some(dir) => {
            match git(
                repo,
                &["ls-tree", "-r", "-z", "--name-only", base, "--", dir],
            ) {
                Some(out) => out
                    .split(|b| *b == 0)
                    .filter(|n| !n.is_empty())
                    .any(|n| gate::is_test(&String::from_utf8_lossy(n))),
                None => true,
            }
        }
    }
}

/// Issue 1758: whether `base` holds the file `path` as a test: one `gate::is_test` accepts that
/// the base holds, or a `.rs` file whose content at base holds a test item (the rule the design
/// round's `design-held-tests` marker uses).
fn held_test(repo: &Path, base: &str, path: &str) -> bool {
    if path.ends_with('/') {
        return false;
    }
    let at = format!("{base}:{path}");
    if gate::is_test(path) {
        return git(repo, &["cat-file", "-e", &at]).is_some();
    }
    path.ends_with(".rs")
        && git(repo, &["cat-file", "blob", &at])
            .is_some_and(|t| gate::holds_tests(&String::from_utf8_lossy(&t)))
}

/// Issue 1758: whether `path` is a regular file of the tree `rev`.
fn regular_at(repo: &Path, rev: &str, path: &str) -> bool {
    git(repo, &["ls-tree", "-z", rev, "--", path]).is_some_and(|out| {
        let line = String::from_utf8_lossy(&out);
        line.split('\0').any(|l| {
            l.split_once('\t')
                .is_some_and(|(meta, name)| name == path && meta.starts_with("100"))
        })
    })
}

/// Issue 1758: whether `path`, a test file `base` holds, is an everyday test under `list`: a
/// file, not a support file by the acceptance checker's classification
/// (`gate::is_support_file`), a regular file at `base`, and `gate::everyday_path`.
fn everyday_test(repo: &Path, base: &str, path: &str, list: &[String]) -> bool {
    !path.ends_with('/')
        && !gate::is_support_file(path)
        && gate::everyday_path(path, list)
        && regular_at(repo, base, path)
}

/// Issue 2812: whether the `delegate_sent` of `task` carries `trust_hold`: makibad holds it while
/// its changes touch the hold list and no design of it is approved. A task dispatched before that
/// mark is not judged.
pub(crate) fn trust_hold(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                        WHERE r.task_id = ?1 AND e.kind = 'delegate_sent'
                          AND json_extract(e.payload_json, '$.trust_hold') = 1)",
        [task],
        |r| r.get(0),
    )
}

/// Issue 2812: what a held task does next, the end of every refusal that names the hold, and by
/// which a caller tells the hold's reason from a `design_first` task's (whose approval is the
/// person's alone).
pub const HOLD_NEXT: &str = "write the design, have it reviewed and report it blocked; the \
     secretary adds the design question with pending add, stop_kind design, and escalates it: \
     makibad approves it where it may, or the person answers yes. The change stays in the \
     worktree meanwhile. Where the branch must be rebuilt for it, first take the change out: keep, \
     git apply -R .makiba-keep/change.patch, git reset -q -- <path> for each new file of the \
     change, and git status shows nothing";

/// Issue 2812: whether `path` is one of makiba's two lists that decide what is held and who
/// approves it. Every change of one that the merge gate sees is put to the person.
fn list_file(path: &str) -> bool {
    TRUST_FILES.contains(&path) || HOLD_FILES.contains(&path)
}

/// Issue 2812: the hold list of the project at `base`: the entries of `HOLD_FILES` (their union);
/// where no place holds one, the trust list (`trust_list_sourced`); where there is none either,
/// nothing beside `BUILT_IN`. `Err` names the place that cannot be read.
pub(crate) fn hold_list(repo: &Path, base: &str, door: &Door) -> Result<Vec<String>, &'static str> {
    let sourced = match places(repo, base, &HOLD_FILES)? {
        Some(lines) => lines,
        None => match trust_list_sourced(repo, base, door) {
            Err(NO_LIST) => Vec::new(),
            other => other?,
        },
    };
    Ok(sourced.into_iter().map(|(e, _)| e).collect())
}

/// Issue 2812: the paths of `judged` that are held under `list` (`hold_list`): those a built-in
/// place or the list covers, every one when the list cannot be read; a test outside the built-in
/// places never is. None when the change is of the lists alone: at least one is a list file, each
/// of them is still changed in `net`, the net change the merge gate judges, and any other path is
/// a test or a document that is neither in a built-in place nor on the list.
pub(crate) fn held_paths(
    judged: &BTreeSet<String>,
    net: &BTreeSet<String>,
    list: &Result<Vec<String>, &'static str>,
) -> Vec<String> {
    let built_in = |p: &str| BUILT_IN.iter().any(|b| overlaps(b, p));
    let listed = |p: &str| {
        list.as_ref()
            .is_ok_and(|l| l.iter().any(|e| overlaps(e, p)))
    };
    let lists_alone = judged.iter().any(|p| list_file(p))
        && judged.iter().all(|p| {
            if list_file(p) {
                return net.contains(p);
            }
            let beside = gate::is_test(p) || p.ends_with(".md") || p.starts_with("docs/");
            beside && !built_in(p) && !listed(p)
        });
    if lists_alone {
        return Vec::new();
    }
    judged
        .iter()
        .filter(|p| built_in(p) || (!gate::is_test(p) && (list.is_err() || listed(p))))
        .cloned()
        .collect()
}

/// Issue 2812: `paths` in one line, the first 20 of them.
fn named(paths: &[String]) -> String {
    let more = paths.len().saturating_sub(20);
    let mut out = paths[..paths.len() - more].join(", ");
    if more > 0 {
        out.push_str(&format!(" and {more} more"));
    }
    out
}

/// Issue 2812: the paths in which `commit` differs from the merge git itself makes of its parents
/// `one` and `two`, with each path that merge left in conflict: what the merge commit changes by
/// itself, and not what either side brought in cleanly.
fn merge_changes(
    repo: &Path,
    commit: &str,
    one: &str,
    two: &str,
) -> Result<BTreeSet<String>, gate::Reject> {
    let (made, mut changed) = gate::merge_tree(repo, one, two)?;
    let held = gate::tree(repo, commit)?;
    changed.extend(
        made.keys()
            .chain(held.keys())
            .filter(|p| made.get(*p) != held.get(*p))
            .cloned(),
    );
    Ok(changed)
}

/// Issue 2812: the paths the commits `base..sent` change, each commit's own whatever a later one
/// puts back, with the net change's (`gate::own_paths`, what the merge gate judges); and those of
/// the net change alone. A commit of one parent is compared with it, one of two by
/// `merge_changes`, one of more with its first. `Err` when git fails.
fn sent_paths(
    repo: &Path,
    base: &str,
    sent: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let failed = |what: &str| format!("the paths the branch changes cannot be read ({what})");
    let net: BTreeSet<String> = gate::own_paths(repo, base, sent)
        .map_err(|e| failed(&e.0))?
        .into_iter()
        .collect();
    let mut judged = net.clone();
    let range = format!("{base}..{sent}");
    let commits = git(repo, &["rev-list", "--parents", &range, "--"])
        .ok_or_else(|| failed("git rev-list"))?;
    for line in String::from_utf8_lossy(&commits).lines() {
        let ids: Vec<&str> = line.split(' ').collect();
        let names = match ids[..] {
            [commit, one, two] => {
                judged.extend(merge_changes(repo, commit, one, two).map_err(|e| failed(&e.0))?);
                continue;
            }
            [commit, first, ..] => git(
                repo,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-only",
                    "--no-renames",
                    "--ignore-submodules=none",
                    first,
                    commit,
                ],
            ),
            _ => git(repo, &["ls-tree", "-r", "-z", "--name-only", ids[0]]),
        }
        .ok_or_else(|| failed("git diff-tree"))?;
        judged.extend(
            names
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned()),
        );
    }
    Ok((judged, net))
}

/// Issue 2812: the push's check of a held task with no yes by the person or the operator: why the
/// branch at `sent` may not go to origin, or `None`. Every path its commits change (`sent_paths`)
/// is judged against the hold list at `base` (`held_paths`). `approved`: the files of the design
/// makibad approved, if it approved one; they are let go, but not one the trust list at `base`
/// covers now, and none while the hold list cannot be read.
pub(crate) fn hold_refusal(
    repo: &Path,
    base: &str,
    sent: &str,
    approved: &[String],
    door: &Door,
) -> Option<String> {
    let (judged, net) = match sent_paths(repo, base, sent) {
        Ok(p) => p,
        Err(e) => return Some(format!("{e}; nothing was pushed")),
    };
    let list = hold_list(repo, base, door);
    let mut held = held_paths(&judged, &net, &list);
    if list.is_ok()
        && !approved.is_empty()
        && let Some(trust) = trust_list_with(repo, base, door)
    {
        held.retain(|p| touches(p, &trust, &|_| false) || !approved.iter().any(|f| overlaps(f, p)));
    }
    if held.is_empty() {
        return None;
    }
    let (why, only) = match list {
        Ok(_) => (
            "which the project's hold list covers and no approved design of this task lets go"
                .to_string(),
            "",
        ),
        Err(place) => (
            format!("and the project's hold list cannot be read ({place})"),
            "only the person's yes opens the hold until it can: ",
        ),
    };
    Some(format!(
        "commits of the branch change {}, {why} (a change that a later commit puts back counts \
         too): {only}{HOLD_NEXT}. Line L-K13, Issue 2812; nothing was pushed",
        named(&held)
    ))
}

/// Issue 2812: the project of `task`: its slug and its default branch.
pub(crate) fn project_branch(
    c: &Connection,
    task: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    c.query_row(
        "SELECT p.slug, COALESCE(p.default_branch, 'main')
         FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
        [task],
        |r| r.try_into(),
    )
    .optional()
}

/// Issue 2812: the commit of the default branch `branch` in the project's own clone, which no
/// worker writes. The ref of exactly that name: `rev-parse` would also take a tag called so.
pub(crate) fn clone_base(clone: &Path, branch: &str) -> Option<String> {
    let text = |out: Vec<u8>| String::from_utf8_lossy(&out).trim().to_string();
    let name = format!("refs/remotes/origin/{branch}");
    let id = text(git(clone, &["show-ref", "--verify", "--hash", &name])?);
    let commit = format!("{id}^{{commit}}");
    git(clone, &["rev-parse", "--verify", "-q", &commit]).map(text)
}

/// Issue 2812: whether the project's own clone has no ref of origin's `branch` at all: git's own
/// answer to that question (`show-ref --exists`, exit code 2). A ref that is there and cannot be
/// read, a git too old for the question and one that does not run are all `false`.
fn no_clone_ref(clone: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(clone)
        .args(["-c", run_repo::HOOKS_OFF, "show-ref", "--exists"])
        .arg(format!("refs/remotes/origin/{branch}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.code() == Some(2))
}

/// Issue 2812: the place that keeps the hold list of `task`'s project from being read now, at the
/// default branch of its clone under `repos`; `None` when it can be read.
pub(crate) fn hold_unreadable(
    c: &Connection,
    repos: &Path,
    task: &str,
) -> rusqlite::Result<Option<&'static str>> {
    let nowhere = Some("the project's default branch");
    let Some((slug, branch)) = project_branch(c, task)? else {
        return Ok(nowhere);
    };
    let door = Door::load(c, &slug)?;
    let clone = repos.join(slug);
    Ok(match clone_base(&clone, &branch) {
        None => nowhere,
        Some(base) => hold_list(&clone, &base, &door).err(),
    })
}

/// SQL: whether a triage lane started the run `alias` from an Issue whose stop line is `decision`
/// (Issue 2932), as its `delegate_sent` says. The mark is written once, at the dispatch.
fn decision_sql(alias: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM events de WHERE de.run_id = {alias}.id AND de.kind = 'delegate_sent'
           AND json_extract(de.payload_json, '$.stop_line') = '{}')",
        super::belt::DECISION
    )
}

/// SQL: whether the person themself, not the operator and nobody else, answered a design entry of
/// the run `alias` yes. The one place that judges which yes opens a task of `decision_sql`.
fn person_yes_sql(alias: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM pending dp WHERE dp.run_id = {alias}.id AND dp.kind = 'question'
           AND dp.status = 'answered' AND dp.answer = 'yes' AND dp.answered_by = '{}'
           AND json_extract(dp.context_json, '$.kind') = 'design')",
        crate::spec::AGENT_PERSON
    )
}

/// SQL: whether the run `alias` holds one of its project's places for designs (Issue 2932,
/// `belt::LANE_DESIGNS_MAX`): a task of `decision_sql`, not closed, without the person's yes.
pub(crate) fn undecided_sql(alias: &str) -> String {
    format!(
        "({alias}.status NOT IN ('completed', 'abandoned') AND {} AND NOT {})",
        decision_sql(alias),
        person_yes_sql(alias)
    )
}

/// Issue 2932: for a task of `decision_sql`, whether the person themself said yes to its design,
/// whatever the status of its run; `None` for any other task.
pub(crate) fn decided(c: &Connection, task: &str) -> rusqlite::Result<Option<bool>> {
    c.query_row(
        &format!(
            "SELECT {} FROM runs r WHERE r.task_id = ?1 AND {}",
            person_yes_sql("r"),
            decision_sql("r")
        ),
        [task],
        |r| r.get(0),
    )
    .optional()
}

/// Issue 2932: puts the owner mark on `context`, of a question for `task`, when it asks for the
/// design of a task of `decision_sql`: the door then refuses the operator, whose yes does not
/// count there.
pub(crate) fn mark_decision(
    c: &Connection,
    task: &str,
    context: &mut Value,
) -> rusqlite::Result<()> {
    if context["kind"] == "design" && decided(c, task)?.is_some() {
        context["owner"] = json!(true);
    }
    Ok(())
}

/// Who answered a design entry of `task` yes.
fn yes_by(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT p.answered_by FROM pending p JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
           AND p.answer = 'yes' AND json_extract(p.context_json, '$.kind') = 'design'",
    )?;
    let by: Vec<Option<String>> = st
        .query_map([task], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(by.into_iter().flatten().collect())
}

/// Issue 2812: whether a design entry of `task` was answered yes by the person or the operator.
pub(crate) fn person_approved(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    let by = yes_by(c, task)?;
    Ok(by.iter().any(|b| crate::spec::approved_for_the_person(b)))
}

/// Issue 2812: why `task` waits for a design although it was not dispatched `design_first`, or
/// `None`: it is a `trust_hold` task, a `keep` of it found a path of the hold list changed
/// (`change_kept`, `held`), and no design entry of it was answered yes by the person, the operator
/// or makibad. makibad's yes does not count while `unreadable` names a place of the hold list that
/// cannot be read.
pub(crate) fn hold_wait(
    c: &Connection,
    task: &str,
    unreadable: &dyn Fn() -> rusqlite::Result<Option<&'static str>>,
) -> rusqlite::Result<Option<String>> {
    let held = kept_held(c, task)?;
    if held.is_empty() || person_approved(c, task)? {
        return Ok(None);
    }
    if !makibad_only(c, task)? {
        return Ok(Some(hold_words(task, &held, None)));
    }
    Ok(unreadable()?.map(|place| hold_words(task, &held, Some(place))))
}

/// Issue 2812: the paths of the hold list the `keep`s of `task` found changed (`change_kept`,
/// `held`); none for a task that is no `trust_hold` task.
fn kept_held(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    if !trust_hold(c, task)? {
        return Ok(Vec::new());
    }
    c.prepare(
        "SELECT DISTINCT h.value FROM events e JOIN runs r ON r.id = e.run_id
         JOIN json_each(e.payload_json, '$.held') h
         WHERE r.task_id = ?1 AND e.kind = 'change_kept' ORDER BY h.value",
    )?
    .query_map([task], |r| r.get(0))?
    .collect()
}

/// Issue 2812: `kept_held` of a task whose hold makibad's yes alone opens, which holds only while
/// the hold list can be read; else none. The push asks that at the base it fetches
/// (`unreadable_wait`).
pub(crate) fn opened_by_makibad(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    if !makibad_only(c, task)? {
        return Ok(Vec::new());
    }
    kept_held(c, task)
}

/// Issue 2812: why `task` waits although makibad approved its design: `opened`
/// (`opened_by_makibad`) is not empty and the hold list at `base` cannot be read. `None` when it
/// does not wait.
pub(crate) fn unreadable_wait(
    repo: &Path,
    base: &str,
    door: &Door,
    task: &str,
    opened: &[String],
) -> Option<String> {
    if opened.is_empty() {
        return None;
    }
    let place = hold_list(repo, base, door).err()?;
    Some(hold_words(task, opened, Some(place)))
}

/// Issue 2812: why `task`, whose kept change touches `held`, waits. `unreadable`: the place of the
/// hold list that cannot be read, while makibad's yes does not count.
fn hold_words(task: &str, held: &[String], unreadable: Option<&str>) -> String {
    let only = unreadable.map_or(String::new(), |place| {
        format!(
            " by the person, whose yes alone counts while the hold list cannot be read ({place})"
        )
    });
    format!(
        "the change task {task} kept touches the project's hold list ({}) and no design of it is \
         approved{only}: {HOLD_NEXT}",
        named(held)
    )
}

/// Whether `task` was dispatched `design_first` (Issue 337).
pub(super) fn design_first(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events e JOIN runs r ON r.id = e.run_id
                        WHERE r.task_id = ?1 AND e.kind = 'delegate_sent'
                          AND json_extract(e.payload_json, '$.design_first') = 1)",
        [task],
        |r| r.get(0),
    )
}

/// Whether makibad has answered a design entry of `task` already.
fn approved_before(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending p JOIN runs r ON r.id = p.run_id
                        WHERE r.task_id = ?1 AND p.kind = 'question'
                          AND json_extract(p.context_json, '$.kind') = 'design'
                          AND p.answered_by = ?2)",
        rusqlite::params![task, BY],
        |r| r.get(0),
    )
}

/// What `decide` approves on: the review round, and the files read from its note.
pub fn decide(c: &Connection, repos: &Path, id: i64) -> rusqlite::Result<Option<Value>> {
    // A design entry with no `owner` mark, still open; its `edits_tests` (Issue 1758), if any.
    let entry: Option<(String, String, Option<String>)> = c
        .query_row(
            "SELECT r.task_id, pr.slug,
                    CASE WHEN json_type(p.context_json, '$.edits_tests') IS NULL THEN NULL
                         ELSE json_extract(p.context_json, '$.edits_tests') END
             FROM pending p
             JOIN runs r ON r.id = p.run_id JOIN projects pr ON pr.id = r.project_id
             WHERE p.id = ?1 AND p.kind = 'question' AND p.status = 'open'
               AND json_extract(p.context_json, '$.kind') = 'design'
               AND coalesce(json_extract(p.context_json, '$.owner'), 0) = 0",
            [id],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((task, project, edits)) = entry else {
        return Ok(None);
    };
    // An `edits_tests` that is not an array of paths is not judged: the person is asked.
    let edits: Vec<String> = match edits {
        None => Vec::new(),
        Some(e) => match serde_json::from_str(&e) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        },
    };
    if design_first(c, &task)? || approved_before(c, &task)? {
        return Ok(None);
    }
    let round: Option<(i64, String, String)> = c
        .query_row(
            "SELECT id, args_json, result_json FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'design'
             ORDER BY id DESC LIMIT 1",
            [crate::spec::worker_agent_id(&task)],
            |r| r.try_into(),
        )
        .optional()?;
    let Some((command, args, result)) = round else {
        return Ok(None);
    };
    let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
    let result: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
    let r = &result["result"];
    let zero = |k: &str| r["findings"][k].as_i64() == Some(0);
    // Issue 2417: a `fix-unread` answer stands for its round, whose Majors the design states
    // fixed (the door checked their count); its diff rounds read the fixes.
    let fix_unread = r["verdict"] == json!("fix-unread");
    // Issue 2342: an answer the ledger did not count (a cut round, or the late answer of a round
    // makibad's stop had already ended) is no round to approve on: the person is asked.
    if !(r["verdict"] == json!("passed") || fix_unread)
        || r["counted"] == json!(false)
        || !zero("blocker")
        || !(zero("major") || fix_unread)
    {
        return Ok(None);
    }
    // Issue 1651: the newest round is the one judged. A round started after the one answered, still
    // running or cut off, has found nothing yet: the person is asked.
    let newer: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'codex_round_started'
           AND json_extract(payload_json, '$.task') = ?1
           AND json_extract(payload_json, '$.mode') = 'design'
           AND json_extract(payload_json, '$.round') > ?2)",
        rusqlite::params![task, r["round"].as_i64()],
        |row| row.get(0),
    )?;
    if newer {
        return Ok(None);
    }
    let Some(note) = args["note"].as_str() else {
        return Ok(None);
    };
    let Some(files) = files_of(note) else {
        return Ok(None);
    };
    let Some(base) = r["base"].as_str().filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    let repo = repos.join(&project);
    let door = Door::load(c, &project)?;
    let Some(list) = trust_list_with(&repo, base, &door) else {
        return Ok(None);
    };
    // Issue 2812: while the hold list cannot be read, only the person's yes opens a hold. It is
    // read at the default branch as the clone has it from origin; only where the clone has no such
    // ref (a registered project's has: `project`), at the round's base, as the trust list is. The
    // wait, `keep` and the push ask again, and none of them goes on without that ref.
    if trust_hold(c, &task)? {
        let Some((_, branch)) = project_branch(c, &task)? else {
            return Ok(None);
        };
        let at = match clone_base(&repo, &branch) {
            Some(id) => id,
            None if no_clone_ref(&repo, &branch) => base.to_string(),
            None => return Ok(None),
        };
        if hold_list(&repo, &at, &door).is_err() {
            return Ok(None);
        }
    }
    // Issue 2429: a design that lists a place writing a pending entry without the entry-words
    // test and both screen word files (or the line saying it adds none) is not approved.
    if entry_words_missing(note, &repo, base).is_some() {
        return Ok(None);
    }
    // Issue 1758: every path of `edits_tests` is one the note lists.
    if edits.iter().any(|e| !files.contains(e)) {
        return Ok(None);
    }
    let existing = |p: &str| existing_test(&repo, base, p);
    // Issue 1758: the files to judge are those that touch a trust boundary, those the entry names
    // in `edits_tests`, and source files holding unit tests whether named there or not; each must
    // be an everyday test the base holds, and then the round must have found that the design
    // keeps the same checks and adds no word the person reads.
    let judged: Vec<&String> = files
        .iter()
        .filter(|f| touches(f, &list, &existing) || edits.contains(f) || held_test(&repo, base, f))
        .collect();
    let everyday = |f: &str| held_test(&repo, base, f) && everyday_test(&repo, base, f, &list);
    if judged.iter().any(|f| !everyday(f)) {
        return Ok(None);
    }
    let same = r["same_checks"] == json!(true) && r["adds_words"] == json!(false);
    if !judged.is_empty() && !same {
        return Ok(None);
    }
    let everyday_tests: Vec<&String> = if same {
        files.iter().filter(|f| everyday(f)).collect()
    } else {
        Vec::new()
    };
    let mut on = json!({
        "review_command": command,
        "round": r["round"],
        "reader": r["reader"],
        "findings": r["findings"],
        "head": r["head"],
        "base": base,
        "note_sha256": super::door::sha256_hex(note),
        "files": files,
    });
    if !r["same_checks"].is_null() || !r["adds_words"].is_null() {
        on["same_checks"] = r["same_checks"].clone();
        on["adds_words"] = r["adds_words"].clone();
        on["everyday_tests"] = json!(everyday_tests);
    }
    if fix_unread {
        on["fix_unread"] = json!(true);
    }
    Ok(Some(on))
}

/// Issue 1758: the everyday tests of `task` that makibad's design approval covers
/// (`approved_on.everyday_tests` of the design entry it answered yes); empty when none.
pub fn everyday_tests(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    approved_on(c, task, "$.approved_on.everyday_tests")
}

/// Issue 2812: the files of the design of `task` that makibad approved (`approved_on.files`);
/// empty when none.
pub(crate) fn approved_files(c: &Connection, task: &str) -> rusqlite::Result<Vec<String>> {
    approved_on(c, task, "$.approved_on.files")
}

/// The list of paths at `path` of the design entry of `task` that makibad answered yes; empty when
/// there is none.
fn approved_on(c: &Connection, task: &str, path: &str) -> rusqlite::Result<Vec<String>> {
    let on: Option<String> = c
        .query_row(
            "SELECT json_extract(p.context_json, ?3) FROM pending p
             JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
               AND p.answer = 'yes' AND p.answered_by = ?2
               AND json_extract(p.context_json, '$.kind') = 'design'
             ORDER BY p.id DESC LIMIT 1",
            rusqlite::params![task, BY, path],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(on
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

/// The number of fixes a design note states, in the strict accepted form: exactly one line that is
/// `Fixes:` alone, then one or more lines `- <text>` (text not blank) up to the first blank line or
/// the end. Any other shape is `None` (Issue 1760).
pub fn fixes_of(note: &str) -> Option<usize> {
    fix_lines(note).map(|f| f.len())
}

/// Issue 2417: the fixes a design note states, each line's text after `- `, in the strict form
/// `fixes_of` counts; `None` for any other shape.
pub fn fix_lines(note: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = note.lines().collect();
    let heads: Vec<usize> = (0..lines.len()).filter(|i| lines[*i] == "Fixes:").collect();
    let [head] = heads[..] else { return None };
    let mut out = Vec::new();
    for line in &lines[head + 1..] {
        if line.is_empty() {
            break;
        }
        let text = line.strip_prefix("- ")?;
        if text.trim().is_empty() {
            return None;
        }
        out.push(text.to_string());
    }
    (!out.is_empty()).then_some(out)
}

/// Issue 2417: the most fixes a `fix-unread` answer takes, and the most bytes of each: the
/// bounds of the findings an extension round carries (Issue 2414), which keep the reader's prompt
/// far below the argument cap. A note past them is refused as before; nothing is cut.
pub const FIXES_MAX: usize = 20;
pub const FIX_BYTES: usize = 400;

/// The newest answered design round of `task` that counted: its command id and result. A round
/// whose reader was unavailable, or that was answered as not counted, is passed over.
fn last_counted_design(c: &Connection, task: &str) -> rusqlite::Result<Option<(i64, Value)>> {
    // Issue 2214: a round whose reader was unavailable was not counted; the round before it is
    // the one judged. Issue 2342: so is any other round answered as not counted (cut short, or
    // ended by makibad's stop before its late answer).
    let round: Option<(i64, String)> = c
        .query_row(
            "SELECT id, result_json FROM commands
             WHERE verb = 'review' AND actor = ?1 AND status = 'done'
               AND json_extract(result_json, '$.result.kind') = 'design'
               AND COALESCE(json_extract(result_json, '$.result.verdict'), '') != 'unavailable'
               AND COALESCE(json_extract(result_json, '$.result.counted'), 1) != 0
             ORDER BY id DESC LIMIT 1",
            [crate::spec::worker_agent_id(task)],
            |r| r.try_into(),
        )
        .optional()?;
    Ok(round.map(|(id, result)| {
        let result: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
        (id, result["result"].clone())
    }))
}

/// Issue 2417: whether a design round `task` asks for past its allowance (`used` rounds, of
/// `allowed`), where no extra round runs, is answered `fix-unread`: the task has had none yet;
/// its last counted design round is round `used`, passed with no Blocker and at least one Major;
/// and `note` states at least as many fixes (`fix_lines`), at most `FIXES_MAX`, none over
/// `FIX_BYTES` or holding a control character. Its value: that round's number, command id,
/// reader, findings, base and head, the fixes named `D1`.. with their text, and the note's files
/// (`files_of`, none when not in the strict form). `None`: the round is refused as before.
pub fn fix_unread(
    c: &Connection,
    task: &str,
    note: &str,
    used: i64,
    allowed: Option<i64>,
) -> rusqlite::Result<Option<Value>> {
    if allowed.is_none_or(|a| used < a) {
        return Ok(None);
    }
    let had: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'design_fix_unread'
                        AND json_extract(payload_json, '$.task') = ?1)",
        [task],
        |r| r.get(0),
    )?;
    if had {
        return Ok(None);
    }
    let Some((command, r)) = last_counted_design(c, task)? else {
        return Ok(None);
    };
    let majors = r["findings"]["major"].as_i64().unwrap_or(0);
    if r["verdict"] != json!("passed")
        || r["round"].as_i64() != Some(used)
        || r["findings"]["blocker"].as_i64() != Some(0)
        || majors < 1
    {
        return Ok(None);
    }
    let Some(fixes) = fix_lines(note) else {
        return Ok(None);
    };
    if (fixes.len() as i64) < majors
        || fixes.len() > FIXES_MAX
        || fixes
            .iter()
            .any(|f| f.len() > FIX_BYTES || f.chars().any(char::is_control))
    {
        return Ok(None);
    }
    let fixes: Vec<Value> = fixes
        .iter()
        .enumerate()
        .map(|(i, f)| json!({"name": format!("D{}", i + 1), "fix": f}))
        .collect();
    Ok(Some(json!({
        "round": used,
        "after": command,
        "reader": r["reader"],
        "findings": r["findings"],
        "majors": majors,
        "fixes": fixes,
        "files": files_of(note).unwrap_or_default(),
    })))
}

/// Issue 1760: whether the design round `task` asks for now, past the cap, is the one extra round
/// makibad runs itself: `used` is the cap (the task's design maximum, Issue 2419) and so is the
/// allowance; the newest answered design round is that last round and passed with no blocker and at least one major; `note` states at least
/// as many fixes as majors (`fixes_of`); and its files (`files_of`) touch no trust boundary at
/// `base` in the project's clone. Its reason and the command id of the round it follows, or `None`
/// (the round is refused as before).
#[allow(clippy::too_many_arguments)]
pub fn extra_round(
    c: &Connection,
    repos: &Path,
    task: &str,
    project: &str,
    note: &str,
    base: &str,
    used: i64,
    allowed: Option<i64>,
) -> rusqlite::Result<Option<Value>> {
    // Issue 2419: the task's design maximum, the person's setting.
    let cap = super::review::rounds_max(c, task, "design")?;
    if used != cap || allowed != Some(cap) {
        return Ok(None);
    }
    let Some((command, result)) = last_counted_design(c, task)? else {
        return Ok(None);
    };
    let r = &result;
    let majors = r["findings"]["major"].as_i64().unwrap_or(0);
    if r["verdict"] != json!("passed")
        || r["round"].as_i64() != Some(cap)
        || r["findings"]["blocker"].as_i64() != Some(0)
        || majors < 1
    {
        return Ok(None);
    }
    if fixes_of(note).is_none_or(|n| (n as i64) < majors) {
        return Ok(None);
    }
    let Some(files) = files_of(note) else {
        return Ok(None);
    };
    if base.is_empty() {
        return Ok(None);
    }
    let repo = repos.join(project);
    let door = Door::load(c, project)?;
    let Some(list) = trust_list_with(&repo, base, &door) else {
        return Ok(None);
    };
    let existing = |p: &str| existing_test(&repo, base, p);
    if files.iter().any(|f| touches(f, &list, &existing)) {
        return Ok(None);
    }
    let reason = format!(
        "round {cap} left no Blocker and {majors} Major(s) whose fixes the design states under \
         Fixes:, on files that touch no trust boundary and no existing test: one extra design \
         round run by makibad (Issue 1760)"
    );
    Ok(Some(json!({"reason": reason, "after": command})))
}

/// Whether the one design approval of `task` is makibad's: an entry it answered yes, and none the
/// person or the operator answered yes.
pub fn makibad_only(c: &Connection, task: &str) -> rusqlite::Result<bool> {
    Ok(yes_by(c, task)?.iter().any(|b| b == BY) && !person_approved(c, task)?)
}

/// Issue 2269: the behaviour changes the person accepted at `task`'s design, as (entry id, the
/// person's words), oldest entry first. Each is the note of the newest done `answer` command of a
/// design entry of the task that stands answered yes by the person, kept only when that command
/// is the person's own (`person`, not the operator), says yes and has a note that is not blank.
/// Nothing a worker writes is read: the words are the person's, as the door recorded them.
pub fn accepted_at_design(c: &Connection, task: &str) -> rusqlite::Result<Vec<(i64, String)>> {
    let person = crate::spec::AGENT_PERSON;
    let mut st = c.prepare(
        "SELECT p.id, json_extract(c.args_json, '$.note')
         FROM pending p
         JOIN runs r ON r.id = p.run_id
         JOIN commands c ON c.id = (
                SELECT max(k.id) FROM commands k
                WHERE k.verb = 'answer' AND k.status = 'done' AND json_valid(k.args_json)
                  AND json_extract(k.args_json, '$.id') = p.id)
         WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
           AND p.answer = 'yes' AND p.answered_by = ?2
           AND json_valid(p.context_json) AND json_extract(p.context_json, '$.kind') = 'design'
           AND c.actor = ?2 AND json_extract(c.args_json, '$.answer') = 'yes'
           AND json_type(c.args_json, '$.note') = 'text'
         ORDER BY p.id",
    )?;
    let rows = st
        .query_map(rusqlite::params![task, person], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, note)| !note.trim().is_empty())
        .collect())
}

/// The push's check for a task whose one design approval is makibad's: why the branch at `sent`
/// may not go to origin, or `None`. Every path it changes against `base` (renames at both ends) is
/// judged as `decide` judges a listed file, an existing test included whatever the test commit
/// declares; and every test the gate finds edited against the merge base, with no test commit
/// left out (unit tests in a source file), touches too. Issue 1758: a path of `allowed` (the
/// approval's `everyday_tests`) that `sent` holds as a regular file and that is still an everyday
/// test under the list at `base` (not a helper, `gate::everyday_path`) is not refused.
pub fn push_refusal(repo: &Path, base: &str, sent: &str, allowed: &[String]) -> Option<String> {
    push_refusal_with(repo, base, sent, allowed, &Door::none())
}

/// `push_refusal` with the trust list set at the door (Issue 2394) as a third place; a path the
/// door's entry makes a trust boundary is named with `door:trust-paths`.
pub fn push_refusal_with(
    repo: &Path,
    base: &str,
    sent: &str,
    allowed: &[String],
    door: &Door,
) -> Option<String> {
    let nothing = "; nothing was pushed";
    let sourced = match trust_list_sourced(repo, base, door) {
        Ok(s) => s,
        Err(place) => {
            let unreadable = if TRUST_FILES.contains(&place) || place == door_place(DOOR_TRUST) {
                format!(" ({place} cannot be read)")
            } else {
                String::new()
            };
            return Some(format!(
                "the design of this task was approved by makibad, and the base has no readable \
                 {}{unreadable}, so its changes cannot be judged: add the design question with \
                 pending add, stop_kind design, escalate it, and the person answers yes{nothing}",
                TRUST_FILES.join(" or ")
            ));
        }
    };
    let list: Vec<String> = sourced.iter().map(|(e, _)| e.clone()).collect();
    let from_door = |p: &str| {
        let name = door_place(DOOR_TRUST);
        !BUILT_IN.iter().any(|b| overlaps(b, p))
            && !sourced.iter().any(|(e, s)| *s != name && overlaps(e, p))
            && sourced.iter().any(|(e, s)| *s == name && overlaps(e, p))
    };
    let Some(diff) = git(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &format!("{base}...{sent}"),
        ],
    ) else {
        return Some(format!(
            "the paths the branch changes against {base} cannot be read{nothing}"
        ));
    };
    let mut found: Vec<String> = diff
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| touches(p, &list, &|p| existing_test(repo, base, p)))
        .collect();
    // Read against the merge base, with no test commit: what a test commit changes (its declared
    // tests and helpers) is not left out, so it cannot hide an edited unit test.
    match gate::edited_tests(repo, base, sent, None, &[]) {
        Ok(t) => found.extend(t),
        Err(e) => return Some(format!("{}{nothing}", e.0)),
    }
    found.sort();
    found.dedup();
    found.retain(|p| {
        !(allowed.contains(p)
            && !gate::is_support_file(p)
            && gate::everyday_path(p, &list)
            && regular_at(repo, sent, p))
    });
    if found.is_empty() {
        return None;
    }
    let named: Vec<String> = found
        .iter()
        .map(|p| {
            if from_door(p) {
                format!("{p} ({})", door_place(DOOR_TRUST))
            } else {
                p.clone()
            }
        })
        .collect();
    Some(format!(
        "the design of this task was approved by makibad on files that did not include {}, \
         which touch a trust boundary: add the design question with pending add, stop_kind \
         design, escalate it, and the person answers yes{nothing}",
        named.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strict_form() {
        assert_eq!(
            files_of("x\nFiles:\n- a/b.rs\n- c/\n\n- d"),
            Some(vec!["a/b.rs".into(), "c/".into()])
        );
        assert_eq!(files_of("Files:\n"), None);
        assert_eq!(files_of("Files:\n- a\nFiles:\n- b"), None);
        assert_eq!(files_of("Files:\n- a b"), None);
        assert_eq!(files_of("Files:\n- ../a"), None);
        assert_eq!(files_of("Files:\n* a"), None);
        assert_eq!(files_of("no list"), None);
    }

    #[test]
    fn overlaps_of_paths_and_folders() {
        assert!(overlaps("src/hooks/", "src/hooks/a.rs"));
        assert!(overlaps("src/", "src/hooks/"));
        assert!(overlaps("a.rs", "a.rs"));
        assert!(!overlaps("src/hooks/", "src/hooksx.rs"));
        assert!(!overlaps("a.rs", "a.rsx"));
    }

    /// Issue 2053: two merge bases, `git merge-base`'s single one holding the registry as the
    /// head does; the other names a test the head drops.
    #[test]
    fn a_name_of_any_merge_base_is_missed_when_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        // `git merge-base` picks among merge bases by commit time, so each commit is dated.
        let at = |seconds: u32, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["-c", run_repo::HOOKS_OFF, "-c", "commit.gpgsign=false"])
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .env("GIT_COMMITTER_DATE", format!("@{seconds} +0000"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let run = |args: &[&str]| at(0, args);
        let commit = |registry: Option<&str>, other: &str, seconds: u32| {
            if let Some(text) = registry {
                std::fs::write(repo.join(LINES_FILE), text).unwrap();
            }
            std::fs::write(repo.join(other), other).unwrap();
            run(&["add", "--all"]);
            at(seconds, &["commit", "-q", "-m", other]);
            run(&["rev-parse", "HEAD"])
        };
        let merge = |first: &str, second: &str, registry: &str| {
            run(&["checkout", "-q", "--detach", first]);
            run(&["merge", "-q", "--no-commit", "--no-ff", second]);
            commit(Some(registry), "merged", 1_000_400)
        };
        let names = "\"tests/x.rs\"\n";
        run(&["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let root = commit(Some(names), "root", 1_000_100);
        // The later of the two bases is the one picked.
        let dropped = commit(Some("none\n"), "dropped", 1_000_300);
        run(&["checkout", "-q", "--detach", &root]);
        let kept = commit(None, "kept", 1_000_200);
        let base = merge(&dropped, &kept, names);
        let head = merge(&kept, &dropped, "none\n");
        let all = run(&["merge-base", "--all", &base, &head]);
        assert!(all.contains(&dropped) && all.contains(&kept), "{all}");
        let single = run(&["merge-base", &base, &head]);
        assert_eq!(single, dropped, "the case needs the dropping side picked");
        assert!(drops_lines_name(repo, &base, &head));
        assert!(!drops_lines_name(repo, &base, &base));
    }

    /// A repository on `main` with one commit of `files`, and a git run in it that must pass.
    fn repo_of(files: &[(&str, &str)]) -> (tempfile::TempDir, impl Fn(&[&str]) -> String + use<>) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().to_path_buf();
        let run = move |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", run_repo::HOOKS_OFF, "-c", "commit.gpgsign=false"])
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        run(&["init", "-q", "-b", "main"]);
        put(tmp.path(), files);
        run(&["add", "--all"]);
        run(&["commit", "-q", "-m", "first"]);
        (tmp, run)
    }

    fn put(repo: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    /// Issue 2812, diff review round 1: a merge commit whose tree is exactly the one git writes
    /// for a merge in conflict still changes the paths left in conflict.
    #[test]
    fn a_merge_that_keeps_gits_conflict_changes_the_conflicted_path() {
        let (tmp, run) = repo_of(&[("held.rs", "first\n"), ("plain.rs", "first\n")]);
        let side = |branch: &str, held: &str| {
            run(&["checkout", "-q", "-b", branch, "main"]);
            put(tmp.path(), &[("held.rs", held), (branch, "new\n")]);
            run(&["add", "--all"]);
            run(&["commit", "-q", "-m", branch]);
            run(&["rev-parse", "HEAD"])
        };
        let (one, two) = (side("one", "ours\n"), side("two", "theirs\n"));
        let out = Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(["merge-tree", "--write-tree", "--name-only", &one, &two])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "the merge is in conflict");
        let out = String::from_utf8(out.stdout).unwrap();
        let tree = out.lines().next().unwrap();
        let merge = run(&["commit-tree", tree, "-p", &one, "-p", &two, "-m", "merge"]);
        let changed = merge_changes(tmp.path(), &merge, &one, &two)
            .map_err(|e| e.0)
            .unwrap();
        assert_eq!(changed, BTreeSet::from(["held.rs".to_string()]));
    }

    /// Issue 2812, diff review round 1: of two lists changed, one put back by a later commit is
    /// enough to hold both; until then a change of the lists alone goes.
    #[test]
    fn one_of_two_changed_lists_put_back_ends_the_exemption() {
        let [hold, trust] = [HOLD_FILES[0], TRUST_FILES[0]];
        let (tmp, run) = repo_of(&[(hold, "src/a.rs\n"), (trust, "src/a.rs\n")]);
        let base = run(&["rev-parse", "HEAD"]);
        let commit = |files: &[(&str, &str)]| {
            put(tmp.path(), files);
            run(&["add", "--all"]);
            run(&["commit", "-q", "-m", "lists"]);
            run(&["rev-parse", "HEAD"])
        };
        let refusal = |sent: &str| hold_refusal(tmp.path(), &base, sent, &[], &Door::default());
        let both = commit(&[(hold, "src/b.rs\n"), (trust, "src/b.rs\n")]);
        assert_eq!(refusal(&both), None);
        for (back, other) in [(hold, trust), (trust, hold)] {
            run(&["reset", "-q", "--hard", &both]);
            let sent = commit(&[(back, "src/a.rs\n")]);
            let why = refusal(&sent).expect(back);
            assert!(why.contains(back) && why.contains(other), "{why}");
        }
    }

    /// Issue 2812: makibad approves a held task's design by the hold list at origin's default
    /// branch as the clone has it. Only a clone with no such ref is read at the round's base; a
    /// ref that is there and cannot be read, or a list that cannot, leaves it to the person.
    #[test]
    fn only_a_clone_without_origins_ref_is_read_at_the_rounds_base() {
        use crate::db::writer::{RunUpsert, StateWriter, write_event};
        let files = [(TRUST_FILES[0], "src/a.rs\n"), ("src/b.rs", "// b\n")];
        let (tmp, run) = repo_of(&files);
        let repos = tmp.path().parent().unwrap();
        let slug = tmp.path().file_name().unwrap().to_str().unwrap();
        let base = run(&["rev-parse", "HEAD"]);
        put(tmp.path(), &[(HOLD_FILES[0], "src/b.rs and more\n")]);
        run(&["add", "--all"]);
        run(&["commit", "-q", "-m", "a list that cannot be read"]);
        let broken = run(&["rev-parse", "HEAD"]);

        let state = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&state.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: slug,
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let sent = json!({"kind": "code", "trust_hold": true});
        write_event(&w, "delegate_sent", "makibad", Some("t"), &sent).unwrap();
        let round = json!({"ok": true, "result": {
            "verdict": "passed", "kind": "design", "round": 1, "base": base, "head": base,
            "findings": {"blocker": 0, "major": 0, "minor": 0},
        }});
        let c = w.conn();
        c.execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json)
             VALUES (?1, 'review', ?2, 'done', ?3)",
            rusqlite::params![
                crate::spec::worker_agent_id("t"),
                json!({"kind": "design", "note": "Files:\n- src/b.rs\n"}).to_string(),
                round.to_string()
            ],
        )
        .unwrap();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = 't'), 'question', 'q',
                     '{\"kind\": \"design\"}')",
            [],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        let approves = || decide(c, repos, id).unwrap().is_some();

        assert!(approves(), "no ref of origin's");
        let origin = "refs/remotes/origin/main";
        run(&["update-ref", origin, &base]);
        assert!(approves(), "a ref whose list can be read");
        run(&["update-ref", origin, &broken]);
        assert!(!approves(), "a ref whose list cannot be read");
        let file = tmp.path().join(".git").join(origin);
        for (what, text) in [
            ("a ref that is no id", "garbage\n".to_string()),
            ("a ref to no object", format!("{}\n", "1".repeat(40))),
        ] {
            std::fs::write(&file, text).unwrap();
            assert!(!approves(), "{what}");
        }
        std::fs::remove_file(&file).unwrap();
        assert!(approves(), "the ref gone again");
        // Diff review round 4: a tag of the ref's whole name is not the ref.
        run(&["tag", origin, &broken]);
        assert_eq!(clone_base(tmp.path(), "main"), None);
        assert!(approves(), "a tag in the ref's place");
        // Such an approval opens nothing: the wait still has no list it can read.
        assert!(hold_unreadable(c, repos, "t").unwrap().is_some());
    }
}
