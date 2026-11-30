//! The path rules a review's reader is given (Issue 1010). A path rule is a Markdown file under
//! `.claude/rules/` (recursively) whose frontmatter `paths` names, as globs, the files it applies
//! to; Claude Code gives it to a worker that reads or edits such a file, and a rule without
//! `paths` at every session start. The reader's tree leaves `.claude/` out (`review::snapshot`),
//! so makibad picks the rules of the round's base that apply to the files the change touches and
//! writes them beside the diff. The base, not the head: a rule the change adds or edits is seen
//! only through the diff, so a worker cannot write instructions to its own reader.
//!
//! A rule that is a link is followed once to a regular file of the base inside the repository;
//! any other link (to a folder, out of the repository, to another link) is left out.

use super::run_repo;
use regex::Regex;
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
    for (path, mode, oid) in entries(gitdir, workplace, base, RULES_DIR)? {
        if !path.ends_with(".md") {
            continue;
        }
        let oid = match mode.as_str() {
            "100644" | "100755" => oid,
            "120000" => match followed(gitdir, workplace, base, &path, &oid)? {
                Some(o) => o,
                None => continue,
            },
            _ => continue,
        };
        let text = blob(gitdir, workplace, &oid)?;
        let applies = match rule_paths(&text) {
            None => "every file (the rule has no `paths`)".to_string(),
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

/// The blobs `git ls-tree -r` lists under `under` at `rev`: (path, mode, object id).
fn entries(
    gitdir: &Path,
    workplace: &Path,
    rev: &str,
    under: &str,
) -> Result<Vec<(String, String, String)>, String> {
    let o = run_repo::git(gitdir, workplace)
        .args(["ls-tree", "-r", "-z", "--full-tree", rev, "--", under])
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
        if m.len() == 3 && m[1] == "blob" {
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

/// The object id of the regular file the link at `path` (holding `oid`) names in the base, when
/// it names one inside the repository.
fn followed(
    gitdir: &Path,
    workplace: &Path,
    base: &str,
    path: &str,
    oid: &str,
) -> Result<Option<String>, String> {
    let target = blob(gitdir, workplace, oid)?;
    let Some(rel) = inside(Path::new(path), &target) else {
        return Ok(None);
    };
    let rel = rel.to_string_lossy().into_owned();
    Ok(entries(gitdir, workplace, base, &rel)?
        .into_iter()
        .find(|(p, m, _)| *p == rel && (m == "100644" || m == "100755"))
        .map(|(_, _, o)| o))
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

/// The globs of a rule's frontmatter `paths`, or `None` when the rule has no frontmatter or no
/// `paths` key. `paths` is a block list (`- glob`), an inline list (`[a, b]`) or a scalar; each
/// item may hold several globs separated by commas outside braces; quotes are taken off.
pub fn rule_paths(text: &str) -> Option<Vec<String>> {
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let (mut globs, mut found, mut block) = (vec![], false, false);
    for l in lines {
        if l.trim_end() == "---" {
            break;
        }
        if block {
            let t = l.trim_start();
            if let Some(item) = t.strip_prefix('-') {
                globs.extend(split(unquote(uncomment(item))));
                continue;
            }
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            block = false;
        }
        if let Some(v) = l.strip_prefix("paths:") {
            found = true;
            let v = uncomment(v);
            if v.is_empty() {
                block = true;
            } else if let Some(inner) = v.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                for item in split(inner) {
                    globs.extend(split(unquote(&item)));
                }
            } else {
                globs.extend(split(unquote(v)));
            }
        }
    }
    found.then_some(globs)
}

/// `s` without a YAML comment (a `#` at the start or after a space, outside quotes), trimmed.
fn uncomment(s: &str) -> &str {
    let (mut quote, mut prev) = (None, ' ');
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '#') if prev.is_whitespace() => return s[..i].trim(),
            _ => {}
        }
        prev = c;
    }
    s.trim()
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\''] {
        if let Some(i) = s.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            return i;
        }
    }
    s
}

/// `s` split at the commas outside braces and brackets, each part trimmed, empty parts left out.
fn split(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (vec![], String::new(), 0i32);
    for c in s.chars() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out.into_iter()
        .map(|p| unquote(&p).to_string())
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
