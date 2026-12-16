//! A run's close names its kinds and its command fields through `src/spec.rs`, and the SQL of
//! `src/` names only the kinds, payload paths and command paths `src/spec.rs` lists (Issues 698
//! and 961, docs/design/record-names.md sections 3 and 4).
//!
//! Every `.rs` and `.sql` file under `src/` is read as text:
//! - a literal compared with a `kind` column (`kind = 'x'`, `kind IN ('x', 'y')`, `NOT IN`, `<>`,
//!   `!=`) must be a kind of one of the lists of `src/spec.rs`;
//! - a path of `events.payload_json`, `commands.args_json` or `commands.result_json` read in a
//!   `json_*` call must be in `spec::EVENT_PAYLOAD_PATHS`, `spec::COMMAND_ARGS_PATHS` or
//!   `spec::COMMAND_RESULT_PATHS`;
//! - a column read through `COALESCE` or `IFNULL` (`json_set(COALESCE(result_json, '{}'),
//!   '$.error', ..)`) is read like the column itself (Issue 1069);
//! - a `format!` placeholder that stands for a whole path (`json_extract(r.payload_json,
//!   '{path}')`) is resolved like a placeholder inside a path, and reported when it cannot be;
//! - a kind compared through a placeholder (`kind = '{KIND_RUN_CLOSED}'`) is read from what fills
//!   it.
//!
//! So a kind or a path misspelt in a query, or added with no line in `src/spec.rs`, fails here and
//! not at a review. The reader's helpers live in this file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use makiba::spec;
use regex::Regex;

/// The JSON column a path is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Column {
    Payload,
    Args,
    Result,
}

impl Column {
    fn of(name: &str) -> Column {
        match name.to_ascii_lowercase().as_str() {
            "payload_json" => Column::Payload,
            "args_json" => Column::Args,
            _ => Column::Result,
        }
    }

    /// The list of `src/spec.rs` that holds this column's paths.
    fn listed(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Column::Payload => ("spec::EVENT_PAYLOAD_PATHS", spec::EVENT_PAYLOAD_PATHS),
            Column::Args => ("spec::COMMAND_ARGS_PATHS", spec::COMMAND_ARGS_PATHS),
            Column::Result => ("spec::COMMAND_RESULT_PATHS", spec::COMMAND_RESULT_PATHS),
        }
    }
}

/// What a text names: each kind literal and each path of each column, with the places that name
/// it, and each `format!` placeholder whose values the reader could not find.
#[derive(Default, Debug)]
struct Names {
    kinds: BTreeMap<String, BTreeSet<String>>,
    paths: BTreeMap<(Column, String), BTreeSet<String>>,
    unresolved: Vec<String>,
}

impl Names {
    /// The paths of `column`, in order.
    fn of(&self, column: Column) -> Vec<&str> {
        self.paths
            .keys()
            .filter(|(c, _)| *c == column)
            .map(|(_, p)| p.as_str())
            .collect()
    }
}

/// Blanks between the parts of an SQL text inside a Rust string: white space, and the `\` of a
/// line continuation.
const GAP: &str = r"[\s\\]*";

/// A `format!` placeholder: `{name}`, or `{}`.
const HOLE: &str = r"\{([A-Za-z0-9_]*)\}";

/// What a placeholder is resolved in: the `const NAME: &str = "...";` items of every file by
/// name, and the text of every file.
#[derive(Default)]
struct Src {
    consts: BTreeMap<String, Vec<String>>,
    texts: Vec<String>,
}

impl Src {
    fn of(texts: Vec<String>) -> Src {
        let c = Regex::new(
            r#"\bconst\s+([A-Z_][A-Z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;"#,
        )
        .unwrap();
        let mut consts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for t in &texts {
            for m in c.captures_iter(t) {
                consts
                    .entry(m[1].to_string())
                    .or_default()
                    .push(m[2].to_string());
            }
        }
        Src { consts, texts }
    }
}

/// The text after `from` up to the parenthesis that closes the one open before it.
fn to_close(text: &str, from: usize) -> &str {
    let rest = &text[from..];
    let mut depth = 1;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[..i];
                }
            }
            _ => {}
        }
    }
    rest
}

/// The text after `from` up to the brace that closes the one open before it.
fn to_brace(text: &str, from: usize) -> &str {
    let rest = &text[from..];
    let mut depth = 1;
    for (i, c) in rest.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[..i];
                }
            }
            _ => {}
        }
    }
    rest
}

/// The arguments of a call (`args` is the text inside its parentheses), split at its top-level
/// commas: a comma inside a string or a nested call does not split.
fn split_args(args: &str) -> Vec<&str> {
    split_top(args, ',')
}

/// `args` split at each `sep` outside every string and bracket.
fn split_top(args: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut in_str, mut esc, mut start) = (0i32, false, false, 0);
    for (i, c) in args.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(&args[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&args[start..]);
    out
}

/// The value of an argument: a string literal, or the `const` it names (by its last path segment).
fn arg_values(arg: &str, src: &Src) -> Option<Vec<String>> {
    let a = arg.trim();
    if a.len() >= 2 && a.starts_with('"') && a.ends_with('"') {
        return Some(vec![a[1..a.len() - 1].to_string()]);
    }
    src.consts.get(a.rsplit("::").next()?).cloned()
}

/// The tuples the expression `e` can end in, each split into its elements, reached through
/// blocks, `match` arms and `if`/`else`. `Err` for any other expression: what it gives is not
/// read from the text.
fn returned_tuples(e: &str) -> Result<Vec<Vec<&str>>, String> {
    let e = e.trim();
    let other = || format!("{e:?} is not a tuple");
    if e.starts_with('(') {
        let inner = to_close(e, 1);
        if inner.len() + 2 != e.len() {
            return Err(other());
        }
        let mut parts = split_args(inner);
        if parts.last().is_some_and(|p| p.trim().is_empty()) {
            parts.pop();
        }
        return Ok(vec![parts]);
    }
    if e.starts_with('{') {
        let inner = to_brace(e, 1);
        if inner.len() + 2 != e.len() {
            return Err(other());
        }
        return returned_tuples(split_top(inner, ';').pop().unwrap_or_default());
    }
    // `match x { .. }` or `if c { .. } else ..`: the block starts at the first brace.
    let open = e.find('{').ok_or_else(other)?;
    let inner = to_brace(e, open + 1);
    let rest = e.get(open + inner.len() + 2..).ok_or_else(other)?.trim();
    if e.starts_with("if ") {
        let other_branch = rest.strip_prefix("else").ok_or_else(other)?;
        let mut out = returned_tuples(&e[open..open + inner.len() + 2])?;
        out.extend(returned_tuples(other_branch)?);
        return Ok(out);
    }
    if !e.starts_with("match ") || !rest.is_empty() {
        return Err(other());
    }
    let mut out = Vec::new();
    let mut arms = inner;
    loop {
        arms = arms.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if arms.is_empty() {
            return Ok(out);
        }
        let arrow = arms.find("=>").ok_or_else(other)?;
        let body = arms[arrow + 2..].trim_start();
        // A block arm needs no comma after it.
        let arm = if body.starts_with('{') {
            body.get(..to_brace(body, 1).len() + 2).ok_or_else(other)?
        } else {
            split_args(body)[0]
        };
        out.extend(returned_tuples(arm)?);
        arms = &body[arm.len()..];
    }
}

/// The values a tuple `let (.., name, ..) = ...f(...);` of `text` between the last `fn` before
/// `at` and `at` gives `name`: the
/// string literal (or `const`) at its position in each tuple returned by each `fn f` of every file
/// whose return type holds a tuple of that arity. A `return`, a returned expression that is not a
/// tuple, or an element that is neither is an error, not skipped. `None` when no such `let` is
/// there.
fn tuple_let_values(
    text: &str,
    at: usize,
    name: &str,
    src: &Src,
) -> Option<Result<Vec<String>, String>> {
    let tuple = Regex::new(r"\blet\s+\(([^)]*)\)\s*=([^;]*);").unwrap();
    let called = Regex::new(r"([a-z_][a-z0-9_]*)\s*\([^()]*\)\s*\??\s*$").unwrap();
    // Only a `let` of the function the placeholder is in: from the last `fn` before it.
    let from = Regex::new(r"\bfn\s+[a-z_][a-z0-9_]*")
        .unwrap()
        .find_iter(&text[..at])
        .last()
        .map_or(0, |f| f.start());
    let m = tuple
        .captures_iter(&text[from..at])
        .filter(|m| {
            split_args(&m[1])
                .iter()
                .any(|p| p.trim().trim_start_matches("mut ").trim() == name)
        })
        .last()?;
    let names = split_args(&m[1]);
    let pos = names
        .iter()
        .position(|p| p.trim().trim_start_matches("mut ").trim() == name)
        .unwrap();
    let Some(f) = called.captures(m[2].trim()) else {
        return Some(Err(format!(
            "({}) takes {}, not a call",
            m[1].trim(),
            m[2].trim()
        )));
    };
    let def = Regex::new(&format!(r"\bfn\s+{}\s*\(", regex::escape(&f[1]))).unwrap();
    // A string, or a comment to drop.
    let comment = Regex::new(r#"("(?:[^"\\]|\\(?s:.))*")|//[^\n]*"#).unwrap();
    let early = Regex::new(r"\breturn\b").unwrap();
    let mut found = Vec::new();
    for t in &src.texts {
        for d in def.find_iter(t) {
            let after = d.end() + to_close(t, d.end()).len() + 1;
            let Some(open) = t[after..].find('{') else {
                continue;
            };
            let returns = &t[after..after + open];
            let Some(tuple_at) = returns.find('(') else {
                continue;
            };
            if returns.contains(';')
                || split_args(to_close(returns, tuple_at + 1)).len() != names.len()
            {
                continue;
            }
            let body = comment.replace_all(to_brace(t, after + open + 1), "$1");
            let wrong = |why: String| Some(Err(format!("{{{name}}}: fn {}: {why}", &f[1])));
            if early.is_match(&body) {
                return wrong("has a `return`".to_string());
            }
            let tuples = match returned_tuples(split_top(&body, ';').pop().unwrap_or_default()) {
                Ok(tuples) => tuples,
                Err(why) => return wrong(why),
            };
            for tuple in tuples {
                let Some(element) = tuple.get(pos).filter(|_| tuple.len() == names.len()) else {
                    return wrong("returns a tuple of another size".to_string());
                };
                let Some(v) = arg_values(element, src) else {
                    return wrong(format!(
                        "returns {}, not a string or a const",
                        element.trim()
                    ));
                };
                found.extend(v);
            }
        }
    }
    if found.is_empty() {
        Some(Err(format!(
            "no value of {{{name}}} found in the tuples of fn {}",
            &f[1]
        )))
    } else {
        Some(Ok(found))
    }
}

/// The argument `name = value` of the `format!` whose string holds byte `at` of `text`.
fn named_arg<'a>(text: &'a str, at: usize, name: &str) -> Option<&'a str> {
    let after = &text[at..];
    let string_end = Regex::new(r#"^(?:[^"\\]|\\(?s:.))*""#).unwrap();
    let from = string_end.find(after)?.end();
    split_args(to_close(after, from))
        .into_iter()
        .skip(1)
        .find_map(|a| {
            let (n, v) = a.split_once('=')?;
            (n.trim() == name && !v.starts_with('=')).then_some(v)
        })
}

/// The values the `format!` placeholder `{name}` (`{}` when `name` is empty) whose `{` is at byte
/// `at` of `text` may take:
/// - for `{}`, the `format!`'s argument at the placeholder's position;
/// - the `format!`'s argument `name = value`, which is what Rust puts there;
/// - else a `const` of that name in any file;
/// - a tuple `let` that binds the name before the placeholder (`let (path, id) = key.column();`):
///   the literals at its position in the tuples of the called function's body;
/// - when the nearest closure (`let f = |...|`) or `fn` of `text` before the placeholder that
///   takes a parameter of that name exists, the argument at its position in each call of it (of a
///   closure in `text`, of a function in every file);
/// - else the string literals of each `let` of that name in `text`.
///
/// An argument must be a string literal or a `const`. `Err` says why no value could be read.
fn placeholder_values(text: &str, at: usize, name: &str, src: &Src) -> Result<Vec<String>, String> {
    if name.is_empty() {
        let open = text[..at].rfind('"').ok_or("{} outside a string")?;
        let index = text[open + 1..at].matches("{}").count();
        let after = &text[at..];
        let close = after.find('"').ok_or("{} outside a string")?;
        // The text before the first comma is what follows the string: the arguments come after.
        let args = split_args(to_close(after, close + 1));
        let arg = args.get(index + 1).ok_or("no argument for {}")?;
        return arg_values(arg, src)
            .ok_or_else(|| format!("{{}} takes {}, not a string or a const", arg.trim()));
    }
    if let Some(arg) = named_arg(text, at, name) {
        return arg_values(arg, src)
            .ok_or_else(|| format!("{{{name}}} takes {}, not a string or a const", arg.trim()));
    }
    if let Some(v) = src.consts.get(name) {
        return Ok(v.clone());
    }
    if let Some(r) = tuple_let_values(text, at, name, src) {
        return r;
    }
    let n = regex::escape(name);
    // The nearest closure or function before the placeholder that takes `name` as a parameter:
    // the placeholder takes the argument at that position of each of its calls.
    let def = Regex::new(
        r"\blet\s+([a-z_][a-z0-9_]*)\s*=\s*(?:move\s*)?\|([^|]*)\||\bfn\s+([a-z_][a-z0-9_]*)\s*\(",
    )
    .unwrap();
    let mut nearest = None;
    for d in def.captures_iter(&text[..at]) {
        let (f, params, closure) = match (d.get(1), d.get(3)) {
            (Some(f), _) => (f.as_str(), d[2].to_string(), true),
            (None, Some(f)) => (
                f.as_str(),
                to_close(text, d.get(0).unwrap().end()).to_string(),
                false,
            ),
            (None, None) => continue,
        };
        let pos = split_args(&params).iter().position(|p| {
            p.split(':')
                .next()
                .unwrap()
                .trim()
                .trim_start_matches("mut ")
                .trim()
                == name
        });
        if let Some(pos) = pos {
            nearest = Some((f.to_string(), pos, closure));
        }
    }
    let mut found = Vec::new();
    if let Some((f, pos, closure)) = nearest {
        let call = Regex::new(&format!(r"\b{}\(", regex::escape(&f))).unwrap();
        let scope: Vec<&str> = if closure {
            vec![text]
        } else {
            src.texts.iter().map(String::as_str).collect()
        };
        for t in scope {
            for c in call.find_iter(t) {
                if t[..c.start()].trim_end().ends_with("fn") {
                    continue;
                }
                let args = split_args(to_close(t, c.end()));
                let arg = args
                    .get(pos)
                    .ok_or_else(|| format!("a call of {f} has no argument for {name}"))?;
                found
                    .extend(arg_values(arg, src).ok_or_else(|| {
                        format!("a call of {f} passes {} for {name}", arg.trim())
                    })?);
            }
        }
    } else {
        // Else a `let` of that name in the text: its string literals.
        let literal = Regex::new(r#""((?:[^"\\]|\\.)*)""#).unwrap();
        let local = Regex::new(&format!(r"\blet\s+(?:mut\s+)?{n}\s*=([^;]*);")).unwrap();
        for m in local.captures_iter(text) {
            // A closure of that name is no value.
            let value = m[1].trim_start();
            if value.starts_with('|') || value.starts_with("move") {
                continue;
            }
            found.extend(literal.captures_iter(&m[1]).map(|l| l[1].to_string()));
        }
    }
    if found.is_empty() {
        Err(format!("no value of {{{name}}} found"))
    } else {
        Ok(found)
    }
}

/// Records each single-quoted literal of `sql` (which starts at byte `from` of `text`) as a kind
/// named at `place`; a literal that holds a `format!` placeholder is read from what fills it. The
/// number recorded.
fn kinds_of(text: &str, from: usize, sql: &str, place: &str, src: &Src, into: &mut Names) -> usize {
    let literal = Regex::new(r"'([^'\n]*)'").unwrap();
    let hole = Regex::new(HOLE).unwrap();
    let mut n = 0;
    for l in literal.captures_iter(sql) {
        let k = &l[1];
        let kinds = match hole.captures(k) {
            None => vec![k.to_string()],
            Some(h) => {
                let at = from + l.get(1).unwrap().start() + h.get(0).unwrap().start();
                match placeholder_values(text, at, &h[1], src) {
                    Ok(values) => values.iter().map(|v| k.replacen(&h[0], v, 1)).collect(),
                    Err(why) => {
                        into.unresolved.push(format!("{place}: kind {k:?}: {why}"));
                        continue;
                    }
                }
            }
        };
        for k in kinds {
            if hole.is_match(&k) {
                into.unresolved
                    .push(format!("{place}: kind {k:?} keeps a placeholder"));
                continue;
            }
            into.kinds.entry(k).or_default().insert(place.to_string());
            n += 1;
        }
    }
    n
}

/// Reads the kinds and the paths `text` names, recording `place` for each; `src` resolves a list,
/// a kind or a path put into a query with `format!`.
fn read(text: &str, place: &str, src: &Src, into: &mut Names) {
    let kind = Regex::new(&format!(
        r"(?i)\bkind{GAP}(?:==|=|<>|!=|NOT{GAP}IN|IN)({GAP}\(?(?:{GAP}'[^'\n]*'{GAP},?)+)"
    ))
    .unwrap();
    for m in kind.captures_iter(text) {
        let g = m.get(1).unwrap();
        kinds_of(text, g.start(), g.as_str(), place, src, into);
    }
    // A list put into `kind IN ({...})` with `format!`: read from what fills the placeholder. A
    // list of `?` marks (bound parameters) names no kind.
    let in_format = Regex::new(&format!(
        r"(?i)\bkind{GAP}(?:NOT{GAP})?IN{GAP}\({GAP}(\{{([A-Za-z0-9_]*)\}})"
    ))
    .unwrap();
    let none = Src::default();
    for m in in_format.captures_iter(text) {
        let name = &m[2];
        match placeholder_values(text, m.get(1).unwrap().start(), name, src) {
            Ok(values) => {
                for v in values {
                    if kinds_of(&v, 0, &v, place, &none, into) == 0 && v.trim() != "?" {
                        into.unresolved
                            .push(format!("{place}: kind IN ({{{name}}}) takes {v:?}"));
                    }
                }
            }
            Err(why) => into
                .unresolved
                .push(format!("{place}: kind IN ({{{name}}}): {why}")),
        }
    }
    // A `json_*` call on an event's payload or a command's arguments or result, with or without
    // an alias, or with an alias put in with `format!` (`{alias}.args_json`), also through
    // `COALESCE` or `IFNULL`.
    let call = Regex::new(&format!(
        r"(?i)\bjson_[a-z_]+\({GAP}((?:(?:coalesce|ifnull){GAP}\({GAP})*)(?:(?:[a-z_][a-z0-9_]*|\{{[a-z_][a-z0-9_]*\}})\.)?(payload_json|args_json|result_json)\b"
    ))
    .unwrap();
    // A path: a literal that starts with `$`, or one that holds a placeholder (a whole path put in
    // with `format!`, `'{path}'`).
    let literal = Regex::new(r"'([^'\n]*)'").unwrap();
    let hole = Regex::new(HOLE).unwrap();
    for m in call.captures_iter(text) {
        let column = Column::of(&m[2]);
        let mut end = m.get(0).unwrap().end();
        // Past each wrapper's closing parenthesis: its fallback is no path of the call.
        for _ in m[1].matches('(') {
            end += to_close(text, end).len() + 1;
        }
        for p in literal.captures_iter(to_close(text, end)) {
            let template = &p[1];
            let paths = match hole.captures(template) {
                None if template.starts_with('$') => vec![template.to_string()],
                None => continue,
                Some(h) => {
                    let at = end + p.get(1).unwrap().start() + h.get(0).unwrap().start();
                    match placeholder_values(text, at, &h[1], src) {
                        Ok(values) => values
                            .iter()
                            .map(|v| template.replacen(&h[0], v, 1))
                            .collect(),
                        Err(why) => {
                            into.unresolved
                                .push(format!("{place}: path {template:?}: {why}"));
                            continue;
                        }
                    }
                }
            };
            for p in paths {
                if hole.is_match(&p) {
                    into.unresolved
                        .push(format!("{place}: path {p:?} keeps a placeholder"));
                    continue;
                }
                if !p.starts_with('$') {
                    into.unresolved.push(format!(
                        "{place}: path {template:?} takes {p:?}, which is not a path"
                    ));
                    continue;
                }
                let p = p.split('[').next().unwrap();
                into.paths
                    .entry((column, p.to_string()))
                    .or_default()
                    .insert(place.to_string());
            }
        }
    }
}

/// Every `.rs` and `.sql` file under `dir`, in path order.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs" || x == "sql") {
            out.push(p);
        }
    }
}

/// The text of every `.rs` and `.sql` file of `src/`, by its path from the repository's root.
fn src_texts() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    files
        .iter()
        .map(|f| {
            let text =
                std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            (f.strip_prefix(root).unwrap().display().to_string(), text)
        })
        .collect()
}

/// What the SQL of `src/` names.
fn src_names() -> Names {
    let texts = src_texts();
    let src = Src::of(texts.iter().map(|(_, t)| t.clone()).collect());
    let mut names = Names::default();
    for (place, text) in &texts {
        read(text, place, &src, &mut names);
    }
    names
}

/// Every kind `src/spec.rs` lists, of events and of the other tables' `kind` columns.
fn spec_kinds() -> BTreeSet<&'static str> {
    spec::EVENT_KINDS_CARRIED
        .iter()
        .chain(spec::EVENT_KINDS_NEW)
        .chain(spec::EVENT_KINDS_OUT_OF_FOLDER)
        .chain(spec::MESSAGE_KINDS)
        .chain(spec::PENDING_KINDS)
        .chain(spec::LAUNCH_KINDS)
        .copied()
        .collect()
}

/// The lines of what `names` names and `src/spec.rs` does not list.
fn unlisted(names: &Names) -> Vec<String> {
    let kinds = spec_kinds();
    let mut out = Vec::new();
    for (k, at) in &names.kinds {
        if !kinds.contains(k.as_str()) {
            out.push(format!(
                "kind {k:?} is not in src/spec.rs (named in {at:?})"
            ));
        }
    }
    for ((column, p), at) in &names.paths {
        let (list, paths) = column.listed();
        if !paths.contains(&p.as_str()) {
            out.push(format!("path {p:?} is not in {list} (named in {at:?})"));
        }
    }
    out
}

/// Reads one text alone, as if it were all of `src/`.
fn read_alone(text: &str, place: &str, into: &mut Names) {
    read(text, place, &Src::of(vec![text.to_string()]), into);
}

#[test]
fn sql_in_src_names_only_what_spec_rs_lists() {
    let names = src_names();
    // The reader found the SQL: a reader that finds nothing would pass anything.
    assert!(names.kinds.contains_key("run_closed"), "{names:?}");
    assert!(names.kinds.contains_key("report_done"), "{names:?}");
    assert!(names.kinds.contains_key("merge_done"), "{names:?}");
    let payload = names.of(Column::Payload);
    assert!(payload.contains(&"$.task_id"), "{names:?}");
    // prwatch's dequeue key puts a whole path into its query: both of its values are read.
    assert!(payload.contains(&"$.attempt"), "{names:?}");
    assert!(payload.contains(&"$.stay"), "{names:?}");
    let args = names.of(Column::Args);
    assert!(args.contains(&"$.task_id"), "{names:?}");
    assert!(args.contains(&"$.abandon"), "{names:?}");
    let result = names.of(Column::Result);
    assert!(result.contains(&"$.result.closed"), "{names:?}");
    assert!(
        names.unresolved.is_empty(),
        "what fills these placeholders was not found: {:#?}",
        names.unresolved
    );
    let missing = unlisted(&names);
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

/// Whether a text of `src/` other than `src/spec.rs` names `kind` as a string: `src/spec.rs` lists
/// every kind, so it cannot be the witness.
fn named_outside_spec_rs(kind: &str, texts: &[(String, String)]) -> bool {
    texts.iter().any(|(place, t)| {
        place != "src/spec.rs"
            && (t.contains(&format!("\"{kind}\"")) || t.contains(&format!("'{kind}'")))
    })
}

/// The kinds of `EVENT_KINDS_OUT_OF_FOLDER` are event kinds: each is named in `src/` outside
/// `src/spec.rs`, is listed once, in no other list of event kinds, and is not a payload field.
#[test]
fn every_kind_out_of_the_folder_is_an_event_kind_src_names() {
    let texts = src_texts();
    let mut seen = BTreeSet::new();
    for k in spec::EVENT_KINDS_OUT_OF_FOLDER {
        assert!(seen.insert(*k), "{k} is twice in EVENT_KINDS_OUT_OF_FOLDER");
        assert!(
            !spec::EVENT_KINDS_CARRIED.contains(k) && !spec::EVENT_KINDS_NEW.contains(k),
            "{k} is in EVENT_KINDS_OUT_OF_FOLDER and in a list of the folder's kinds"
        );
        assert!(
            named_outside_spec_rs(k, &texts),
            "{k} is in EVENT_KINDS_OUT_OF_FOLDER but no text of src/ but src/spec.rs names it"
        );
        assert!(
            !spec::EVENT_PAYLOAD_PATHS.contains(&format!("$.{k}").as_str()),
            "{k} is a payload field, not an event kind"
        );
    }
}

/// A kind only `src/spec.rs` names is not named in `src/`; one another file names is.
#[test]
fn a_kind_named_only_in_spec_rs_is_not_named_in_src() {
    let texts = vec![
        (
            "src/spec.rs".to_string(),
            "\"only_listed\", \"both\"".to_string(),
        ),
        ("src/daemon/x.rs".to_string(), "kind = 'both'".to_string()),
    ];
    assert!(!named_outside_spec_rs("only_listed", &texts));
    assert!(named_outside_spec_rs("both", &texts));
}

/// Each `fn close` that begins a line of `text` (bare or with a visibility), from its line to the
/// line before its closing brace at the margin, labelled `<path> fn close`, in text order. The
/// start of the text begins a line too.
fn close_fns(path: &str, text: &str) -> Vec<(String, String)> {
    let text = format!("\n{text}");
    let mut found = Vec::new();
    for head in [
        "\nfn close(",
        "\npub fn close(",
        "\npub(crate) fn close(",
        "\npub(super) fn close(",
    ] {
        for (start, _) in text.match_indices(head) {
            let len = text[start + 1..]
                .find("\n}\n")
                .unwrap_or_else(|| panic!("fn close of {path} ends"));
            found.push((start, text[start..start + 1 + len].to_string()));
        }
    }
    found.sort();
    found
        .into_iter()
        .map(|(_, body)| (format!("{path} fn close"), body))
        .collect()
}

#[test]
fn every_fn_close_that_begins_a_line_is_found() {
    let first = "pub(super) fn close(c: &C) {\n    one();\n}\n";
    let later = "use x;\n\nfn close(c: &C) {\n    two();\n}\n";
    let inner = "fn f() {\n    fn close() {}\n}\nimpl X {\n    pub fn close(&self) {}\n}\n";
    assert_eq!(
        close_fns("a.rs", first),
        [(
            "a.rs fn close".to_string(),
            "\npub(super) fn close(c: &C) {\n    one();".to_string()
        )]
    );
    assert_eq!(
        close_fns("b.rs", later),
        [(
            "b.rs fn close".to_string(),
            "\nfn close(c: &C) {\n    two();".to_string()
        )]
    );
    assert_eq!(close_fns("c.rs", &format!("{first}{later}")).len(), 2);
    assert!(close_fns("d.rs", inner).is_empty());
}

/// The SQL text of `fn close` of src/daemon/door.rs and of the `.rs` files of its module folder
/// src/daemon/door/ but tests.rs (Issue 2241), and of src/daemon/close.rs.
fn close_texts() -> Vec<(String, String)> {
    let texts = src_texts();
    let get = |p: &str| {
        texts
            .iter()
            .find(|(place, _)| place == p)
            .unwrap_or_else(|| panic!("{p} is not in src/"))
            .1
            .clone()
    };
    let mut out = close_fns("src/daemon/door.rs", &get("src/daemon/door.rs"));
    for (place, text) in &texts {
        if place.starts_with("src/daemon/door/")
            && place.ends_with(".rs")
            && Path::new(place)
                .file_name()
                .is_some_and(|n| n != "tests.rs")
        {
            out.extend(close_fns(place, text));
        }
    }
    assert!(
        !out.is_empty(),
        "src/daemon/door.rs or its folder src/daemon/door/ has fn close"
    );
    out.push((
        "src/daemon/close.rs".to_string(),
        get("src/daemon/close.rs"),
    ));
    out
}

/// A literal of a name that a run's close takes from `src/spec.rs`.
fn close_literal() -> Regex {
    Regex::new(&format!(
        r"(?i)'run_closed'|'report_done'|\bverb{GAP}(?:==|=|IN){GAP}\(?{GAP}'close'|'\$\.task_id'|'\$\.abandon'|'\$\.result\.closed'"
    ))
    .unwrap()
}

/// A run's close reads `run_closed`, `report_done` and its `close` commands through the named
/// constants of `src/spec.rs`, and the close command's `args_json` and `result_json` through the
/// accessors of `spec::close_command`: no literal of them is left in its SQL.
#[test]
fn a_runs_close_reads_its_names_through_spec_rs() {
    assert_eq!(spec::KIND_RUN_CLOSED, "run_closed");
    assert_eq!(spec::KIND_REPORT_DONE, "report_done");
    assert!(spec::EVENT_KINDS_NEW.contains(&spec::KIND_RUN_CLOSED));
    assert!(spec::MESSAGE_KINDS.contains(&spec::KIND_REPORT_DONE));
    assert_eq!(spec::close_command::VERB, spec::Verb::Close.as_str());
    assert_eq!(
        spec::close_command::task_id("c"),
        "json_extract(c.args_json, '$.task_id')"
    );
    assert_eq!(
        spec::close_command::abandon("c"),
        "json_type(c.args_json, '$.abandon')"
    );
    assert_eq!(
        spec::close_command::closed("c"),
        "json_extract(c.result_json, '$.result.closed')"
    );
    let literal = close_literal();
    for (place, text) in close_texts() {
        let left: Vec<&str> = literal.find_iter(&text).map(|m| m.as_str()).collect();
        assert!(
            left.is_empty(),
            "{place} names {left:?} as a literal, not through src/spec.rs"
        );
    }
}

#[test]
fn the_reader_finds_kinds_in_every_form() {
    let text = "const ONE: &str = \"j_kind\";\n\
                SELECT 1 FROM events e WHERE e.kind = 'a_kind' AND kind IN ('b_kind', \\\n         'c_kind') AND m.kind<>'d_kind' AND kind NOT IN ('e_kind') AND kind != 'f_kind' \
                AND kind in ('g_kind') AND KIND Not In ('h_kind') AND e2.Kind == 'i_kind' \
                AND error_kind = 'not_a_kind' AND kind = ?1 AND kind = '{ONE}'";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    let got: Vec<&str> = n.kinds.keys().map(String::as_str).collect();
    assert_eq!(
        got,
        vec![
            "a_kind", "b_kind", "c_kind", "d_kind", "e_kind", "f_kind", "g_kind", "h_kind",
            "i_kind", "j_kind"
        ]
    );
    assert!(n.unresolved.is_empty(), "{n:?}");

    // A kind placeholder nothing fills is reported, not skipped.
    let mut n = Names::default();
    read_alone(
        "format!(\"SELECT 1 FROM events WHERE kind = '{GONE}'\")",
        "here",
        &mut n,
    );
    assert!(n.kinds.is_empty(), "{n:?}");
    assert_eq!(
        n.unresolved,
        vec!["here: kind \"{GONE}\": no value of {GONE} found".to_string()]
    );
}

/// A list put into `kind IN ({...})` with `format!` is read from what fills that placeholder: a
/// `const`, a `let`, a closure's argument, or a `const` named in the `format!`'s arguments. A
/// list of the same file that fills another placeholder is not read, and a placeholder whose
/// text cannot be found is reported.
#[test]
fn the_reader_finds_kinds_of_a_list_put_in_with_format() {
    let with = "const ENDS: &str =\n    \"'g_kind', 'h_kind'\";\n\
                let ends = if queue { \"'i_kind', 'j_kind'\" } else { \"'k_kind'\" };\n\
                let newest = |kinds: &str, field: &str| format!(\"SELECT 1 FROM events WHERE kind IN ({kinds})\");\n\
                newest(\"'l_kind', 'm_kind'\", \"head\");\n\
                newest(\"'n_kind'\", \"title\");\n\
                let marks = vec![\"?\"; n].join(\",\");\n\
                let s = \"'suspended'\";\n\
                format!(\"SELECT 1 FROM runs WHERE status IN ({s})\");\n\
                format!(\"SELECT 1 FROM events WHERE e.kind IN ({ENDS}) OR kind IN ({ends}) OR kind IN ({marks})\");\n\
                format!(\"SELECT 1 FROM events WHERE kind IN ({})\n  AND x = 1\", super::door::ENDS)";
    let mut n = Names::default();
    read_alone(with, "here", &mut n);
    let got: Vec<&str> = n.kinds.keys().map(String::as_str).collect();
    assert_eq!(
        got,
        vec![
            "g_kind", "h_kind", "i_kind", "j_kind", "k_kind", "l_kind", "m_kind", "n_kind"
        ]
    );
    assert!(n.unresolved.is_empty(), "{n:?}");

    let lost = "format!(\"SELECT 1 FROM events WHERE kind IN ({gone})\")";
    let mut n = Names::default();
    read_alone(lost, "here", &mut n);
    assert_eq!(
        n.unresolved,
        vec!["here: kind IN ({gone}): no value of {gone} found".to_string()]
    );
}

#[test]
fn the_reader_finds_paths_of_every_column() {
    let text = "SELECT json_extract(payload_json, '$.one'), json_extract(e.payload_json,\n \
                '$.two.three'), json_type(NEW.payload_json, '$.four') FROM events \
                WHERE EXISTS (SELECT 1 FROM json_each(e.payload_json, '$.five[' || 1 || ']')) \
                AND json_set(payload_json, '$.six', json('[]')) AND json_extract(payload_json, ?1) \
                AND json_extract(c.args_json, '$.task_id') AND json_type(args_json, '$.abandon') \
                AND JSON_EXTRACT(C.Args_Json, '$.head') = 'x' \
                AND json_extract(result_json, '$.result.closed') \
                AND json_set(result_json, '$.result.launch', ?1) \
                AND json_extract(context_json, '$.not_read') AND json_extract(args, '$.not_read')";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(
        n.of(Column::Payload),
        vec!["$.five", "$.four", "$.one", "$.six", "$.two.three"]
    );
    assert_eq!(n.of(Column::Args), vec!["$.abandon", "$.head", "$.task_id"]);
    assert_eq!(
        n.of(Column::Result),
        vec!["$.result.closed", "$.result.launch"]
    );
    assert!(n.unresolved.is_empty(), "{n:?}");
}

/// An alias with a digit and a call and column in mixed case are read; a placeholder inside a
/// path that nothing fills is reported, not skipped.
#[test]
fn the_reader_finds_payload_paths_in_every_form() {
    let text = "SELECT json_extract(e2.payload_json, '$.seven'), \
                JSON_EXTRACT(Payload_Json, '$.eight'), json_extract(payload_json, '$.{field}')";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(n.of(Column::Payload), vec!["$.eight", "$.seven"]);
    assert_eq!(
        n.unresolved,
        vec!["here: path \"$.{field}\": no value of {field} found".to_string()]
    );
}

/// A path put together with `format!` is read with each value its placeholder takes: the
/// argument of each call of the function or closure whose parameter fills it. A call that
/// passes something else than a string or a `const` is reported.
#[test]
fn the_reader_finds_payload_paths_put_in_with_format() {
    let text = "pub(crate) fn current_pr_sql(alias: &str, field: &str) -> String {\n\
                    format!(\"SELECT json_extract(cp.payload_json, '$.{field}') FROM events cp\")\n\
                }\n\
                let a = belt::current_pr_sql(\"r\", \"repo\");\n\
                let b = current_pr_sql(\"q\", \"pr\");\n\
                const FIELD: &str = \"merge_state\";\n\
                let newest = |kinds: &str, field: &str| {\n\
                    format!(\"SELECT json_extract(payload_json, '$.{field}') FROM events WHERE kind IN ({kinds})\")\n\
                };\n\
                newest(\"'pr_read'\", \"head_oid\");\n\
                newest(\"'pr_read', 'pr_closed'\", FIELD);";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(
        n.of(Column::Payload),
        vec!["$.head_oid", "$.merge_state", "$.pr", "$.repo"]
    );
    let kinds: Vec<&str> = n.kinds.keys().map(String::as_str).collect();
    assert_eq!(kinds, vec!["pr_closed", "pr_read"]);
    assert!(n.unresolved.is_empty(), "{n:?}");

    let lost = format!("{text}\nnewest(list, name);");
    let mut n = Names::default();
    read_alone(&lost, "here", &mut n);
    assert_eq!(
        n.unresolved,
        vec![
            "here: kind IN ({kinds}): a call of newest passes list for kinds".to_string(),
            "here: path \"$.{field}\": a call of newest passes name for field".to_string(),
        ]
    );
}

/// A placeholder that stands for a whole path is read like one inside a path: from a `const`, a
/// function's argument, or a tuple `let` of a function's result (prwatch's dequeue key). One that
/// nothing fills, or whose value is not a path, is reported.
#[test]
fn the_reader_resolves_a_whole_path_put_in_with_format() {
    let text = "enum Key { Act(i64), Stay(i64) }\n\
                impl Key {\n\
                    fn column(self) -> (&'static str, i64) {\n\
                        match self {\n\
                            Key::Act(a) => (\"$.attempt\", a),\n\
                            Key::Stay(s) => (\"$.stay\", s),\n\
                        }\n\
                    }\n\
                }\n\
                fn outcomes(c: &Connection, key: Key) {\n\
                    let (path, id) = key.column();\n\
                    c.prepare(&format!(\"SELECT 1 FROM events r WHERE json_extract(r.payload_json, '{path}') = ?1\"));\n\
                }\n\
                const WHERE_TO: &str = \"$.to\";\n\
                fn to(alias: &str) -> String {\n\
                    format!(\"json_extract({alias}.args_json, '{WHERE_TO}')\")\n\
                }\n\
                fn by(field: &str) -> String {\n\
                    format!(\"SELECT json_extract(result_json, '{field}') FROM commands\")\n\
                }\n\
                let a = by(\"$.result.new\");";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(n.of(Column::Payload), vec!["$.attempt", "$.stay"]);
    assert_eq!(n.of(Column::Args), vec!["$.to"]);
    assert_eq!(n.of(Column::Result), vec!["$.result.new"]);
    assert!(n.unresolved.is_empty(), "{n:?}");

    let lost = "fn outcomes(c: &Connection) {\n\
                    c.prepare(&format!(\"SELECT json_extract(r.payload_json, '{path}') FROM events r\"));\n\
                }\n\
                fn not_a_path(c: &Connection) {\n\
                    let field = \"stay\";\n\
                    c.prepare(&format!(\"SELECT json_extract(args_json, '{field}') FROM commands\"));\n\
                }";
    let mut n = Names::default();
    read_alone(lost, "here", &mut n);
    assert!(n.paths.is_empty(), "{n:?}");
    assert_eq!(
        n.unresolved,
        vec![
            "here: path \"{path}\": no value of {path} found".to_string(),
            "here: path \"{field}\" takes \"stay\", which is not a path".to_string(),
        ]
    );
}

/// A kind or a path of any column misspelt in a query is reported, with its place; a listed one
/// is not.
#[test]
fn a_misspelt_kind_or_path_fails_and_a_listed_one_passes() {
    let mut n = Names::default();
    read_alone(
        "SELECT json_extract(payload_json, '$.stay'), json_extract(c.args_json, '$.task_id'), \
         json_extract(c.result_json, '$.result.closed') FROM events WHERE kind = 'run_closed'",
        "good.rs",
        &mut n,
    );
    assert_eq!(unlisted(&n), Vec::<String>::new());
    read_alone(
        "SELECT json_extract(payload_json, '$.sty'), json_extract(c.args_json, '$.taskid'), \
         json_extract(c.result_json, '$.result.close') FROM events WHERE kind = 'run_close'",
        "bad.rs",
        &mut n,
    );
    assert_eq!(
        unlisted(&n),
        vec![
            "kind \"run_close\" is not in src/spec.rs (named in {\"bad.rs\"})".to_string(),
            "path \"$.sty\" is not in spec::EVENT_PAYLOAD_PATHS (named in {\"bad.rs\"})"
                .to_string(),
            "path \"$.taskid\" is not in spec::COMMAND_ARGS_PATHS (named in {\"bad.rs\"})"
                .to_string(),
            "path \"$.result.close\" is not in spec::COMMAND_RESULT_PATHS (named in {\"bad.rs\"})"
                .to_string(),
        ]
    );
}

/// The close's `verb` compared with a literal is found in each of SQLite's forms.
#[test]
fn the_close_literal_is_found_with_either_equals() {
    let literal = close_literal();
    for sql in ["c.verb = 'close'", "c.verb == 'close'", "verb IN ('close')"] {
        assert!(literal.is_match(sql), "{sql}");
    }
    assert!(!literal.is_match("c.verb == ?1"));
}

/// A column read through `COALESCE` or `IFNULL` is read like the column itself; the wrapper's
/// fallback is not a path of the call.
#[test]
fn the_reader_finds_paths_of_a_wrapped_column() {
    let text = "UPDATE commands SET result_json = json_set(COALESCE(result_json, '{}'), \
                '$.error', json(?2)), args_json = json_set(ifnull( c.args_json, '$.fallback'), \
                '$.to', ?1); \
                SELECT json_extract(coalesce(ifnull(e.payload_json, '{}'), '{}'), '$.outcome')";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(n.of(Column::Result), vec!["$.error"]);
    assert_eq!(n.of(Column::Args), vec!["$.to"]);
    assert_eq!(n.of(Column::Payload), vec!["$.outcome"]);
    assert!(n.unresolved.is_empty(), "{n:?}");
}

/// Only the tuples a function returns fill a tuple `let`: another call of the same size adds no
/// value, and a returned value the reader cannot read is reported.
#[test]
fn the_reader_takes_a_tuple_let_only_from_what_is_returned() {
    let user = "fn outcomes(c: &Connection, key: Key) {\n\
                    let (path, id) = key.column();\n\
                    c.prepare(&format!(\"SELECT json_extract(r.payload_json, '{path}') FROM events r\"));\n\
                }\n";
    let returned = "fn column(self) -> (&'static str, i64) {\n\
                        let a = log(\"$.unrelated\", 1);\n\
                        // A comment, with (a, b).\n\
                        match self {\n\
                            Key::Act(a) => { (\"$.attempt\", pick(a, \"x\")) }\n\
                            Key::Stay(s) => if s > 0 { (\"$.stay\", s) } else { (\"$.held\", s) },\n\
                        }\n\
                    }";
    let mut n = Names::default();
    read_alone(&format!("{user}{returned}"), "here", &mut n);
    assert_eq!(n.of(Column::Payload), vec!["$.attempt", "$.held", "$.stay"]);
    assert!(n.unresolved.is_empty(), "{n:?}");

    for (body, why) in [
        (
            "match self { Key::Act(a) => (\"$.attempt\", a), Key::Stay(s) => (name(s), s) }",
            "returns name(s), not a string or a const",
        ),
        (
            "match self { Key::Act(a) => (\"$.attempt\", a), Key::Stay(s) => other(s) }",
            "\"other(s)\" is not a tuple",
        ),
        (
            "if self.0 { return other(); } (\"$.attempt\", 1)",
            "has a `return`",
        ),
    ] {
        let text = format!("{user}fn column(self) -> (&'static str, i64) {{ {body} }}");
        let mut n = Names::default();
        read_alone(&text, "here", &mut n);
        assert!(n.paths.is_empty(), "{n:?}");
        assert_eq!(
            n.unresolved,
            vec![format!(
                "here: path \"{{path}}\": {{path}}: fn column: {why}"
            )]
        );
    }
}

/// A `format!`'s own `name = value` fills the placeholder, not a `const` of that name.
#[test]
fn the_reader_reads_a_named_argument_before_a_const() {
    let text = "const FIELD: &str = \"$.stay\";\n\
                const ENDS: &str = \"run_closed\";\n\
                format!(\"SELECT json_extract(payload_json, '{FIELD}') FROM events \\\n\
                WHERE kind = '{ENDS}'\", FIELD = \"$.sty\", ENDS = \"run_close\");\n\
                format!(\"SELECT json_extract(args_json, '{FIELD}')\");";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    assert_eq!(n.of(Column::Payload), vec!["$.sty"]);
    assert_eq!(n.of(Column::Args), vec!["$.stay"]);
    let kinds: Vec<&str> = n.kinds.keys().map(String::as_str).collect();
    assert_eq!(kinds, vec!["run_close"]);
    assert!(n.unresolved.is_empty(), "{n:?}");

    let computed = "const FIELD: &str = \"$.stay\";\n\
                    format!(\"SELECT json_extract(args_json, '{FIELD}')\", FIELD = field());";
    let mut n = Names::default();
    read_alone(computed, "here", &mut n);
    assert!(n.paths.is_empty(), "{n:?}");
    assert_eq!(
        n.unresolved,
        vec!["here: path \"{FIELD}\": {FIELD} takes field(), not a string or a const".to_string()]
    );
}
