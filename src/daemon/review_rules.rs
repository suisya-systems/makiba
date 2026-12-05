//! The path rules a review's reader is given (Issue 1010). A path rule is a Markdown file under
//! `.claude/rules/` (recursively) whose frontmatter `paths` names, as globs, the files it applies
//! to; Claude Code gives it to a worker that reads or edits such a file, and a rule without
//! `paths` at every session start. The reader's tree leaves `.claude/` out (`review::snapshot`),
//! so makibad picks the rules of the round's base that apply to the files the change touches and
//! writes them beside the diff. The base, not the head: a rule the change adds or edits is seen
//! only through the diff, so a worker cannot write instructions to its own reader.
//!
//! A link under the rules is followed as Claude Code follows it (read in 2.1.337), inside the
//! repository only (Issue 1044): a link named `*.md` to a regular file of the base is a rule, and
//! a link of any name to a folder of the base is walked as a folder of rules, its rules shown by
//! their path through the link. A folder that is, or lies under, one already walked is not walked
//! again (so a cycle ends), and a rule reached twice is given once. Any other link (out of the
//! repository, to another link, to a path that passes through a link) is left out.

use super::run_repo;
use regex::Regex;
use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

/// The folder of the rules, relative to the repository's top.
pub const RULES_DIR: &str = ".claude/rules";

/// The text of the rules file for a change from `base` touching `changed` (paths relative to the
/// top), or `None` when no rule of the base applies.
pub fn for_change(
    gitdir: &Path,
    workplace: &Path,
    base: &str,
    changed: &[String],
) -> Result<Option<String>, String> {
    let mut body = String::new();
    for (path, oid) in rules(gitdir, workplace, base)? {
        let text = blob(gitdir, workplace, &oid)?;
        let applies = match rule_paths(&text) {
            None => "every file (the rule has no `paths`, or none Claude Code reads)".to_string(),
            Some(globs) => {
                let res: Vec<Regex> = globs.iter().filter_map(|g| glob_regex(g)).collect();
                let hit: Vec<&str> = changed
                    .iter()
                    .filter(|c| res.iter().any(|r| r.is_match(c)))
                    .map(String::as_str)
                    .collect();
                if hit.is_empty() {
                    continue;
                }
                // The names are the worker's: each is written as a JSON string, so no newline or
                // markup of a name can read as part of a rule.
                hit.iter()
                    .map(|h| serde_json::Value::from(*h).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        body.push_str(&format!(
            "\n## {path}\n\nApplies to the changed files: {applies}\n\n{}\n",
            text.trim_end()
        ));
    }
    if body.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "# The path rules of this change\n\nThe repository's path rules (`{RULES_DIR}/` at the base {base}) that apply to the files this change touches: the rules an agent reading or editing those files is given. Each rule follows under its path.\n{body}"
    )))
}

/// The paths a design note names (Issue 1045), as paths relative to the repository's top (a
/// leading `./` or the worktree's own prefix dropped). Each code span as a whole names a path; a
/// run of path characters, without a trailing `.`, names one when it holds a `/` or a `.`, or is
/// a file at the worktree's top (`LICENSE`), as `door::unseen_path` reads a note. Each candidate
/// is taken as written and also without the Markdown marks around it (`_p_`, `~~p~~`, `**p**`),
/// so a name such as `_config.rs` keeps its own form. A name need not exist: a design names the
/// files it will add too. A rule's globs then decide which of them it applies to; a broad glob
/// (`*`) may match a word of prose, which gives the reader a rule more, never one fewer.
pub fn named_paths(note: &str, workplace: &Path) -> Vec<String> {
    let top = std::fs::canonicalize(workplace).unwrap_or_else(|_| workplace.to_path_buf());
    let path_char = |c: char| c.is_alphanumeric() || "._/-~+@%".contains(c);
    let rel = |t: &str, span: bool| -> Option<String> {
        let t = t.trim().trim_end_matches('.');
        if t.is_empty() {
            return None;
        }
        // A bare word names a path only as a file at the worktree's top, so that prose stays prose.
        if !span
            && !t.contains('/')
            && !t.contains('.')
            && !workplace
                .join(t)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            return None;
        }
        let p = Path::new(t);
        let p = if p.is_absolute() {
            p.strip_prefix(workplace)
                .or_else(|_| p.strip_prefix(&top))
                .ok()?
        } else {
            p
        };
        let mut parts = vec![];
        for c in p.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_str()?),
                Component::CurDir => {}
                _ => return None,
            }
        }
        (!parts.is_empty()).then(|| parts.join("/"))
    };
    let bare = |t: &str| t.trim_matches(['_', '~', '*']).to_string();
    let mut out: Vec<String> = vec![];
    for s in note.split('`').skip(1).step_by(2) {
        out.extend(rel(s, true));
        out.extend(rel(&bare(s.trim()), true));
    }
    for w in note.split(|c: char| !path_char(c)) {
        out.extend(rel(w, false));
        out.extend(rel(&bare(w.trim_end_matches('.')), false));
    }
    out.sort();
    out.dedup();
    out
}

/// The rules of the base as (the path a worker sees the rule by, its blob id), in the order met,
/// each regular file of the base once: `RULES_DIR` and every folder a link under it leads to
/// inside the repository (see the module comment).
fn rules(gitdir: &Path, workplace: &Path, base: &str) -> Result<Vec<(String, String)>, String> {
    let under = |p: &str, folder: &str| {
        p == folder || p.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
    };
    let mut out = vec![];
    let mut given: HashSet<String> = HashSet::new();
    let mut walked = vec![RULES_DIR.to_string()];
    let mut todo = VecDeque::from([(RULES_DIR.to_string(), RULES_DIR.to_string())]);
    while let Some((shown, real)) = todo.pop_front() {
        for (path, mode, oid) in entries(gitdir, workplace, base, &real, true)? {
            let Some(below) = path
                .strip_prefix(real.as_str())
                .and_then(|r| r.strip_prefix('/'))
            else {
                continue;
            };
            let seen = format!("{shown}/{below}");
            let md = path.ends_with(".md");
            let rule = match mode.as_str() {
                "100644" | "100755" if md => Some((path.clone(), oid)),
                "120000" => match target(gitdir, workplace, base, &path, &oid)? {
                    Some(Target::Folder(t)) => {
                        if !walked.iter().any(|w| under(&t, w)) {
                            walked.push(t.clone());
                            todo.push_back((seen.clone(), t));
                        }
                        None
                    }
                    Some(Target::File(t, o)) if md => Some((t, o)),
                    _ => None,
                },
                _ => None,
            };
            if let Some((file, o)) = rule
                && given.insert(file)
            {
                out.push((seen, o));
            }
        }
    }
    Ok(out)
}

/// What a link leads to in the base.
enum Target {
    /// A folder, by its path from the top.
    Folder(String),
    /// A regular file, by its path from the top and its blob id.
    File(String, String),
}

/// What the link at `link` (a path from the top, holding the blob `oid`) leads to in the base,
/// when it leads inside the repository to a folder or a regular file; `None` for anything else.
fn target(
    gitdir: &Path,
    workplace: &Path,
    base: &str,
    link: &str,
    oid: &str,
) -> Result<Option<Target>, String> {
    let text = blob(gitdir, workplace, oid)?;
    let Some(rel) = inside(Path::new(link), &text) else {
        return Ok(None);
    };
    let rel = rel.to_string_lossy().into_owned();
    let found = entries(gitdir, workplace, base, &rel, false)?
        .into_iter()
        .find(|(p, _, _)| *p == rel);
    Ok(match found {
        Some((p, m, _)) if m == "040000" => Some(Target::Folder(p)),
        Some((p, m, o)) if m == "100644" || m == "100755" => Some(Target::File(p, o)),
        _ => None,
    })
}

/// The entries `git ls-tree` lists for `under` at `rev`: (path, mode, object id). `recursive`:
/// the blobs at and below `under` (`-r`); otherwise the entry of `under` itself, a blob or a
/// tree. `under` is a path, not a pattern: the pathspec is read literally, and only entries at
/// or below it are kept.
fn entries(
    gitdir: &Path,
    workplace: &Path,
    rev: &str,
    under: &str,
    recursive: bool,
) -> Result<Vec<(String, String, String)>, String> {
    let mut cmd = run_repo::git(gitdir, workplace);
    cmd.env("GIT_LITERAL_PATHSPECS", "1").arg("ls-tree");
    if recursive {
        cmd.arg("-r");
    }
    let o = cmd
        .args(["-z", "--full-tree", rev, "--", under])
        .output()
        .map_err(|e| format!("git ls-tree: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git ls-tree: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    let mut out = vec![];
    for e in o.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let e = String::from_utf8_lossy(e);
        let Some((meta, path)) = e.split_once('\t') else {
            continue;
        };
        let m: Vec<&str> = meta.split(' ').collect();
        let at_or_below =
            path == under || path.strip_prefix(under).is_some_and(|r| r.starts_with('/'));
        if m.len() == 3 && (m[1] == "blob" || m[1] == "tree") && at_or_below {
            out.push((path.to_string(), m[0].to_string(), m[2].to_string()));
        }
    }
    Ok(out)
}

/// A blob's text.
fn blob(gitdir: &Path, workplace: &Path, oid: &str) -> Result<String, String> {
    let o = run_repo::git(gitdir, workplace)
        .args(["cat-file", "blob", oid])
        .output()
        .map_err(|e| format!("git cat-file: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git cat-file: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The link `link`'s `target` as a path relative to the repository's top, when it stays inside.
fn inside(link: &Path, target: &str) -> Option<PathBuf> {
    let t = Path::new(target);
    if t.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in link.parent()?.components().chain(t.components()) {
        match c {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The globs of a rule's frontmatter `paths` as Claude Code reads them, or `None` when the rule
/// applies to every file. Claude Code (read in 2.1.337) parses the frontmatter as YAML and loads a
/// rule for every file when there is no frontmatter (no closing `---`), when it does not parse,
/// and when `paths` is missing, empty or names only `**`; each string of `paths` (a scalar or a
/// list) is split at the commas outside braces. makibad reads a strict form of that YAML: one
/// line per top-level key, a value that is a plain or quoted scalar, a one-line flow list or block
/// items `- value`. Anything else is taken as unreadable, so the rule is given for every file:
/// the reader may get a rule of the base it would not need, never miss one a worker gets.
pub fn rule_paths(text: &str) -> Option<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    if !fence(lines.next()?) {
        return None;
    }
    let mut block = vec![];
    loop {
        let l = lines.next()?;
        if fence(l) {
            break;
        }
        block.push(l);
    }
    let globs = paths_of(&block, text.contains('\r'))?;
    // Claude Code drops a trailing `/**` and reads a rule whose globs are all `**` as unscoped.
    let every = globs
        .iter()
        .all(|g| matches!(g.strip_suffix("/**").unwrap_or(g), "" | "**"));
    (!every).then_some(globs)
}

fn fence(l: &str) -> bool {
    l.trim_end_matches([' ', '\t']) == "---"
}

/// A YAML value of the strict form.
enum Val {
    Null,
    Str(String),
    List(Vec<Val>),
}

/// The globs of the block's `paths`, or `None` when it has none or is not of the strict form.
/// `cr`: the file holds a carriage return.
fn paths_of(block: &[&str], cr: bool) -> Option<Vec<String>> {
    // A `---` inside closes Claude Code's frontmatter early; a control character (a tab among
    // them) is not plain YAML.
    if block.iter().any(|l| {
        l.contains("---")
            || l.chars()
                .any(|c| c.is_control() || matches!(c, '\u{feff}' | '\u{fffe}' | '\u{ffff}'))
    }) {
        return None;
    }
    let (mut keys, mut paths, mut star, mut rewritten) = (vec![], None, false, false);
    let mut i = 0;
    while i < block.len() {
        let l = block[i];
        i += 1;
        if blank_or_comment(l) {
            continue;
        }
        let (key, rest) = key_line(l)?;
        if keys.contains(&key) {
            return None;
        }
        keys.push(key);
        let is_paths = key == "paths";
        let rest = rest.trim_start_matches(' ');
        let value = if blank_or_comment(rest) {
            let (mut items, mut indent) = (vec![], None);
            while let Some(l) = block.get(i) {
                if blank_or_comment(l) {
                    i += 1;
                    continue;
                }
                let t = l.trim_start_matches(' ');
                let item = match t.strip_prefix('-') {
                    Some(r) if r.is_empty() || r.starts_with(' ') => r.trim_start_matches(' '),
                    _ => break,
                };
                if *indent.get_or_insert(l.len() - t.len()) != l.len() - t.len() {
                    return None;
                }
                i += 1;
                items.push(if blank_or_comment(item) {
                    Val::Null
                } else {
                    block_scalar(item, is_paths)?
                });
            }
            if items.is_empty() {
                Val::Null
            } else {
                Val::List(items)
            }
        } else if let Some(r) = rest.strip_prefix('[') {
            flow_list(r, is_paths)?
        } else if is_paths && rest.starts_with('*') {
            // A YAML alias that names no anchor: Claude Code's retry quotes the line and reads it
            // as a string, unless it looks like an alias or holds a comment.
            let v = rest.trim_end_matches(' ');
            // `^\*[\w-]+(?=$|[\s,])`, as the retry's own check.
            let name =
                v[1..].trim_start_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '-');
            let alias = name.len() < v.len() - 1
                && (name.is_empty() || name.starts_with(|c: char| c.is_whitespace() || c == ','));
            if v.contains('#') || alias {
                return None;
            }
            star = true;
            Val::Str(v.to_string())
        } else {
            rewritten |= !is_paths && retry_rewrites(rest);
            block_scalar(rest, is_paths)?
        };
        if is_paths {
            paths = Some(value);
        }
    }
    // The retry quotes every such line at once and gives up when that changes another value.
    if star && (rewritten || cr) {
        return None;
    }
    let mut globs = vec![];
    match paths? {
        Val::Null => {}
        Val::Str(s) => globs.extend(split(&s)),
        Val::List(items) => {
            for item in items {
                if let Val::Str(s) = item {
                    globs.extend(split(&s));
                }
            }
        }
    }
    Some(globs)
}

fn blank_or_comment(l: &str) -> bool {
    let t = l.trim_start_matches(' ');
    t.is_empty() || t.starts_with('#')
}

/// A top-level `key:` line: its key and what follows the colon (a space first, or nothing). A key
/// YAML would read as null, a bool or a number is not of the strict form: two such keys written
/// apart (`true`, `True`) may be one key to YAML.
fn key_line(l: &str) -> Option<(&str, &str)> {
    let end = l
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(l.len());
    let rest = l[end..].strip_prefix(':')?;
    (end > 0 && (rest.is_empty() || rest.starts_with(' ')) && !not_a_string(&l[..end]))
        .then_some((&l[..end], rest))
}

/// Whether YAML may read the plain scalar `p` as null, a bool, a number or a date.
fn not_a_string(p: &str) -> bool {
    static RE: std::sync::OnceLock<Option<Regex>> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:~|null|Null|NULL|true|True|TRUE|false|False|FALSE|y|Y|yes|Yes|YES|n|N|no|No|NO|on|On|ON|off|Off|OFF|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)|[-+]?(?:[0-9][0-9_]*(?:\.[0-9_]*)?|\.[0-9][0-9_]*)(?:[eE][-+]?[0-9]+)?|[-+]?0x[0-9a-fA-F_]+|[-+]?0o[0-7_]+|[-+]?0b[01_]+|[-+]?[0-9]+(?::[0-5]?[0-9])+(?:\.[0-9_]*)?|[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}.*)$",
        )
        .ok()
    })
    .as_ref()
    .is_none_or(|r| r.is_match(p))
}

/// Whether Claude Code's retry would quote this top-level value (it holds a YAML mark and is not
/// already quoted or a list).
fn retry_rewrites(v: &str) -> bool {
    let v = v.trim_end_matches(' ');
    let quoted = ['"', '\'']
        .iter()
        .any(|q| v.len() > 1 && v.starts_with(*q) && v.ends_with(*q));
    !(quoted || v.starts_with('[') && v.ends_with(']'))
        && (v.contains(": ") || v.contains(|c| "{}[]*&#!|>%@`".contains(c)))
}

/// A scalar in block context, with only spaces and a comment after it.
fn block_scalar(s: &str, is_paths: bool) -> Option<Val> {
    if s.starts_with(['"', '\'']) {
        let (v, rest) = quoted(s)?;
        return end_of_value(rest).then_some(Val::Str(v));
    }
    plain(strip_comment(s), false, is_paths)
}

/// Whether `rest`, after a value, holds only spaces and a comment.
fn end_of_value(rest: &str) -> bool {
    let t = rest.trim_start_matches(' ');
    t.is_empty() || (t.len() < rest.len() && t.starts_with('#'))
}

/// `s` up to a comment (a `#` after a space), spaces at the end taken off.
fn strip_comment(s: &str) -> &str {
    let cut = s.find(" #").unwrap_or(s.len());
    s[..cut].trim_end_matches(' ')
}

/// A plain scalar of the strict form: no indicator first, no `: `, no ending `:`, and in a flow
/// list no bracket or brace. A `paths` value YAML would read as null, a bool or a number is not of
/// the form.
fn plain(p: &str, in_flow: bool, is_paths: bool) -> Option<Val> {
    let first = p.chars().next()?;
    if "-?:,[]{}#&*!|>'\"%@`".contains(first)
        || p.contains(": ")
        || p.ends_with(':')
        || (in_flow && p.contains(['[', ']', '{', '}', '#']))
    {
        return None;
    }
    if is_paths && not_a_string(p) {
        return None;
    }
    Some(Val::Str(p.to_string()))
}

/// A one-line flow list, `r` following its `[`: its items, with only a comment after the `]`.
fn flow_list(mut r: &str, is_paths: bool) -> Option<Val> {
    let mut items = vec![];
    r = r.trim_start_matches(' ');
    if let Some(rest) = r.strip_prefix(']') {
        return end_of_value(rest).then_some(Val::List(items));
    }
    loop {
        r = r.trim_start_matches(' ');
        if r.starts_with(['"', '\'']) {
            let (v, rest) = quoted(r)?;
            items.push(Val::Str(v));
            r = rest;
        } else {
            let end = r.find([',', ']'])?;
            items.push(plain(r[..end].trim_end_matches(' '), true, is_paths)?);
            r = &r[end..];
        }
        r = r.trim_start_matches(' ');
        if let Some(rest) = r.strip_prefix(']') {
            return end_of_value(rest).then_some(Val::List(items));
        }
        r = r.strip_prefix(',')?;
    }
}

/// A quoted scalar at the start of `s` (double-quoted with YAML's escapes, or single-quoted with
/// `''`) and what follows it; `None` for an unknown escape or no closing quote.
fn quoted(s: &str) -> Option<(String, &str)> {
    let mut chars = s.char_indices();
    let (_, q) = chars.next()?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == q {
            if q == '\'' && s[i + 1..].starts_with('\'') {
                chars.next();
                out.push('\'');
                continue;
            }
            return Some((out, &s[i + 1..]));
        }
        if q == '"' && c == '\\' {
            let (_, e) = chars.next()?;
            let hex = |n: usize, chars: &mut std::str::CharIndices| -> Option<char> {
                let h: String = (0..n)
                    .map(|_| chars.next().map(|(_, c)| c))
                    .collect::<Option<_>>()?;
                if !h.chars().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                char::from_u32(u32::from_str_radix(&h, 16).ok()?)
            };
            out.push(match e {
                '0' => '\0',
                'a' => '\u{7}',
                'b' => '\u{8}',
                't' | '\t' => '\t',
                'n' => '\n',
                'v' => '\u{b}',
                'f' => '\u{c}',
                'r' => '\r',
                'e' => '\u{1b}',
                ' ' => ' ',
                '"' => '"',
                '/' => '/',
                '\\' => '\\',
                'N' => '\u{85}',
                '_' => '\u{a0}',
                'L' => '\u{2028}',
                'P' => '\u{2029}',
                'x' => hex(2, &mut chars)?,
                'u' => hex(4, &mut chars)?,
                'U' => hex(8, &mut chars)?,
                _ => return None,
            });
            continue;
        }
        out.push(c);
    }
    None
}

/// `s` split as Claude Code splits a `paths` string: at the commas outside braces, each part
/// trimmed, empty parts left out.
fn split(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (vec![], String::new(), 0i32);
    for c in s.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out.into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// A glob as an anchored regex over a path relative to the top: `**/` any folders (or none),
/// `**` anything, `*` and `?` within one name, `[...]` a class (`[!...]` or `[^...]` negated),
/// `{a,b}` alternatives, `\` escapes the next character. As Claude Code reads a rule's pattern: a
/// pattern without `/` matches a name at any depth (`*.md` is a `.md` file anywhere), a leading
/// `/` anchors it at the top (`/*.md` only there), any other pattern is from the top. `None` for
/// a glob that cannot be read.
pub fn glob_regex(glob: &str) -> Option<Regex> {
    let glob = glob.strip_prefix("./").unwrap_or(glob);
    let (glob, anywhere) = match glob.strip_prefix('/') {
        Some(rest) => (rest, false),
        None => (glob, !glob.contains('/')),
    };
    let g: Vec<char> = glob.chars().collect();
    // `(?s)`: a name may hold a newline, and `**` crosses it.
    let mut r = String::from(if anywhere { "(?s)^(?:.*/)?" } else { "(?s)^" });
    let (mut i, mut depth) = (0, 0);
    while i < g.len() {
        match g[i] {
            '*' if g.get(i + 1) == Some(&'*') => {
                i += 2;
                if g.get(i) == Some(&'/') {
                    r.push_str("(?:.*/)?");
                    i += 1;
                } else {
                    r.push_str(".*");
                }
                continue;
            }
            '*' => r.push_str("[^/]*"),
            '?' => r.push_str("[^/]"),
            '[' => {
                let start = i + 1;
                let first = match g.get(start) {
                    Some('!' | '^') => start + 1,
                    _ => start,
                };
                // A `]` right after the opening (or the negation) is a member, not the end.
                let end = (first + 1..g.len()).find(|&j| g[j] == ']')?;
                r.push('[');
                if first > start {
                    // A class stays within one name.
                    r.push_str("^/");
                }
                for &c in &g[first..end] {
                    if c.is_alphanumeric() || c == '-' {
                        r.push(c);
                    } else {
                        r.push('\\');
                        r.push(c);
                    }
                }
                r.push(']');
                i = end;
            }
            '{' => {
                depth += 1;
                r.push_str("(?:");
            }
            '}' if depth > 0 => {
                depth -= 1;
                r.push(')');
            }
            ',' if depth > 0 => r.push('|'),
            '\\' if i + 1 < g.len() => {
                i += 1;
                r.push_str(&regex::escape(&g[i].to_string()));
            }
            c => r.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    r.push('$');
    Regex::new(&r).ok()
}
