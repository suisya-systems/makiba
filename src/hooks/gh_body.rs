//! The secretary's Issue and pull request texts (Issue 2012), checked by `makiba hook merge-gate`,
//! the secretary's own `PreToolUse` hook on Bash, after its CI-watch check and its landing rules.
//!
//! `texts` reads the command with the shared word reader (`words::commands_as_written`: wrappers
//! resolved, no variable expanded) and gives, for each `gh issue create`, `gh pr create` (gh's
//! aliases `issue new` and `pr new` too) and `gh pr edit`, its repository, title, body and labels,
//! a body file read from disk. It is the reader a later check of the same texts uses as it is.
//!
//! What the hook reads must be what gh submits, so a checked call stands alone: one simple command
//! whose first word is gh, with no other command, no redirection, and every word read with
//! certainty by merge-gate's own `tokens` (a body-file path written `$TMPDIR/...` or `$HOME/...`
//! aside: `$HOME` is the hook's own, and `$TMPDIR/<name>` is the one file of that name in the
//! folders the command's `$TMPDIR` may be, `tmp_file`, since the hook's own `TMPDIR` is not the
//! command's, Issue 2672). The options that take the title or body from elsewhere (`--editor`,
//! `--web`, `--recover`, `--template`, `--fill...`) are refused. A body file is read only under the
//! launch's own temporary folder or the secretary's folder (`CLAUDE_PROJECT_DIR`), never in the
//! temporary folder all launches share (`in_a_place`), at most 1 MiB of UTF-8.
//!
//! The rules (skills/issue/SKILL.md, skills/pull-request/SKILL.md), each refusal naming its rule:
//!
//! - `gh issue create` (step S-26): a `--body-file` and a title; the headings of one kind in order;
//!   one `- G<n>` line under `Goal clause`; one `Model: opus|sonnet` line, as the belt reads it;
//!   for a followup one `Follow-up of #N` and one `Triage: now|backlog` line; with
//!   `Triage: backlog` a `Taken up when:` line and the label backlog; a dependency line only as the
//!   last line, read by the scan's one parser, its numbers existing on GitHub (`gh api`, through
//!   `$MAKIBA_GH`, fail closed), and no other line starting `Blocked by`, `Depends on`, `Requires`.
//! - `gh pr create`, and `gh pr edit` that sets a body: a line `Closes #N` or `Part of #N`.
//! - every title and body (step S-13): no Hiragana, Katakana or CJK ideograph (the set of
//!   tools/check_language.py), unless the project of `--repo` has an artifact language other than
//!   `en` in the state.db of the secretary's read scope (`secretary_reads::SCOPE_VAR`).
//!
//! - every title, body and comment (step S-28, Issue 2048): no string makibad knows to be private
//!   to the person's machine (`private_strings`, the list read from `<MAKIBA_STATE_DIR>/git-hooks`),
//!   checked first, for `gh issue create`, `gh pr create`, `gh pr edit`, `gh issue comment` and
//!   `gh pr comment`; the refusal names the kind, never the value. A comment must be plain: it
//!   stands alone, takes only the options the hook reads (`COMMENT_OPTIONS`, a bare
//!   `--delete-last`), and has a body the hook reads, unless it deletes. A missing list refuses
//!   every call that gives a title or body, and every comment. With `MAKIBA_STATE_DIR` unset (a
//!   secretary not started by makibad) step S-28 is not checked. When the list was read, no
//!   refusal of this hook shows a known value (`redact_shown`).
//!
//! `texts` gives the three calls of the form rules; `all_texts` gives the comments too.
//!
//! Out of reach: a gh call inside a quoted body (`bash -c "..."`, a quoted `eval`, `python3 -c`),
//! a script on disk, an alias of gh, another client, a process outside the call that rewrites the
//! body file between the hook and gh, and `gh issue edit`, which is not read. Only the exact bytes
//! of a known value are found. A mention (`echo "gh issue create"`) is no gh call and passes.

use super::Refusal;
use super::private_strings::{self, Kind, Known};
use super::words::{self, Word};
use crate::work_discovery::{goals, refs};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The step of the form rules.
const FORM: crate::lines::Id = crate::lines::S_26;
/// The step of the language rule.
const LANGUAGE: crate::lines::Id = crate::lines::S_13;
/// The step of the known private strings (Issue 2048).
const PRIVATE: crate::lines::Id = crate::lines::S_28;

/// The options of `gh issue comment` and `gh pr comment` the hook reads, as their long names:
/// any other option may give the comment text the hook does not see (`--attach`, `--editor`).
const COMMENT_OPTIONS: &[&str] = &[
    "body",
    "body-file",
    "repo",
    "edit-last",
    "create-if-none",
    "delete-last",
    "yes",
];

/// The largest body file read.
const BODY_LIMIT: u64 = 1024 * 1024;
/// The longest one read of GitHub may take, and all of them together.
const READ_CAP: Duration = Duration::from_secs(5);
const READS_CAP: Duration = Duration::from_secs(15);

const ISSUE_SKILL: &str = "skills/issue/SKILL.md";
const PR_SKILL: &str = "skills/pull-request/SKILL.md";

/// The kinds of Issue and their headings, in order (skills/issue/SKILL.md step 2).
const KINDS: &[(&str, &[&str])] = &[
    (
        "decide",
        &[
            "Question",
            "What we know",
            "Options",
            "Definition of done",
            "Goal clause",
        ],
    ),
    ("build", &["Why", "Definition of done", "Goal clause"]),
    ("followup", &["What was seen", "Ask", "Goal clause"]),
];

/// The long options of the read subcommands that take a value; any other is a flag.
const VALUED: &[&str] = &[
    "title",
    "body",
    "body-file",
    "repo",
    "label",
    "assignee",
    "milestone",
    "project",
    "template",
    "recover",
    "base",
    "head",
    "reviewer",
    "add-label",
    "remove-label",
    "add-assignee",
    "remove-assignee",
    "add-reviewer",
    "remove-reviewer",
    "add-project",
    "remove-project",
];

/// The short options, as their long name; those of `VALUED` take a value.
const SHORT: &[(char, &str)] = &[
    ('t', "title"),
    ('b', "body"),
    ('F', "body-file"),
    ('R', "repo"),
    ('l', "label"),
    ('a', "assignee"),
    ('m', "milestone"),
    ('p', "project"),
    ('T', "template"),
    ('B', "base"),
    ('H', "head"),
    ('r', "reviewer"),
    ('e', "editor"),
    ('w', "web"),
    ('d', "draft"),
    ('f', "fill"),
];

/// The options that take the title or body from somewhere the hook does not read.
const OTHER_SOURCES: &[&str] = &[
    "editor",
    "web",
    "recover",
    "template",
    "fill",
    "fill-first",
    "fill-verbose",
];

/// The gh subcommands read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    IssueCreate,
    PrCreate,
    PrEdit,
    IssueComment,
    PrComment,
}

impl Verb {
    /// `gh issue comment` or `gh pr comment`.
    pub fn is_comment(self) -> bool {
        matches!(self, Verb::IssueComment | Verb::PrComment)
    }
}

/// A title or a body as gh will get it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Absent,
    Text(String),
    /// It is given, but the hook cannot know it; why.
    Unreadable(String),
}

impl Field {
    fn given(&self) -> bool {
        !matches!(self, Field::Absent)
    }
}

/// One read gh call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhText {
    pub verb: Verb,
    /// `--repo`, as `owner/name` lowercased.
    pub repo: Option<String>,
    pub title: Field,
    pub body: Field,
    /// Every `--label` value, split at commas.
    pub labels: Vec<String>,
    /// Whether the body comes from `--body-file` (else from `--body`, or none).
    pub body_from_file: bool,
    /// Both `--body` and `--body-file` are given.
    pub both_bodies: bool,
    /// The options given that take the title or body from elsewhere, as their long names.
    pub other_sources: Vec<String>,
    /// Why the call does not stand alone (what the hook reads may not be what gh submits).
    pub not_alone: Option<String>,
    /// The first word of the gh call the shell may pass otherwise than as written (an expansion,
    /// a glob, braces): it may become an option the reader does not see, `--body` included.
    pub hidden: Option<String>,
    /// Every option given, in order: its long name (a short letter the reader does not know as
    /// `-<letter>`), and whether a value was attached to a flag (`--delete-last=false`).
    pub options: Vec<(String, bool)>,
}

/// Where the reader reads a relative path, and what `$TMPDIR`, `$HOME` and the secretary's
/// folder are.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub cwd: Option<PathBuf>,
    pub tmpdir: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub secretary: Option<PathBuf>,
}

impl Env {
    /// The hook's own environment, with the payload's cwd.
    pub fn of(payload: &Value) -> Env {
        let var = |n: &str| {
            std::env::var(n)
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Env {
            cwd: payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
            tmpdir: var("TMPDIR"),
            home: var("HOME"),
            secretary: var("CLAUDE_PROJECT_DIR"),
        }
    }
}

const ALONE: &str = "run the gh call alone in its Bash call and write it plainly (plain words or single quotes, no redirection), with its body file written before, in an earlier call or with the Write tool";

/// The pattern of a command that seems to hold a gh call of the form rules.
const SEEMS: &str = r"(?s)\bgh\b.*\b(issue|pr)\b.*\b(create|new|edit)\b";
/// The pattern of a command that seems to hold any read gh call, comments included.
const SEEMS_ANY: &str = r"(?s)\bgh\b.*\b(issue|pr)\b.*\b(create|new|edit|comment)\b";

/// The read gh calls of `command` that the form rules read (`gh issue create`, `gh pr create`,
/// `gh pr edit`); `Err` with why when the command cannot be read and seems to hold one.
pub fn texts(command: &str, env: &Env) -> Result<Vec<GhText>, String> {
    read_all(command, env, SEEMS)
        .map(|ts| ts.into_iter().filter(|t| !t.verb.is_comment()).collect())
}

/// Every read gh call of `command`, `gh issue comment` and `gh pr comment` included; `Err` with
/// why when the command cannot be read and seems to hold one.
pub fn all_texts(command: &str, env: &Env) -> Result<Vec<GhText>, String> {
    read_all(command, env, SEEMS_ANY)
}

fn read_all(command: &str, env: &Env, seems: &str) -> Result<Vec<GhText>, String> {
    let Ok(commands) = words::commands_as_written(command) else {
        let seems = regex::Regex::new(seems).expect("pattern").is_match(command);
        return match seems {
            true => Err(format!(
                "the command cannot be read as the shell runs it; {ALONE}"
            )),
            false => Ok(Vec::new()),
        };
    };
    let not_alone = alone(command).err();
    Ok(commands
        .iter()
        .filter(|c| words::names(c.program(), "gh"))
        .filter_map(|c| read_gh(&c.words[1..], env, not_alone.clone()))
        .collect())
}

/// `Ok` when `command` is one simple command whose first word is gh, holding no operator or
/// redirection outside quotes, and only words the hook reads as the shell passes them
/// (`plain_word`).
fn alone(command: &str) -> Result<(), String> {
    let simple = words::simple_commands(command).map_err(|_| ALONE.to_string())?;
    let [one] = simple.as_slice() else {
        return Err(format!("the Bash call holds other commands; {ALONE}"));
    };
    match one.first() {
        Some(w) if !words::is_assignment(w) && words::names(&w.value, "gh") => {}
        _ => return Err(format!("the gh call is not the call's first word; {ALONE}")),
    }
    if let Some(c) = unquoted(command, "<>|&;\n`") {
        return Err(format!(
            "the call holds {c:?} outside quotes (a redirection or another command); {ALONE}"
        ));
    }
    if let Some(w) = one.iter().find(|w| !plain_word(&w.raw)) {
        return Err(format!(
            "the word {:?} cannot be read plainly; {ALONE}",
            w.raw
        ));
    }
    Ok(())
}

/// The first character of `set` in `raw` outside quotes and not escaped by a backslash.
fn unquoted(raw: &str, set: &str) -> Option<char> {
    let mut quote: Option<char> = None;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(_), '"') => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => {
                chars.next();
            }
            (None, c) if set.contains(c) => return Some(c),
            _ => {}
        }
    }
    None
}

/// True when the word written `raw` is passed by the shell as the hook reads it: a literal
/// word, or a body-file path of the accepted `$TMPDIR` / `$HOME` / `~` forms.
fn plain_word(raw: &str) -> bool {
    expansion_path(raw).is_some() || literal_word(raw)
}

/// True when the shell passes the word written `raw` as its text: `literal`, and no brace
/// expansion, glob or `~` outside quotes, which `tokens` reads as certain text though the shell
/// changes them (a `~` also after `=` or `:`).
fn literal_word(raw: &str) -> bool {
    literal(raw) && unquoted(raw, "{}*?[~").is_none()
}

/// A path written `$TMPDIR/<rest>`, `${TMPDIR}/<rest>`, their double-quoted forms, the same with
/// HOME, or `~/<rest>`, `<rest>` holding no quote, `$`, backquote, backslash, glob, `<`, `>` or
/// blank: the variable's name and the rest.
fn expansion_path(raw: &str) -> Option<(&'static str, String)> {
    let re = regex::Regex::new(
        r#"^(?:\$(TMPDIR|HOME)|\$\{(TMPDIR|HOME)\}|"\$(TMPDIR|HOME)|"\$\{(TMPDIR|HOME)\}|(~))/([^"'$`\\<>*?\[\]{}\s]*)("?)$"#,
    )
    .expect("pattern");
    let c = re.captures(raw)?;
    if raw.starts_with('"') != (&c[7] == "\"") {
        return None;
    }
    let name = match (1..=4).find_map(|i| c.get(i)).map(|m| m.as_str()) {
        Some("TMPDIR") => "TMPDIR",
        _ => "HOME",
    };
    Some((name, c[6].to_string()))
}

/// The words after `gh`: the read call, or `None` for any other gh command.
fn read_gh(args: &[Word], env: &Env, not_alone: Option<String>) -> Option<GhText> {
    let mut opts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut raws: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    let mut ended = false;
    // The words given as a body-file value: the only words where an expansion is read.
    let mut body_file_words: Vec<usize> = Vec::new();
    let mut options: Vec<(String, bool)> = Vec::new();
    while i < args.len() {
        let w = &args[i];
        let v = w.value.as_str();
        i += 1;
        if ended || !v.starts_with('-') || v == "-" {
            positional.push(v.to_lowercase());
            continue;
        }
        if v == "--" {
            ended = true;
            continue;
        }
        let (name, attached) = if let Some(long) = v.strip_prefix("--") {
            match long.split_once('=') {
                Some((n, a)) => (n.to_string(), Some(a.to_string())),
                None => (long.to_string(), None),
            }
        } else {
            // A cluster of short options, read as gh reads it: flags until the first option that
            // takes a value, whose value is the rest of the word (one `=` after the letter is a
            // separator: `-F=b.md` is `-F b.md`), else the next word (`-db BAD`, `-dbBAD`).
            let chars: Vec<char> = v[1..].chars().collect();
            let mut valued = None;
            for (k, f) in chars.iter().enumerate() {
                let Some((_, long)) = SHORT.iter().find(|(s, _)| s == f) else {
                    options.push((format!("-{f}"), false));
                    break;
                };
                if VALUED.contains(long) {
                    let rest: String = chars[k + 1..].iter().collect();
                    // As pflag: `=` is a separator only when a value follows it (`-B=` is the
                    // value `=`).
                    let rest = match rest.strip_prefix('=') {
                        Some(r) if !r.is_empty() => r.to_string(),
                        _ => rest,
                    };
                    valued = Some((long.to_string(), (!rest.is_empty()).then_some(rest)));
                    break;
                }
                options.push((long.to_string(), false));
                opts.entry(long.to_string()).or_default();
            }
            match valued {
                Some(v) => v,
                None => continue,
            }
        };
        let valued = VALUED.contains(&name.as_str());
        options.push((name.clone(), !valued && attached.is_some()));
        if valued {
            let (value, raw) = match attached {
                Some(a) => (a, w.raw.clone()),
                None => match args.get(i) {
                    Some(n) => {
                        if name == "body-file" {
                            body_file_words.push(i);
                        }
                        i += 1;
                        (n.value.clone(), n.raw.clone())
                    }
                    None => (String::new(), String::new()),
                },
            };
            opts.entry(name.clone()).or_default().push(value);
            raws.entry(name).or_default().push(raw);
        } else {
            opts.entry(name).or_default();
        }
    }
    let group = positional.first()?;
    let sub = positional.get(1)?;
    let verb = match (group.as_str(), sub.as_str()) {
        ("issue", "create" | "new") => Verb::IssueCreate,
        ("pr", "create" | "new") => Verb::PrCreate,
        ("pr", "edit") => Verb::PrEdit,
        ("issue", "comment") => Verb::IssueComment,
        ("pr", "comment") => Verb::PrComment,
        _ => return None,
    };
    let one = |name: &str| -> Option<Result<String, String>> {
        let vs = opts.get(name)?;
        Some(match vs.as_slice() {
            [v] => Ok(v.clone()),
            _ => Err(format!("--{name} is given more than once")),
        })
    };
    let raw_of = |name: &str| raws.get(name).and_then(|r| r.first()).cloned();
    // A pull request named by its URL is edited in the URL's repository, whatever --repo says.
    let url_repo = positional.get(2).and_then(|p| {
        let re = regex::Regex::new(r"^https?://[^/]+/([^/]+/[^/]+)/pull/").expect("pattern");
        re.captures(p).map(|c| c[1].to_string())
    });
    let repo = url_repo.or_else(|| {
        one("repo").and_then(Result::ok).map(|r| {
            let parts: Vec<&str> = r.trim_end_matches('/').split('/').collect();
            parts[parts.len().saturating_sub(2)..]
                .join("/")
                .to_lowercase()
        })
    });
    let title = match one("title") {
        None => Field::Absent,
        Some(Err(e)) => Field::Unreadable(e),
        Some(Ok(t)) => plain_text(&t, raw_of("title").as_deref().unwrap_or_default(), "title"),
    };
    let both_bodies = opts.contains_key("body") && opts.contains_key("body-file");
    let (body, body_from_file) = match (one("body-file"), one("body")) {
        (Some(Err(e)), _) | (None, Some(Err(e))) => {
            (Field::Unreadable(e), opts.contains_key("body-file"))
        }
        (Some(Ok(path)), _) => (
            body_file(
                &path,
                raw_of("body-file").as_deref().unwrap_or_default(),
                env,
            ),
            true,
        ),
        (None, Some(Ok(b))) => (
            plain_text(&b, raw_of("body").as_deref().unwrap_or_default(), "body"),
            false,
        ),
        (None, None) => (Field::Absent, false),
    };
    // gh reads each value as one CSV record (pflag's string slice): a value without `"` is split
    // at commas, untrimmed. A value holding `"` is CSV-quoted text the reader does not parse, so
    // none of its labels count.
    let labels = opts
        .get("label")
        .map(|ls| {
            ls.iter()
                .filter(|l| !l.contains('"'))
                .flat_map(|l| l.split(','))
                .map(str::to_string)
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let other_sources = OTHER_SOURCES
        .iter()
        .filter(|o| opts.contains_key(**o))
        .map(|o| o.to_string())
        .collect();
    Some(GhText {
        verb,
        repo,
        title,
        body,
        labels,
        body_from_file,
        both_bodies,
        other_sources,
        not_alone,
        // A `$TMPDIR`, `$HOME` or `~` path is read only as a body-file value, where `body_file`
        // checks what it expands to; in any other word it is an expansion the hook does not read.
        hidden: args
            .iter()
            .enumerate()
            .find(|(k, w)| {
                !(literal_word(&w.raw)
                    || body_file_words.contains(k) && expansion_path(&w.raw).is_some())
            })
            .map(|(_, w)| w.raw.clone()),
        options,
    })
}

/// True when `raw` holds a glob character outside quotes.
fn unquoted_glob(raw: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, '\\') => {
                chars.next();
            }
            (None, '*' | '?' | '[') => return true,
            _ => {}
        }
    }
    false
}

/// True when the word written `raw` is one word `tokens` reads with certainty: plain characters,
/// single quotes, or double quotes without `$`, backquote, backslash or `!`; so its value is
/// what the shell passes, a `$` or backquote inside single quotes included.
fn literal(raw: &str) -> bool {
    match super::merge_gate::tokens(raw).as_slice() {
        [t] => t.certain && t.redir.is_none(),
        _ => false,
    }
}

/// A title or inline body word: its text, or why it cannot be known.
fn plain_text(value: &str, raw: &str, what: &str) -> Field {
    if literal(raw) {
        return Field::Text(value.to_string());
    }
    if value.contains(['$', '`']) || unquoted_glob(raw) {
        return Field::Unreadable(format!(
            "the {what} {value:?} holds an expansion the hook cannot know"
        ));
    }
    Field::Text(value.to_string())
}

/// Why a body file that no folder holds is not read.
const NOT_THERE: &str =
    "cannot be read: it is not there; write it first, in an earlier call or with the Write tool";
/// Why a body file in the shared temporary folder is not read.
const IN_SHARED: &str = "is in the shared temporary folder, which every launch of this user may use; write the body in this launch's own temporary folder and give its full path";

/// `dir` with its links resolved, or as it is when it is not there.
fn resolved(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The one file `$TMPDIR/<rest>` of a command is, `tmp` being the folders its `$TMPDIR` may be
/// (Issue 2672); else why it is not known. Whatever may be there counts as there (a dangling link,
/// a folder that cannot be read), so that a doubt refuses.
pub fn tmp_file(tmp: &super::CommandTmp, rest: &str) -> Result<PathBuf, String> {
    // Joined as text, as the shell joins them.
    let in_dir = |d: &Path| PathBuf::from(format!("{}/{rest}", d.display()));
    let there = |p: &Path| match std::fs::symlink_metadata(p) {
        Ok(_) => true,
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    };
    let shared = resolved(&tmp.shared);
    let mut own = tmp
        .own
        .iter()
        .filter(|d| resolved(d) != shared)
        .map(|d| in_dir(d))
        .filter(|p| there(p));
    match (own.next(), own.next(), there(&in_dir(&tmp.shared))) {
        (Some(p), None, false) => Ok(p),
        (None, _, false) => Err(NOT_THERE.into()),
        (None, _, true) => Err(IN_SHARED.into()),
        _ => Err(
            "is in more than one of the folders a command's $TMPDIR may be, so the hook cannot tell which file the command reads; write the file's full path"
                .into(),
        ),
    }
}

/// `Ok` when the body file `real` (links resolved) lies in the launch's own temporary folder or in
/// the secretary's folder, and not in the shared temporary folder, unless that place itself lies
/// inside the shared one.
pub fn in_a_place(
    real: &Path,
    tmp: Option<&super::CommandTmp>,
    secretary: Option<&Path>,
) -> Result<(), String> {
    let places: Vec<PathBuf> = tmp
        .and_then(|t| t.own.last())
        .map(PathBuf::as_path)
        .into_iter()
        .chain(secretary)
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .filter(|p| real.starts_with(p))
        .collect();
    if places.is_empty() {
        return Err(
            "is outside $TMPDIR and the secretary's folder; write the body to a file under $TMPDIR"
                .into(),
        );
    }
    let shared = tmp.map(|t| resolved(&t.shared));
    match shared.filter(|s| real.starts_with(s)) {
        Some(s) if !places.iter().any(|p| p.starts_with(&s) && *p != s) => Err(IN_SHARED.into()),
        _ => Ok(()),
    }
}

/// The body read from the file `value` names (as written: `raw`).
fn body_file(value: &str, raw: &str, env: &Env) -> Field {
    let bad = |why: String| Field::Unreadable(format!("the body file {value:?} {why}"));
    if value == "-" {
        return bad(
            "is standard input, which the hook cannot read; write the body to a file under $TMPDIR"
                .into(),
        );
    }
    if unquoted_glob(raw) {
        return bad("holds a glob; write its path plainly".into());
    }
    // A variable or `~` that the shell expands, read from the word as written (an escaped or
    // single-quoted `$` is text, not a variable). The expansion and the rest are joined as the
    // shell joins them, as text: `$TMPDIR//etc/x` is `<tmpdir>//etc/x`, not `/etc/x`.
    let tmp = env.tmpdir.as_deref().map(super::command_tmp);
    let path = if let Some((name, rest)) = expansion_path(raw) {
        let base = match name {
            "TMPDIR" => env.tmpdir.clone(),
            _ => env.home.clone(),
        };
        match base {
            // Unquoted, the variable's value is split at blanks and globbed by the shell (a
            // `~` expansion is not).
            Some(b)
                if raw.starts_with('$')
                    && b.to_string_lossy()
                        .contains([' ', '\t', '\n', '*', '?', '[']) =>
            {
                return bad(format!(
                    "names ${name} unquoted, whose value the shell would split or glob; write it as \"${name}/<name>\""
                ));
            }
            Some(b) => match &tmp {
                Some(t) if name == "TMPDIR" => match tmp_file(t, &rest) {
                    Ok(p) => p,
                    Err(why) => return bad(why),
                },
                _ => PathBuf::from(format!("{}/{rest}", b.display())),
            },
            None => {
                return bad(format!(
                    "names ${name}, which the hook's environment does not set"
                ));
            }
        }
    } else if !literal(raw) {
        return bad(
            "cannot be read plainly (an expansion, an escape or a glob); write its path plainly or as $TMPDIR/<name>"
                .into(),
        );
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        match &env.cwd {
            Some(c) => c.join(value),
            None => return bad("is relative, and the call's folder is not known".into()),
        }
    };
    let Ok(real) = std::fs::canonicalize(&path) else {
        return bad(NOT_THERE.into());
    };
    if let Err(why) = in_a_place(&real, tmp.as_ref(), env.secretary.as_deref()) {
        return bad(why);
    }
    match std::fs::metadata(&real) {
        Ok(m) if m.is_file() && m.len() <= BODY_LIMIT => {}
        Ok(m) if m.is_file() => return bad(format!("is larger than {BODY_LIMIT} bytes")),
        _ => return bad("is not a regular file".into()),
    }
    match std::fs::read(&real).map(String::from_utf8) {
        Ok(Ok(text)) => Field::Text(text),
        Ok(Err(_)) => bad("is not UTF-8".into()),
        Err(e) => bad(format!("cannot be read: {e}")),
    }
}

/// makibad's hooks folder, where the list of known private strings is read: `git-hooks` in the
/// state folder the secretary's launch named (`MAKIBA_STATE_DIR`, absolute), or `None`.
pub fn hooks_dir() -> Option<PathBuf> {
    std::env::var_os("MAKIBA_STATE_DIR")
        .map(PathBuf::from)
        .filter(|s| s.is_absolute())
        .map(|s| s.join("git-hooks"))
}

/// The hook's check: every read gh call keeps its rules.
pub fn check(payload: &Value) -> Result<(), Refusal> {
    let command = super::command(payload);
    let read = all_texts(&command, &Env::of(payload));
    // Step S-28 is checked when the secretary's launch named makibad's state folder; the list is
    // read only for a call that gives a title or body, or is a comment, or cannot be read.
    let hooks = hooks_dir();
    let needs = match &read {
        Err(_) => true,
        Ok(ts) => ts
            .iter()
            .any(|t| t.verb.is_comment() || t.title.given() || t.body.given()),
    };
    let list: Option<Result<Vec<Known>, String>> = match (&hooks, needs) {
        (Some(dir), true) => Some(private_strings::read(dir)),
        _ => None,
    };
    let known: &[Known] = match &list {
        Some(Ok(l)) => l,
        _ => &[],
    };
    let refuse = |line, key: &str, why: String| {
        Err(Refusal {
            line,
            matched: redact_shown(command.trim(), known),
            reason: redact_shown(&why, known),
            key: Some(redact_shown(key, known)),
        })
    };
    let texts = match read {
        Ok(t) => t,
        Err(why) => {
            let form = regex::Regex::new(SEEMS)
                .expect("pattern")
                .is_match(&command);
            return match (form, &list) {
                (true, _) => refuse(FORM, "gh", why),
                (false, Some(_)) => refuse(PRIVATE, "gh", why),
                (false, None) => Ok(()),
            };
        }
    };
    if let Some(Err(e)) = &list {
        return refuse(
            PRIVATE,
            "gh",
            format!(
                "the list of strings known to be private to the person's machine cannot be read ({e}); makibad writes it at its start, so an Issue, a pull request or a comment waits until makibad has started again"
            ),
        );
    }
    for t in &texts {
        if list.is_some()
            && let Err((line, key, why)) = no_known_string(t, known)
        {
            return refuse(line, &key, why);
        }
        if !t.verb.is_comment()
            && let Err((line, key, why)) = check_text(t)
        {
            return refuse(line, &key, why);
        }
        if list.is_some()
            && t.verb.is_comment()
            && let Err((line, key, why)) = plain_comment(t)
        {
            return refuse(line, &key, why);
        }
    }
    Ok(())
}

/// `text` with each form a refusal may show a known value in replaced by `<` and its kind's
/// words and `>`, longest first: the value as written, as Rust's `{:?}` escapes it once and
/// twice, as a double-quoted shell word writes it, and that form escaped by `{:?}`. A
/// repository's name is replaced in any letter case (Issue 2089) and, unlike where a text is
/// judged, part of a longer word or not: in a command or an escaped text a letter may stand
/// before a name that stands alone (`-bOwner/Name`, `\nOwner/Name`).
pub fn redact_shown(text: &str, list: &[Known]) -> String {
    let esc = |s: &str| s.escape_debug().to_string();
    let shell = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`")
    };
    // Each form once for each way it is matched: (the form, its marker, in any letter case).
    let mut forms: Vec<(String, String, bool)> = Vec::new();
    for k in list {
        let marker = format!("<{}>", k.kind.words());
        let any_case = k.kind == Kind::PrivateRepo;
        for f in [
            k.value.clone(),
            esc(&k.value),
            esc(&esc(&k.value)),
            shell(&k.value),
            esc(&shell(&k.value)),
        ] {
            if !f.is_empty() && !forms.iter().any(|(g, _, a)| *g == f && *a == any_case) {
                forms.push((f, marker.clone(), any_case));
            }
        }
    }
    forms.sort_by_key(|(f, _, _)| std::cmp::Reverse(f.len()));
    let mut out = text.to_string();
    for (f, marker, any_case) in forms {
        out = if any_case {
            private_strings::replace_any_case(&out, &f, &marker)
        } else {
            out.replace(&f, &marker)
        };
    }
    out
}

/// Step S-28: no title or body of `t` the hook reads holds a known value.
fn no_known_string(t: &GhText, list: &[Known]) -> Result<(), Broken> {
    for (what, key, field) in [("title", "--title", &t.title), ("body", "--body", &t.body)] {
        let Field::Text(text) = field else { continue };
        if let Some((kind, n)) = private_strings::first(text.as_bytes(), list) {
            return Err((
                PRIVATE,
                key.to_string(),
                format!(
                    "the {what} holds {} on line {n}, a string makibad knows to be private to the person's machine; take it out (write <home>, example.com or a stand-in) and run the call again",
                    kind.words()
                ),
            ));
        }
    }
    Ok(())
}

/// Step S-28 for `gh issue comment` and `gh pr comment`: the comment gh posts is the one the hook
/// read.
fn plain_comment(t: &GhText) -> Result<(), Broken> {
    let not_plain = |key: &str, why: String| {
        Err((
            PRIVATE,
            key.to_string(),
            format!("the comment is not plain: {why}"),
        ))
    };
    if let Some(w) = &t.hidden {
        return not_plain(
            "gh",
            format!("the word {w:?} may expand to options the hook does not see; {ALONE}"),
        );
    }
    if let Some(why) = &t.not_alone {
        return not_plain("gh", why.clone());
    }
    let shown = |o: &str| match o.starts_with('-') {
        true => o.to_string(),
        false => format!("--{o}"),
    };
    if let Some((o, _)) = t
        .options
        .iter()
        .find(|(o, _)| !COMMENT_OPTIONS.contains(&o.as_str()))
    {
        let o = shown(o);
        return not_plain(
            &o,
            format!(
                "{o} is not an option the hook reads for a comment, so the comment may get text the hook does not see; give the body with --body or --body-file alone"
            ),
        );
    }
    if let Some((o, _)) = t.options.iter().find(|(_, valued)| *valued) {
        let o = shown(o);
        return not_plain(
            &o,
            format!(
                "{o} is given a value ({o}=...), which the hook does not read; write {o} alone"
            ),
        );
    }
    if t.both_bodies {
        return not_plain(
            "--body",
            "--body and --body-file are both given; give the body once".into(),
        );
    }
    // An empty or blank body is no body: gh may ask for the text (diff review round 1).
    match &t.body {
        Field::Text(b) if !b.trim().is_empty() => Ok(()),
        Field::Unreadable(why) => not_plain("--body-file", why.clone()),
        _ if t.options.iter().any(|(o, _)| o == "delete-last") => Ok(()),
        _ => not_plain(
            "gh",
            "it has no body, so gh would ask for its text, which the hook cannot read; give it with --body or --body-file".into(),
        ),
    }
}

/// A broken rule: its step, what in the text breaks it, and why.
pub(crate) type Broken = (crate::lines::Id, String, String);

fn form(key: &str, why: impl Into<String>) -> Broken {
    (FORM, key.to_string(), why.into())
}

/// The first rule `t` breaks.
fn check_text(t: &GhText) -> Result<(), Broken> {
    if let Some(w) = &t.hidden {
        return Err(form(
            "gh",
            format!("the word {w:?} may expand to options the hook does not see; {ALONE}"),
        ));
    }
    if t.verb == Verb::PrEdit && !t.title.given() && !t.body.given() {
        return Ok(());
    }
    if let Some(why) = &t.not_alone {
        return Err(form("gh", why.clone()));
    }
    if let Some(o) = t.other_sources.first() {
        return Err(form(
            &format!("--{o}"),
            format!(
                "--{o} takes the title or body from somewhere the hook does not read; give them with --title and --body-file"
            ),
        ));
    }
    if t.both_bodies {
        return Err(form(
            "--body",
            "--body and --body-file are both given; give the body once, with --body-file",
        ));
    }
    match t.verb {
        Verb::IssueCreate => issue_rules(t)?,
        Verb::PrCreate | Verb::PrEdit => pr_rules(t)?,
        Verb::IssueComment | Verb::PrComment => {}
    }
    language(t)?;
    if let (Verb::IssueCreate, Field::Text(body)) = (t.verb, &t.body) {
        let gh = crate::daemon::gh::program();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        dependencies_exist(
            body,
            t.repo.as_deref(),
            "the hook",
            READS_CAP,
            |path, left| {
                let args = ["api", path, "--jq", ".number"];
                crate::daemon::gh::run_gh_for(&gh, &args, &cancel, left).map(|_| ())
            },
        )?;
    }
    Ok(())
}

/// The trimmed lines of `body` that start with `prefix` (lowercase) in any case, with what
/// follows the prefix.
fn lines_starting<'a>(body: &'a str, prefix: &str) -> Vec<&'a str> {
    body.lines()
        .map(str::trim)
        .filter(|l| {
            l.get(..prefix.len())
                .is_some_and(|h| h.eq_ignore_ascii_case(prefix))
        })
        .map(|l| l[prefix.len()..].trim())
        .collect()
}

/// The headings of `body` at its shallowest heading level, outside fenced code blocks.
fn top_headings(body: &str) -> Vec<String> {
    let heading = regex::Regex::new(r"^(#{1,6})\s+(.*?)\s*$").expect("pattern");
    let mut fence: Option<&str> = None;
    let mut found: Vec<(usize, String)> = Vec::new();
    for line in refs::splitlines(body) {
        let trimmed = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
        match (fence, mark) {
            (None, Some(m)) => {
                fence = Some(m);
                continue;
            }
            (Some(f), Some(m)) if f == m => {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            _ => {}
        }
        if let Some(c) = heading.captures(line) {
            found.push((c[1].len(), c[2].to_string()));
        }
    }
    let Some(top) = found.iter().map(|(l, _)| *l).min() else {
        return Vec::new();
    };
    found
        .into_iter()
        .filter(|(l, _)| *l == top)
        .map(|(_, h)| h)
        .collect()
}

/// The kind whose headings `body` holds, in order.
fn kind(body: &str) -> Result<&'static str, Broken> {
    let headings: Vec<String> = top_headings(body)
        .into_iter()
        .map(|h| match h.as_str() {
            "What we know (with sources)" => "What we know".to_string(),
            _ => h,
        })
        .collect();
    KINDS
        .iter()
        .find(|(_, hs)| headings.iter().map(String::as_str).eq(hs.iter().copied()))
        .map(|(k, _)| *k)
        .ok_or_else(|| {
            let lists: Vec<String> = KINDS
                .iter()
                .map(|(k, hs)| format!("{k}: {}", hs.join(", ")))
                .collect();
            form(
                "##",
                format!(
                    "the Issue's headings are [{}]; an Issue's top headings are those of one kind, in order and written exactly so ({}; {ISSUE_SKILL} step 2)",
                    headings.join(", "),
                    lists.join("; ")
                ),
            )
        })
}

fn issue_rules(t: &GhText) -> Result<(), Broken> {
    let body = match (&t.body, t.body_from_file) {
        (Field::Text(b), true) => b,
        (Field::Unreadable(why), true) => return Err(form("--body-file", why.clone())),
        _ => {
            return Err(form(
                "--body-file",
                format!(
                    "write the body to a file under $TMPDIR and pass it with --body-file ({ISSUE_SKILL} step 4)"
                ),
            ));
        }
    };
    match &t.title {
        Field::Text(_) => {}
        Field::Unreadable(why) => return Err(form("--title", why.clone())),
        Field::Absent => {
            return Err(form("--title", "an Issue is created with --title"));
        }
    }
    issue_body_rules(body, &t.labels, t.repo.as_deref())
}

/// Step S-26 for an Issue's body as plain text, with its labels and its repository: what the hook
/// asks of a gh line and the door's verb `issue` of its own arguments (Issue 2723).
pub(crate) fn issue_body_rules(
    body: &str,
    labels: &[String],
    repo: Option<&str>,
) -> Result<(), Broken> {
    let kind = kind(body)?;
    let clauses = goals::clause_lines(body);
    if clauses.len() != 1 || goals::named_clause(body).is_none() {
        return Err(form(
            "Goal clause",
            format!(
                "the Goal clause section holds {} list lines `- G<n> <heading>`; it holds exactly one, or the scan leaves the Issue out ({ISSUE_SKILL} step 2)",
                clauses.len()
            ),
        ));
    }
    let models = lines_starting(body, "model:");
    if models.len() != 1 || crate::daemon::belt::issue_model(body).is_none() {
        return Err(form(
            "Model:",
            format!(
                "the body holds {} `Model:` lines ({}); it holds exactly one line `Model: opus` or `Model: sonnet` ({ISSUE_SKILL} step 2)",
                models.len(),
                models.join(" | ")
            ),
        ));
    }
    let triage: Vec<String> = lines_starting(body, "triage:")
        .iter()
        .map(|rest| {
            rest.split(|c: char| c == ',' || c.is_whitespace())
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
        })
        .collect();
    if kind == "followup" {
        let follows = lines_starting(body, "follow-up of");
        let named =
            crate::daemon::belt::local_refs_on_lines(body, "follow-up of", repo.unwrap_or(""));
        if follows.len() != 1 || named.len() != 1 {
            return Err(form(
                "Follow-up of",
                format!(
                    "a followup holds exactly one line `Follow-up of #N`, naming one Issue of the repository ({ISSUE_SKILL} step 2)"
                ),
            ));
        }
        if triage.len() != 1 || !matches!(triage[0].as_str(), "now" | "backlog") {
            return Err(form(
                "Triage:",
                format!(
                    "a followup holds exactly one line `Triage: now` or `Triage: backlog` ({ISSUE_SKILL} step 2)"
                ),
            ));
        }
    }
    if triage.iter().any(|w| w == "backlog") {
        if !lines_starting(body, "taken up when:")
            .iter()
            .any(|r| !r.is_empty())
        {
            return Err(form(
                "Taken up when:",
                format!(
                    "an Issue triaged backlog holds a line `Taken up when: <a condition that can be checked>` ({ISSUE_SKILL} step 2)"
                ),
            ));
        }
        if !labels.iter().any(|l| l.eq_ignore_ascii_case("backlog")) {
            return Err(form(
                "--label backlog",
                format!(
                    "an Issue triaged backlog is created with --label backlog ({ISSUE_SKILL} step 4)"
                ),
            ));
        }
    }
    let deps = refs::dependency_lines(body);
    if let Some(line) = &deps.unreadable {
        return Err(form(
            "Depends on",
            format!(
                "the dependency line {line:?} is not written as `Depends on #N #M` alone on the last line ({ISSUE_SKILL} step 3)"
            ),
        ));
    }
    let lines: Vec<&str> = refs::splitlines(body)
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let last = lines.len().saturating_sub(1);
    if let Some(l) = lines
        .iter()
        .take(last)
        .find(|l| refs::starts_dependency_line(l))
    {
        let shown: String = l.trim().chars().take(120).collect();
        return Err(form(
            "Depends on",
            format!(
                "the line {shown:?} starts like a dependency line; a dependency line stands only as the last line of the body, and no other line starts with Blocked by, Depends on or Requires ({ISSUE_SKILL} step 3)"
            ),
        ));
    }
    if (!deps.home.is_empty() || !deps.cross.is_empty()) && repo.is_none() {
        return Err(form(
            "--repo",
            format!(
                "an Issue with a dependency line is created with --repo <owner>/<name>, so that its numbers can be read ({ISSUE_SKILL} steps 1 and 3)"
            ),
        ));
    }
    Ok(())
}

/// Whether `body` holds a line `Closes #N` or `Part of #N`.
fn close_line(body: &str) -> bool {
    let re = regex::Regex::new(r"^(Closes|Part of) #[0-9]+([\s.,:]|$)").expect("pattern");
    body.lines().any(|l| re.is_match(l.trim()))
}

/// Step S-26 for a pull request's body as plain text: what the hook asks of a gh line and the
/// door's verb `pull` of its own arguments (Issue 2733).
pub(crate) fn pull_body_rules(body: &str) -> Result<(), Broken> {
    if close_line(body) {
        return Ok(());
    }
    Err(form(
        "Closes #N",
        format!(
            "a pull request's body holds a line of its own `Closes #N`, or `Part of #N` with what is left ({PR_SKILL})"
        ),
    ))
}

fn pr_rules(t: &GhText) -> Result<(), Broken> {
    match &t.body {
        Field::Text(b) => pull_body_rules(b)?,
        Field::Unreadable(why) => return Err(form("--body-file", why.clone())),
        Field::Absent if t.verb == Verb::PrCreate => pull_body_rules("")?,
        Field::Absent => {}
    }
    match &t.title {
        Field::Unreadable(why) => Err(form("--title", why.clone())),
        Field::Absent if t.verb == Verb::PrCreate => {
            Err(form("--title", "a pull request is created with --title"))
        }
        _ => Ok(()),
    }
}

/// The first Hiragana, Katakana or CJK ideograph of `text`, with its line number.
fn first_cjk(text: &str) -> Option<(usize, char)> {
    text.lines().enumerate().find_map(|(n, l)| {
        l.chars()
            .find(|c| matches!(*c, '\u{3040}'..='\u{309f}' | '\u{30a0}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
            .map(|c| (n + 1, c))
    })
}

/// The artifact language of the project whose origin is `repo`, from the state.db of the
/// secretary's read scope; `en` when any of it cannot be read.
fn artifact_language(repo: Option<&str>) -> String {
    let en = || "en".to_string();
    let Some(repo) = repo else { return en() };
    let Some(scope) = std::env::var(super::secretary_reads::SCOPE_VAR)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .as_ref()
        .and_then(super::secretary_reads::Scope::from_json)
    else {
        return en();
    };
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &scope.state_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return en();
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let projects: Vec<(String, Option<String>)> = conn
        .prepare("SELECT slug, origin_url FROM projects")
        .and_then(|mut s| {
            s.query_map([], |r| r.try_into())?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    projects
        .iter()
        .find(|(_, url)| {
            url.as_deref()
                .and_then(crate::daemon::owner_repo_from_url)
                .as_deref()
                == Some(repo)
        })
        .and_then(|(slug, _)| {
            crate::daemon::language::get(&conn, slug, "artifact_language")
                .ok()
                .flatten()
        })
        .unwrap_or_else(en)
}

fn language(t: &GhText) -> Result<(), Broken> {
    let fields: Vec<(&str, &str)> = [("title", &t.title), ("body", &t.body)]
        .into_iter()
        .filter_map(|(what, f)| match f {
            Field::Text(s) => Some((what, s.as_str())),
            _ => None,
        })
        .collect();
    english(&fields, || artifact_language(t.repo.as_deref()))
}

/// Step S-13 for plain texts, each with what it is called: English, unless the project's artifact
/// language, asked only when one is not, is another.
pub(crate) fn english(
    fields: &[(&str, &str)],
    artifact_language: impl FnOnce() -> String,
) -> Result<(), Broken> {
    let found = fields
        .iter()
        .find_map(|(what, s)| first_cjk(s).map(|(n, c)| (*what, n, c)));
    let Some((what, n, c)) = found else {
        return Ok(());
    };
    if artifact_language() != "en" {
        return Ok(());
    }
    Err((
        LANGUAGE,
        c.to_string(),
        format!(
            "the {what} holds {c:?} (U+{:04X}) on line {n}, which is not English: the project's artifact language is en; write the {what} in it",
            c as u32
        ),
    ))
}

/// Each number of the body's dependency line exists on GitHub. `read` asks for one path of the REST
/// API within a time, `cap` is the time of all the reads, and `who` is what a refusal calls the
/// reader.
pub(crate) fn dependencies_exist(
    body: &str,
    repo: Option<&str>,
    who: &str,
    cap: Duration,
    mut read: impl FnMut(&str, Duration) -> Result<(), crate::daemon::gh::GhError>,
) -> Result<(), Broken> {
    let deps = refs::dependency_lines(body);
    let mut wanted: Vec<(String, i64)> = Vec::new();
    if let Some(r) = repo {
        wanted.extend(deps.home.iter().map(|n| (r.to_string(), *n)));
    }
    wanted.extend(deps.cross.iter().map(|(r, n)| (r.to_lowercase(), *n)));
    let started = Instant::now();
    for (r, n) in wanted {
        let shown = format!("{r}#{n}");
        let left = cap.saturating_sub(started.elapsed()).min(READ_CAP);
        let unread = |why: &str| {
            form(
                "Depends on",
                format!(
                    "{who} cannot read whether {shown} exists ({why}); a dependency number must be read before the Issue is created ({ISSUE_SKILL} step 3)"
                ),
            )
        };
        if left.is_zero() {
            return Err(unread("the reads took too long"));
        }
        let path = format!("repos/{r}/issues/{n}");
        match read(&path, left) {
            Ok(_) => {}
            Err(crate::daemon::gh::GhError::Failed(f))
                if f.stderr.contains("HTTP 404") || f.message.contains("HTTP 404") =>
            {
                return Err(form(
                    "Depends on",
                    format!(
                        "the dependency {shown} does not exist; a dependency that does not exist is a mistake to fix, not to drop ({ISSUE_SKILL} step 3)"
                    ),
                ));
            }
            Err(crate::daemon::gh::GhError::Failed(f)) => {
                let first = f
                    .stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(&f.message)
                    .to_string();
                return Err(unread(&first));
            }
            Err(crate::daemon::gh::GhError::Missing) => return Err(unread("gh is not there")),
            Err(crate::daemon::gh::GhError::Cancelled) => return Err(unread("cancelled")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_read_in_every_form() {
        let env = Env::default();
        let read = |c: &str| texts(c, &env).unwrap().pop().unwrap();
        let t = read("gh pr edit 7 -bmissing -R O/R --label=x,y -l z");
        assert_eq!(t.verb, Verb::PrEdit);
        assert_eq!(t.body, Field::Text("missing".into()));
        assert_eq!(t.repo.as_deref(), Some("o/r"));
        assert_eq!(t.labels, ["x", "y", "z"]);
        // Diff review round 5: gh reads a label value as CSV, so a quoted comma is one label
        // and a padded name keeps its blank.
        let t = read("gh issue create --label '\"foo,backlog,bar\"' --label 'x, backlog'");
        assert_eq!(t.labels, ["x", " backlog"]);
        let t = read("gh pr new --title=T --editor");
        assert_eq!(t.verb, Verb::PrCreate);
        assert_eq!(t.title, Field::Text("T".into()));
        assert_eq!(t.other_sources, ["editor"]);
        assert!(
            texts("gh issue comment 5 --body x", &env)
                .unwrap()
                .is_empty()
        );
        assert!(texts("echo gh issue create", &env).unwrap().is_empty());
    }

    #[test]
    fn a_call_with_another_command_or_a_redirection_does_not_stand_alone() {
        assert!(alone("gh pr edit 7 --body-file \"$TMPDIR/b.md\"").is_ok());
        for c in [
            "cd x && gh pr edit 7 --body-file b.md",
            "gh pr edit 7 --body-file b.md > b.md",
            "gh pr edit 7 --body-file b.md>b.md",
            "env -C x gh pr edit 7 --body-file b.md",
            "gh pr edit 7 --body-file $X",
        ] {
            assert!(alone(c).is_err(), "{c}");
        }
    }

    /// Diff review round 1 of Issue 2012: the body file and the title the hook reads are those gh
    /// gets, for an escaped `$`, a `$TMPDIR` path whose rest is absolute, `-F=<file>`, and a
    /// literal `$` inside single quotes.
    #[test]
    fn the_text_read_is_the_text_gh_gets() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        std::fs::write(dir.join("b.md"), "valid").unwrap();
        std::fs::write(dir.join("=b.md"), "other").unwrap();
        let env = Env {
            cwd: Some(dir.clone()),
            tmpdir: Some(dir.clone()),
            home: None,
            secretary: Some(dir.clone()),
        };
        let body = |c: &str| texts(c, &env).unwrap().pop().unwrap().body;
        let title = |c: &str| texts(c, &env).unwrap().pop().unwrap().title;
        assert_eq!(body("gh pr edit 7 -F=b.md"), Field::Text("valid".into()));
        assert_eq!(
            body("gh pr edit 7 --body-file \"$TMPDIR/b.md\""),
            Field::Text("valid".into())
        );
        assert_eq!(
            body("gh pr edit 7 --body-file ${TMPDIR}/b.md"),
            Field::Text("valid".into())
        );
        // Bash passes the escaped word as the relative path `$TMPDIR/b.md`, not the expansion.
        assert!(matches!(
            body("gh pr edit 7 --body-file \\$TMPDIR/b.md"),
            Field::Unreadable(_)
        ));
        // `$TMPDIR//<dir>/b.md` is `<dir>//<dir>/b.md` to the shell, which is not there.
        let doubled = format!("gh pr edit 7 --body-file $TMPDIR/{}/b.md", dir.display());
        assert!(matches!(body(&doubled), Field::Unreadable(_)), "{doubled}");
        // A quote that does not close: the command cannot be read, and so is refused.
        assert!(texts("gh pr edit 7 --body-file \"$TMPDIR/b.md", &env).is_err());
        assert!(matches!(
            body("gh pr edit 7 --body-file $TMPDIR/b.md\"\""),
            Field::Unreadable(_)
        ));
        assert_eq!(
            title("gh pr edit 7 --title 'Fix $HOME and `x` handling'"),
            Field::Text("Fix $HOME and `x` handling".into())
        );
        assert!(matches!(
            title("gh pr edit 7 --title \"$X\""),
            Field::Unreadable(_)
        ));
        assert!(alone("gh pr edit 7 --title 'Fix $HOME handling'").is_ok());

        // Diff review round 2: what the whole check decides, not only the field read.
        let verdict = |c: &str| {
            texts(c, &env)
                .unwrap()
                .iter()
                .map(check_text)
                .collect::<Result<Vec<()>, Broken>>()
        };
        std::fs::write(dir.join("pr.md"), "What changed.\n\nCloses #1\n").unwrap();
        for ok in [
            "gh pr edit 7 --body-file ${TMPDIR}/pr.md",
            "gh pr edit 7 --body-file \"${TMPDIR}/pr.md\"",
            "gh pr edit 7 --body-file $TMPDIR/pr.md",
            "gh pr edit 7 -dF pr.md",
            "gh pr edit 7 --add-label ready",
        ] {
            assert!(verdict(ok).is_ok(), "{ok}: {:?}", verdict(ok));
        }
        for refused in [
            // A cluster whose valued option takes the rest of the word as a second body.
            "gh pr edit 7 --body 'Closes #1' -dbBAD",
            // Braces and a variable expand to options gh gets and the reader does not.
            "gh pr edit 7 {--body=bad,--title=x}",
            "gh pr edit 7 $X",
            "gh pr edit 7 --title a*",
        ] {
            assert!(verdict(refused).is_err(), "{refused}");
        }
        assert_eq!(body("gh pr edit 7 -dbBAD"), Field::Text("BAD".into()));

        // Diff review round 3. `-B=` is the base `=` to pflag, so `--body` after it is a body.
        assert!(verdict("gh pr edit 7 -B= --body BAD").is_err());
        // Bash expands a `~` after `=` too.
        assert!(verdict("gh pr edit 7 --body-file x=~/pr.md").is_err());
        // A pull request named by URL is edited in the URL's repository.
        let edit = texts(
            "gh pr edit https://github.com/o/en/pull/7 --repo o/jp --title T",
            &env,
        )
        .unwrap()
        .pop()
        .unwrap();
        assert_eq!(edit.repo.as_deref(), Some("o/en"));
        // An unquoted `$TMPDIR` whose value holds a blank is split by the shell.
        let spaced = dir.join("sp ace");
        std::fs::create_dir(&spaced).unwrap();
        std::fs::write(spaced.join("pr.md"), "What changed.\n\nCloses #1\n").unwrap();
        let env = Env {
            tmpdir: Some(spaced),
            ..env
        };
        let body = |c: &str| texts(c, &env).unwrap().pop().unwrap().body;
        assert!(matches!(
            body("gh pr edit 7 --body-file $TMPDIR/pr.md"),
            Field::Unreadable(_)
        ));
        assert!(matches!(
            body("gh pr edit 7 --body-file \"$TMPDIR/pr.md\""),
            Field::Text(_)
        ));

        // Diff review round 4: an expansion is read only as a body-file value.
        let verdict = |c: &str| {
            texts(c, &env)
                .unwrap()
                .iter()
                .map(check_text)
                .collect::<Result<Vec<()>, Broken>>()
        };
        for refused in [
            "gh pr edit 7 --base $TMPDIR/x",
            "gh pr edit 7 --base \"$TMPDIR/x\"",
            "gh pr edit 7 --title ~/x",
            "gh pr edit $HOME/7 --add-label ready",
        ] {
            assert!(verdict(refused).is_err(), "{refused}");
        }
        assert!(verdict("gh pr edit 7 --body-file \"$TMPDIR/pr.md\"").is_ok());
    }

    /// Diff review round 1 of Issue 2048: an empty or blank comment body, inline or from a file,
    /// is no body, unless the comment is deleted.
    #[test]
    fn an_empty_comment_body_is_no_body() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        std::fs::write(dir.join("empty.md"), "").unwrap();
        std::fs::write(dir.join("blank.md"), " \n\t\n").unwrap();
        std::fs::write(dir.join("c.md"), "A comment.\n").unwrap();
        let env = Env {
            cwd: Some(dir.clone()),
            tmpdir: Some(dir.clone()),
            home: None,
            secretary: Some(dir.clone()),
        };
        let verdict = |c: &str| plain_comment(&all_texts(c, &env).unwrap().pop().unwrap());
        for refused in [
            "gh issue comment 5 --body ''",
            "gh pr comment 7 --body '  '",
            "gh pr comment 7 --body-file empty.md",
            "gh issue comment 5 -F blank.md",
        ] {
            let why = verdict(refused).unwrap_err().2;
            assert!(why.contains("no body"), "{refused}: {why}");
        }
        for ok in [
            "gh issue comment 5 --body-file c.md",
            "gh pr comment 7 --delete-last --body ''",
        ] {
            assert!(verdict(ok).is_ok(), "{ok}: {:?}", verdict(ok));
        }
    }

    #[test]
    fn headings_are_read_at_the_top_level_outside_fences() {
        let body = "# Why\n\n```\n# not a heading\n```\n\n## sub\n\n# Definition of done\n\n# Goal clause\n";
        assert_eq!(
            top_headings(body),
            ["Why", "Definition of done", "Goal clause"]
        );
        assert_eq!(kind(body).ok(), Some("build"));
    }
}
