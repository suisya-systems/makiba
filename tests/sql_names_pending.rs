//! A pending entry's kinds, states and context fields are named in `src/spec.rs`, the SQL of
//! `src/` names only those, and Rust reads `context_json` through `makiba::pending` (Issue 962,
//! docs/design/record-names.md section 4 step 3).
//!
//! Every `.rs` file under `src/` is read as Rust string literals and every `.sql` file as text,
//! each cut into statements at `;`. In a statement that names the table `pending` (after `FROM`,
//! `JOIN`, `UPDATE` or `INTO`):
//! - a literal compared with pending's `status` or `kind` (written with pending's alias, or bare
//!   when the statement names no other table), and the literal an `INSERT INTO pending (...)
//!   VALUES (...)` gives those columns, must be in `spec::PENDING_STATES` or `spec::PENDING_KINDS`.
//!
//! In every statement, the first field of each `'$...'` path inside a `json_*` call on
//! `context_json` must be in `spec::PENDING_CONTEXT_FIELDS`. A statement that selects the bare
//! `context_json` column must be read in a Rust function that names `PendingContext`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use makiba::pending::PendingContext;
use makiba::spec;
use regex::Regex;

/// What the SQL of a text names, each with the places that name it.
#[derive(Default, Debug)]
struct Found {
    kinds: BTreeMap<String, BTreeSet<String>>,
    states: BTreeMap<String, BTreeSet<String>>,
    fields: BTreeMap<String, BTreeSet<String>>,
    /// A path whose field could not be read (a `format!` placeholder).
    unresolved: Vec<String>,
    /// A bare `context_json` read in a Rust function that does not name `PendingContext`.
    unaccessed: Vec<String>,
}

/// The regex of `pattern`, compiled once: the reader runs on every string literal of `src/`.
fn re(pattern: &'static str) -> &'static Regex {
    static CACHE: LazyLock<Mutex<HashMap<&'static str, &'static Regex>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    CACHE
        .lock()
        .unwrap()
        .entry(pattern)
        .or_insert_with(|| Box::leak(Box::new(Regex::new(pattern).unwrap())))
}

fn add(map: &mut BTreeMap<String, BTreeSet<String>>, name: &str, place: &str) {
    map.entry(name.to_string())
        .or_default()
        .insert(place.to_string());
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

/// `text` split at its top-level commas: a comma inside quotes or parentheses does not split.
fn split_top(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, false, 0);
    for (i, c) in text.char_indices() {
        match c {
            '\'' => quote = !quote,
            '(' if !quote => depth += 1,
            ')' if !quote => depth -= 1,
            ',' if !quote && depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// The string literals of a Rust text: (byte offset of the literal, its text). Comments and
/// char literals are passed over; a raw string is read to its closing `"#...`; the escape `\` at
/// a line's end (a line continuation) reads as a blank.
fn rust_strings(text: &str) -> Vec<(usize, String)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => i = block_comment_end(b, i),
            b'\'' => {
                // A char literal ('x', '\'', '"'), else a lifetime.
                if b.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < b.len() && b[i] != b'\'' {
                        i += 1;
                    }
                    i += 1;
                } else if b.get(i + 2) == Some(&b'\'') {
                    i += 3;
                } else {
                    i += 1;
                }
            }
            b'r' if (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let mut j = i + 1;
                let mut hashes = 0;
                while b.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if b.get(j) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let start = j + 1;
                let end = text[start..].find(&close).map_or(b.len(), |e| start + e);
                out.push((i, text[start..end].to_string()));
                i = end + close.len();
            }
            b'"' => {
                let start = i + 1;
                let mut j = start;
                let mut s = String::new();
                while j < b.len() && b[j] != b'"' {
                    if b[j] == b'\\' && j + 1 < b.len() {
                        if b[j + 1] == b'\n' {
                            s.push(' ');
                        } else {
                            s.push_str(&text[j..j + 2]);
                        }
                        j += 2;
                        continue;
                    }
                    let c = text[j..].chars().next().unwrap();
                    s.push(c);
                    j += c.len_utf8();
                }
                out.push((i, s));
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// The byte after the block comment that opens at byte `at` of `b`, block comments nesting as
/// in Rust; the text's end when it is not closed.
fn block_comment_end(b: &[u8], at: usize) -> usize {
    let (mut i, mut depth) = (at + 2, 1);
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    b.len()
}

/// A Rust text with its `//` and `/* */` comments left out. String and char literals are kept
/// whole, so a comment mark inside one is not read as a comment.
fn without_comments(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = block_comment_end(b, i);
                continue;
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
            }
            b'r' if (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let mut j = i + 1;
                while b.get(j) == Some(&b'#') {
                    j += 1;
                }
                if b.get(j) != Some(&b'"') {
                    i += 1;
                } else {
                    let close = format!("\"{}", "#".repeat(j - i - 1));
                    i = text[j + 1..]
                        .find(&close)
                        .map_or(b.len(), |e| j + 1 + e + close.len());
                }
            }
            b'\'' => {
                // A char literal ('x', '\'', '"'), else a lifetime.
                if b.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < b.len() && b[i] != b'\'' {
                        i += 1;
                    }
                    i = (i + 1).min(b.len());
                } else {
                    let c = text[i + 1..].chars().next().map_or(0, char::len_utf8);
                    i += if c > 0 && b.get(i + 1 + c) == Some(&b'\'') {
                        c + 2
                    } else {
                        1
                    };
                }
            }
            _ => i += text[i..].chars().next().unwrap().len_utf8(),
        }
        i = i.min(b.len());
        out.push_str(&text[start..i]);
    }
    out
}

/// The `const NAME: &str = "...";` items of every text, by name.
fn consts_of(texts: &[(String, String)]) -> BTreeMap<String, String> {
    let c = re(r#"\bconst\s+([A-Z_][A-Z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;"#);
    let mut out = BTreeMap::new();
    for (_, t) in texts {
        for m in c.captures_iter(t) {
            out.insert(m[1].to_string(), m[2].to_string());
        }
    }
    out
}

/// A string with each `{NAME}` that names a `const` of `consts` replaced by the const's text, so
/// a fragment put into a query with `format!` is read in the query's statement.
fn with_consts(s: &str, consts: &BTreeMap<String, String>) -> String {
    let hole = re(r"\{([A-Z_][A-Z0-9_]*)\}");
    hole.replace_all(s, |c: &regex::Captures| {
        consts
            .get(&c[1])
            .cloned()
            .unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

/// The SQL words that may follow a table's name and are not its alias.
const NOT_ALIAS: &[&str] = &[
    "where",
    "set",
    "join",
    "left",
    "inner",
    "cross",
    "outer",
    "on",
    "order",
    "group",
    "limit",
    "values",
    "using",
    "and",
    "or",
    "select",
    "default",
    "as",
    "union",
    "natural",
    "returning",
    "having",
    "window",
    "except",
    "intersect",
];

/// The tables a statement names, with each alias (the name itself when it has none).
fn tables(stmt: &str) -> Vec<(String, String)> {
    let t = re(
        r"(?i)\b(FROM|JOIN|UPDATE|INTO)\s+([a-z_][a-z0-9_]*)\b(?:\s+(?:AS\s+)?([a-z_][a-z0-9_]*)\b)?",
    );
    // A name followed by `(` after FROM or JOIN is a function (`json_each(...)`); after INTO it
    // is the table and its columns.
    t.captures_iter(stmt)
        .filter(|c| {
            c[1].eq_ignore_ascii_case("INTO")
                || !stmt[c.get(2).unwrap().end()..]
                    .trim_start()
                    .starts_with('(')
        })
        .map(|c| {
            let name = c[2].to_lowercase();
            let alias = c
                .get(3)
                .map(|a| a.as_str().to_lowercase())
                .filter(|a| !NOT_ALIAS.contains(&a.as_str()))
                .unwrap_or_else(|| name.clone());
            (name, alias)
        })
        .collect()
}

/// A Rust text split at its top-level commas: a comma inside a string or brackets does not split.
fn split_rust(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut esc, mut start) = (0i32, false, false, 0);
    for (i, c) in text.char_indices() {
        if quote {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => quote = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quote = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// The bodies of the top-level `{ ... }` blocks of a Rust text.
fn blocks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut esc, mut open) = (0i32, false, false, 0);
    for (i, c) in text.char_indices() {
        if quote {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => quote = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quote = true,
            '{' => {
                if depth == 0 {
                    open = i + 1;
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    out.push(&text[open..i]);
                }
            }
            _ => {}
        }
    }
    out
}

/// The text of a Rust expression that is one string literal, else `None`.
fn string_literal(expr: &str) -> Option<String> {
    let e = expr.trim();
    let strings = rust_strings(e);
    match strings.as_slice() {
        [(0, s)] if e.starts_with('"') && e.ends_with('"') && e.len() == s.len() + 2 => {
            Some(s.clone())
        }
        _ => None,
    }
}

/// Every value a `{name}` placeholder may take in `func`, the Rust function around the query:
/// read from each `let name = ...;` or `let (.., name, ..) = ...;` there. The expression is a
/// string literal, a tuple of them, or an `if` whose every branch is one; any other branch, or
/// no `let` at all, gives `None`, so a value that cannot be read is never passed over.
fn let_values(func: &str, name: &str) -> Option<Vec<String>> {
    let bind = re(r"\blet\s+(?:mut\s+)?([a-z_][a-z0-9_]*|\([^)]*\))\s*(?::[^=;]*)?=");
    let mut out = Vec::new();
    for m in bind.captures_iter(func) {
        let pattern = &m[1];
        let index = if pattern == name {
            None
        } else if pattern.starts_with('(') {
            let items: Vec<String> = pattern[1..pattern.len() - 1]
                .split(',')
                .map(|i| i.trim().trim_start_matches("mut ").trim().to_string())
                .collect();
            match items.iter().position(|i| i == name) {
                Some(i) => Some(i),
                None => continue,
            }
        } else {
            continue;
        };
        let rest = &func[m.get(0).unwrap().end()..];
        let (mut depth, mut quote, mut esc, mut end) = (0i32, false, false, rest.len());
        for (i, c) in rest.char_indices() {
            if quote {
                match c {
                    _ if esc => esc = false,
                    '\\' => esc = true,
                    '"' => quote = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => quote = true,
                '(' | '{' | '[' => depth += 1,
                ')' | '}' | ']' => depth -= 1,
                ';' if depth == 0 => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let expr = rest[..end].trim();
        let bodies = if expr.starts_with("if ") {
            blocks(expr)
        } else {
            vec![expr]
        };
        if bodies.is_empty() {
            return None;
        }
        for body in bodies {
            let body = body.trim();
            let value = match index {
                None => string_literal(body)?,
                Some(i) => {
                    let inner = body.strip_prefix('(')?.strip_suffix(')')?;
                    string_literal(split_rust(inner).get(i)?)?
                }
            };
            out.push(value);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Reads one SQL statement, recording `place` for each name it finds. `func` is the Rust function
/// around a string literal, where a `{name}` placeholder is resolved.
fn read_statement(stmt: &str, place: &str, func: Option<&str>, into: &mut Found) {
    let lower = stmt.to_ascii_lowercase();
    if !lower.contains("pending") && !lower.contains("context_json") {
        return;
    }
    read_paths(stmt, place, into);
    let tables = tables(stmt);
    let pending: BTreeSet<String> = tables
        .iter()
        .filter(|(n, _)| n == "pending")
        .flat_map(|(n, a)| [n.clone(), a.clone()])
        .collect();
    let named = re(r"(?i)\b(?:FROM|JOIN|UPDATE|INTO)\s+pending\b");
    if !named.is_match(stmt) {
        return;
    }
    let only_pending = tables.iter().all(|(n, _)| n == "pending");
    let cmp = re(
        r"(?i)\b(?:([a-z_][a-z0-9_]*)\.)?(status|kind)\s*(?:==|=|<>|!=|NOT\s+IN|IN)\s*(\(?\s*'[^']*'(?:\s*,\s*'[^']*')*)",
    );
    let lit = re(r"'([^']*)'");
    for c in cmp.captures_iter(stmt) {
        let of_pending = match c.get(1) {
            Some(q) => pending.contains(&q.as_str().to_lowercase()),
            None => only_pending,
        };
        if !of_pending {
            continue;
        }
        let map = if c[2].eq_ignore_ascii_case("status") {
            &mut into.states
        } else {
            &mut into.kinds
        };
        for l in lit.captures_iter(&c[3]) {
            // `'{name}'` is a placeholder, read below.
            if !l[1].contains('{') {
                add(map, &l[1], place);
            }
        }
    }
    // A list or a literal put into the comparison with `format!` (`status IN {from}`): read from
    // the `let` that binds it; a placeholder whose values cannot be read fails.
    // A quoted literal is read whole (`''` is an escaped quote in it), so text beside the
    // placeholder inside the quotes is part of the value.
    let hole = re(
        r"(?i)\b(?:([a-z_][a-z0-9_]*)\.)?(status|kind)\s*(?:==|=|<>|!=|NOT\s+IN|IN)\s*\(?\s*(?:'((?:[^']|'')*)'|\{([A-Za-z0-9_]*)\})",
    );
    let placeholder = re(r"\{([A-Za-z0-9_]*)\}");
    let list = re(r"^\s*\(?\s*'[^']*'(?:\s*,\s*'[^']*')*\s*\)?\s*$");
    for c in hole.captures_iter(stmt) {
        let of_pending = match c.get(1) {
            Some(q) => pending.contains(&q.as_str().to_lowercase()),
            None => only_pending,
        };
        if !of_pending {
            continue;
        }
        // Quoted: (text before the placeholder, its name, text after it, whether the rest of
        // the literal can be read); a literal with no placeholder was read above.
        let (quoted, name, readable) = match (c.get(3), c.get(4)) {
            (Some(lit), _) => {
                let lit = lit.as_str();
                let Some(p) = placeholder.captures(lit) else {
                    continue;
                };
                let whole = p.get(0).unwrap();
                let (before, after) = (&lit[..whole.start()], &lit[whole.end()..]);
                let readable = !lit.contains('\'') && !before.contains('{') && !after.contains('{');
                (
                    Some((before.to_string(), after.to_string())),
                    p[1].to_string(),
                    readable,
                )
            }
            (None, Some(n)) => (None, n.as_str().to_string(), true),
            (None, None) => continue,
        };
        let name = name.as_str();
        let values = match func {
            Some(f) if readable && !name.is_empty() => let_values(f, name),
            _ => None,
        };
        // Inside quotes a value is the name itself, with the text beside it; bare, it is a
        // quoted literal or list.
        let names: Option<Vec<String>> = values.and_then(|vs| {
            vs.iter()
                .map(|v| {
                    if let Some((before, after)) = &quoted {
                        (!v.contains('\'')).then(|| vec![format!("{before}{v}{after}")])
                    } else if list.is_match(v) {
                        Some(lit.captures_iter(v).map(|l| l[1].to_string()).collect())
                    } else {
                        None
                    }
                })
                .collect::<Option<Vec<Vec<String>>>>()
                .map(|n| n.concat())
        });
        let Some(names) = names else {
            into.unresolved.push(format!(
                "{place}: {} compared with {{{name}}}, whose values could not all be read",
                &c[2]
            ));
            continue;
        };
        let map = if c[2].eq_ignore_ascii_case("status") {
            &mut into.states
        } else {
            &mut into.kinds
        };
        for n in names {
            add(map, &n, place);
        }
    }
    // INSERT INTO pending (columns) VALUES (values): each literal by its column.
    let insert = re(r"(?i)\bINSERT\s+INTO\s+pending\s*\(([^)]*)\)\s*VALUES\s*\(");
    if let Some(m) = insert.captures(stmt) {
        let cols: Vec<String> = m[1].split(',').map(|c| c.trim().to_lowercase()).collect();
        let vals = split_top(to_close(stmt, m.get(0).unwrap().end()));
        for (col, val) in cols.iter().zip(vals) {
            let val = val.trim();
            if !(val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'')) {
                continue;
            }
            let v = &val[1..val.len() - 1];
            match col.as_str() {
                "status" => add(&mut into.states, v, place),
                "kind" => add(&mut into.kinds, v, place),
                _ => {}
            }
        }
    }
}

/// Reads the first field of each `'$...'` path of a `json_*` call on `context_json`.
fn read_paths(stmt: &str, place: &str, into: &mut Found) {
    let call = re(r"(?i)\bjson_[a-z_]+\(\s*(?:[a-z_][a-z0-9_]*\.)?context_json\b");
    let path = re(r"'(\$[^']*)'");
    for m in call.find_iter(stmt) {
        for p in path.captures_iter(to_close(stmt, m.end())) {
            let p = &p[1];
            if p.contains('{') {
                into.unresolved
                    .push(format!("{place}: path {p:?} keeps a placeholder"));
                continue;
            }
            // `$` alone or `$[...]` (an array's own element) names no field.
            let Some(rest) = p.strip_prefix("$.") else {
                continue;
            };
            let field = rest.split(['.', '[']).next().unwrap();
            add(&mut into.fields, field, place);
        }
    }
}

/// The position in its `SELECT` list of the bare `context_json` column a statement selects:
/// between a `SELECT` and its `FROM`, outside every `json_*` call. `None` when it selects none.
fn bare_context_column(stmt: &str) -> Option<usize> {
    let call = re(r"(?i)\bjson_[a-z_]+\(");
    let mut plain = String::new();
    let mut at = 0;
    for m in call.find_iter(stmt) {
        if m.start() < at {
            continue;
        }
        plain.push_str(&stmt[at..m.start()]);
        at = m.end() + to_close(stmt, m.end()).len() + 1;
        at = at.min(stmt.len());
    }
    plain.push_str(&stmt[at.min(stmt.len())..]);
    let sel = re(r"(?is)\bSELECT\b(.*?)\bFROM\b");
    let col = re(r"(?i)\bcontext_json\b");
    sel.captures_iter(&plain).find_map(|c| {
        split_top(c.get(1).unwrap().as_str())
            .iter()
            .position(|item| col.is_match(item))
    })
}

/// Whether the Rust after a query that selects `context_json` as column `column`, to the end of
/// its function and with comments left out, reads that column through `PendingContext`: as
/// `get::<_, PendingContext>(column)`, or with `PendingContext::parse` or `lossy` and no other
/// `from_str`.
fn reads_through_accessor(after: &str, column: usize) -> bool {
    let code: String = without_comments(after).split_whitespace().collect();
    if code.contains(&format!("get::<_,PendingContext>({column})")) {
        return true;
    }
    (code.contains("PendingContext::parse(") || code.contains("PendingContext::lossy("))
        && !code.contains("from_str(")
}

/// The Rust function around byte `at` of `text`, from the `fn` before it to the next `fn`, as
/// (its start, its end).
fn function_around(text: &str, at: usize) -> (usize, usize) {
    let f = re(r"\bfn\s+[a-z_][a-z0-9_]*");
    let start = f.find_iter(&text[..at]).last().map_or(0, |m| m.start());
    let end = f.find(&text[at..]).map_or(text.len(), |m| at + m.start());
    (start, end)
}

/// Reads a whole file: a `.sql` file's text, or a `.rs` file's string literals, each cut into
/// statements at `;`.
fn read_file(path: &str, text: &str, consts: &BTreeMap<String, String>, into: &mut Found) {
    let line = |at: usize| text[..at].matches('\n').count() + 1;
    if path.ends_with(".sql") {
        let mut at = 0;
        for stmt in text.split(';') {
            read_statement(stmt, &format!("{path}:{}", line(at)), None, into);
            at += stmt.len() + 1;
        }
        return;
    }
    let strings = rust_strings(text);
    let sql = re(r"(?i)\b(?:SELECT|INSERT|UPDATE|DELETE)\b");
    for (k, (at, s)) in strings.iter().enumerate() {
        let at = *at;
        let s = with_consts(s, consts);
        let lower = s.to_ascii_lowercase();
        if !lower.contains("pending") && !lower.contains("context_json") {
            continue;
        }
        let place = format!("{path}:{}", line(at));
        let (start, end) = function_around(text, at);
        for stmt in s.split(';') {
            read_statement(stmt, &place, Some(&text[start..end]), into);
            if path == "src/pending.rs" || !stmt.contains("context_json") {
                continue;
            }
            // The Rust that reads this query's rows: up to the next query or the function's end.
            let next = strings[k + 1..]
                .iter()
                .find(|(_, t)| sql.is_match(t))
                .map_or(end, |(n, _)| (*n).min(end));
            if let Some(column) = bare_context_column(stmt)
                && !reads_through_accessor(&text[at..next], column)
            {
                into.unaccessed.push(place.clone());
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
fn src_found() -> Found {
    let texts = src_texts();
    let consts = consts_of(&texts);
    let mut found = Found::default();
    for (path, text) in &texts {
        read_file(path, text, &consts, &mut found);
    }
    found
}

/// Each name `found` holds that the lists of `src/spec.rs` do not, with its places.
fn unlisted(found: &Found) -> Vec<String> {
    let mut out = Vec::new();
    let mut check = |what: &str, map: &BTreeMap<String, BTreeSet<String>>, list: &[&str]| {
        for (name, places) in map {
            if !list.contains(&name.as_str()) {
                out.push(format!(
                    "{what} {name:?} is not in src/spec.rs: {}",
                    places.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
    };
    check("pending kind", &found.kinds, spec::PENDING_KINDS);
    check("pending state", &found.states, spec::PENDING_STATES);
    check("context field", &found.fields, spec::PENDING_CONTEXT_FIELDS);
    out
}

/// Reads one Rust text alone, as if it were all of `src/`.
fn read_alone(text: &str) -> Found {
    let texts = vec![("src/x.rs".to_string(), text.to_string())];
    let consts = consts_of(&texts);
    let mut found = Found::default();
    read_file("src/x.rs", text, &consts, &mut found);
    found
}

fn keys(map: &BTreeMap<String, BTreeSet<String>>) -> Vec<&str> {
    map.keys().map(String::as_str).collect()
}

#[test]
fn sql_in_src_names_only_the_pending_names_spec_rs_lists() {
    let found = src_found();
    // The reader found the SQL: a reader that finds nothing would pass anything.
    for k in ["question", "prompt", "merge"] {
        assert!(found.kinds.contains_key(k), "{k}: {:?}", found.kinds);
    }
    for s in ["open", "escalated", "answered", "withdrawn"] {
        assert!(found.states.contains_key(s), "{s}: {:?}", found.states);
    }
    for f in ["stop_line", "range_id", "text_sum", "withdrawn_by"] {
        assert!(found.fields.contains_key(f), "{f}: {:?}", found.fields);
    }
    assert!(
        found.unresolved.is_empty(),
        "these paths could not be read: {:?}",
        found.unresolved
    );
    let missing = unlisted(&found);
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

#[test]
fn rust_reads_a_bare_context_json_through_pending_context() {
    let found = src_found();
    assert!(
        found.unaccessed.is_empty(),
        "these SQL texts select context_json in a function that does not read it through \
         makiba::pending::PendingContext: {:?}",
        found.unaccessed
    );
}

/// The list of a `CHECK (column IN (...))` in the newest schema file that makes the table
/// `pending`.
fn schema_check(column: &str) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db");
    let make = re(r"(?i)CREATE\s+TABLE\s+pending(?:_v\d+)?\s*\(");
    let mut newest: Option<(u32, String)> = None;
    for e in std::fs::read_dir(&root).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let Some(v) = name
            .strip_prefix("schema_v")
            .and_then(|r| r.strip_suffix(".sql"))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let text = std::fs::read_to_string(&p).unwrap();
        if let Some(m) = make.find(&text)
            && newest.as_ref().is_none_or(|(n, _)| v > *n)
        {
            newest = Some((v, to_close(&text, m.end()).to_string()));
        }
    }
    let (_, table) = newest.expect("a schema file makes the table pending");
    let check = Regex::new(&format!(r"(?i)CHECK\s*\(\s*{column}\s+IN\s*\(([^)]*)\)")).unwrap();
    let list = &check.captures(&table).expect("the CHECK of the column")[1];
    re(r"'([^']*)'")
        .captures_iter(list)
        .map(|c| c[1].to_string())
        .collect()
}

#[test]
fn the_kinds_and_states_are_the_schema_s() {
    let mut kinds: Vec<String> = spec::PENDING_KINDS.iter().map(|s| s.to_string()).collect();
    let mut want = schema_check("kind");
    kinds.sort();
    want.sort();
    assert_eq!(kinds, want);
    let mut states: Vec<String> = spec::PENDING_STATES.iter().map(|s| s.to_string()).collect();
    let mut want = schema_check("status");
    states.sort();
    want.sort();
    assert_eq!(states, want);
    for k in [
        spec::PENDING_QUESTION,
        spec::PENDING_PROMPT,
        spec::PENDING_MERGE,
    ] {
        assert!(spec::PENDING_KINDS.contains(&k), "{k}");
    }
    for s in [
        spec::PENDING_OPEN,
        spec::PENDING_ESCALATED,
        spec::PENDING_ANSWERED,
        spec::PENDING_WITHDRAWN,
    ] {
        assert!(spec::PENDING_STATES.contains(&s), "{s}");
    }
}

#[test]
fn every_context_field_is_read_and_listed_once() {
    let found = src_found();
    let mut seen = BTreeSet::new();
    for f in spec::PENDING_CONTEXT_FIELDS {
        assert!(seen.insert(*f), "{f} is twice in PENDING_CONTEXT_FIELDS");
        assert!(
            found.fields.contains_key(*f) || PendingContext::FIELDS.contains(f),
            "{f} is in PENDING_CONTEXT_FIELDS but neither SQL in src/ nor PendingContext reads it"
        );
    }
    for f in PendingContext::FIELDS {
        assert!(
            spec::PENDING_CONTEXT_FIELDS.contains(f),
            "PendingContext reads {f}, which PENDING_CONTEXT_FIELDS does not list"
        );
    }
}

#[test]
fn the_accessor_reads_what_the_column_holds() {
    let c = PendingContext::parse(
        r#"{"repo":"o/r","pr":7,"head":"abc","method":"squash","text_sum":"s","text":"t",
            "approval":"a","requested_by":"secretary","warnings":["w",1],"tests":["t.rs"],
            "helpers":[],"why":"y","stop_line":"tests","range_id":57,"to":["x"]}"#,
    )
    .unwrap();
    assert_eq!(c.repo(), Some("o/r"));
    assert_eq!(c.pr(), Some(7));
    assert_eq!(c.pr_text(), "7");
    assert_eq!(c.approval_raw(), &serde_json::json!("a"));
    assert_eq!(c.head(), Some("abc"));
    assert_eq!(c.method(), Some("squash"));
    assert_eq!(c.text_sum(), Some("s"));
    assert_eq!(c.text(), Some("t"));
    assert_eq!(c.approval(), Some("a"));
    assert_eq!(c.requested_by(), Some("secretary"));
    assert_eq!(c.warnings(), vec!["w".to_string()]);
    assert_eq!(c.tests(), Some(vec!["t.rs".to_string()]));
    assert_eq!(c.helpers(), Some(vec![]));
    assert_eq!(c.part("why"), Some("y"));
    assert_eq!(c.part("repo"), None);
    assert_eq!(c.shown("stop_line"), Some(&serde_json::json!("tests")));
    assert_eq!(c.shown("range_id"), Some(&serde_json::json!(57)));
    assert_eq!(c.shown("to"), None);
    // An unreadable text: parse says why, lossy reads null and every getter gives None.
    assert!(PendingContext::parse("{").is_err());
    let lossy = PendingContext::lossy("{");
    assert!(lossy.value().is_null());
    assert_eq!(lossy.head(), None);
    assert_eq!(lossy.pr_text(), "null");
    // A field of another type: the getters give None, the raw forms keep the JSON as it is.
    let odd = PendingContext::parse(r#"{"pr":"5","approval":3}"#).unwrap();
    assert_eq!(odd.pr(), None);
    assert_eq!(odd.pr_text(), "\"5\"");
    assert_eq!(odd.approval(), None);
    assert_eq!(odd.approval_raw(), &serde_json::json!(3));
}

#[test]
fn the_reader_finds_states_kinds_and_fields_in_every_form() {
    let text = r#"
const FRAG: &str = "(p.kind = 'frag_kind' OR p.prompt_text IS NOT NULL)";
fn a() {
    c.execute("UPDATE pending SET status = 'set_state' WHERE id = ?1 AND kind = 'bare_kind' \
               AND status IN ('in_state', 'in_state2')", []);
    c.query("SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE p.status NOT IN ('q_state') AND r.status = 'runs_state' AND p.kind != 'q_kind'
               AND {FRAG}
               AND json_extract(p.context_json, '$.f_one') = 'x'
               AND json_type(context_json, '$.f_two.inner') = 'array'", []);
    c.execute("INSERT INTO pending (run_id, kind, question, context_json, status)
               VALUES ((SELECT id FROM runs WHERE status = 'sub_state'), 'ins_kind', ?1,
                       json_set(context_json, '$.f_three[0]', json_insert('[]', '$[#]', 1)),
                       'ins_state')", []);
    c.query("SELECT kind FROM events WHERE kind = 'event_kind' AND status = 'other_state'", []);
    let s = '"'; // a char literal does not open a string
    /* nested /* comments */ c.execute("UPDATE pending SET status = 'commented_state'", []); */
}
"#;
    let f = read_alone(text);
    assert_eq!(
        keys(&f.states),
        vec!["in_state", "in_state2", "ins_state", "q_state", "set_state"]
    );
    assert_eq!(
        keys(&f.kinds),
        vec!["bare_kind", "frag_kind", "ins_kind", "q_kind"]
    );
    assert_eq!(keys(&f.fields), vec!["f_one", "f_three", "f_two"]);
    assert!(f.unresolved.is_empty(), "{:?}", f.unresolved);
}

#[test]
fn a_misspelt_name_fails_and_a_listed_one_passes() {
    let bad = read_alone(
        r#"fn a() { c.execute("UPDATE pending SET status = 'withdrawen' \
           WHERE kind = 'questoin' AND json_extract(context_json, '$.stopline') = 'x'", []); }"#,
    );
    let missing = unlisted(&bad);
    assert_eq!(missing.len(), 3, "{missing:?}");
    let good = read_alone(
        r#"fn a() { c.execute("UPDATE pending SET status = 'withdrawn' \
           WHERE kind = 'question' AND json_extract(context_json, '$.stop_line') = 'x'", []); }"#,
    );
    assert!(unlisted(&good).is_empty(), "{:?}", unlisted(&good));
    // A list put into a pending comparison with format!: read from its let; one not found fails.
    let from_let = read_alone(
        r#"fn a() {
    let (to, from) = if x { ("escalated", "('open')") } else { ("withdrawn", "('opne','escalated')") };
    c.execute(&format!("UPDATE pending SET status = ?1 WHERE id = ?2 AND status IN {from}"), [to]);
}"#,
    );
    assert_eq!(keys(&from_let.states), vec!["escalated", "open", "opne"]);
    assert_eq!(unlisted(&from_let).len(), 1, "{:?}", unlisted(&from_let));
    // One branch the reader cannot read: the placeholder fails, though the other names `open`.
    let partial = read_alone(
        r#"fn a(other: &str) {
    let from = if flag { "('open')" } else { other };
    c.execute(&format!("UPDATE pending SET status = 'withdrawn' WHERE status IN {from}"), []);
}"#,
    );
    assert_eq!(partial.unresolved.len(), 1, "{:?}", partial.unresolved);
    // A name put inside quotes is the value itself.
    let scalar = read_alone(
        r#"fn a() {
    let state = "open";
    c.execute(&format!("UPDATE pending SET status = 'answered' WHERE status = '{state}'"), []);
}"#,
    );
    assert_eq!(keys(&scalar.states), vec!["answered", "open"]);
    assert!(scalar.unresolved.is_empty(), "{:?}", scalar.unresolved);
    // Text beside the name inside the quotes is part of the value.
    let suffix = read_alone(
        r#"fn a() {
    let state = "open";
    c.execute(&format!("UPDATE pending SET status = 'answered' WHERE status = '{state}x'"), []);
}"#,
    );
    assert_eq!(keys(&suffix.states), vec!["answered", "openx"]);
    assert!(suffix.unresolved.is_empty(), "{:?}", suffix.unresolved);
    assert_eq!(unlisted(&suffix).len(), 1, "{:?}", unlisted(&suffix));
    let prefix = read_alone(
        r#"fn a() {
    let state = "open";
    c.execute(&format!("UPDATE pending SET status = 'answered' WHERE status = 'x{state}'"), []);
}"#,
    );
    assert_eq!(keys(&prefix.states), vec!["answered", "xopen"]);
    assert!(prefix.unresolved.is_empty(), "{:?}", prefix.unresolved);
    // A second placeholder, or an escaped quote, in the literal: its value is not read.
    let two = read_alone(
        r#"fn a() {
    let a = "op";
    let b = "en";
    c.execute(&format!("UPDATE pending SET status = 'answered' WHERE status = '{a}{b}'"), []);
}"#,
    );
    assert_eq!(two.unresolved.len(), 1, "{:?}", two.unresolved);
    let escaped = read_alone(
        r#"fn a() {
    let state = "open";
    c.execute(&format!("UPDATE pending SET status = 'answered' WHERE status = '{state}''x'"), []);
}"#,
    );
    assert_eq!(escaped.unresolved.len(), 1, "{:?}", escaped.unresolved);
    let lost = read_alone(
        r#"fn a(from: &str) { c.execute(&format!("UPDATE pending SET status = 'open' WHERE status IN {from}"), []); }"#,
    );
    assert_eq!(lost.unresolved.len(), 1, "{:?}", lost.unresolved);
    let hole = read_alone(
        r#"fn a() { c.query(&format!("SELECT 1 FROM pending WHERE json_extract(context_json, '$.{f}') = 1"), []); }"#,
    );
    assert_eq!(hole.unresolved.len(), 1, "{:?}", hole.unresolved);
}

#[test]
fn a_bare_context_json_read_needs_the_accessor() {
    let raw = read_alone(
        r#"fn a() { let s: String = c.query_row("SELECT kind, context_json FROM pending", [], |r| r.get(1)); }
fn b() {}"#,
    );
    assert_eq!(raw.unaccessed.len(), 1, "{:?}", raw.unaccessed);
    // A mention of the type in a comment or for another value is not a read through it.
    let mentioned = read_alone(
        r#"fn a() {
    // PendingContext::lossy( is what this should call
    let s: String = c.query_row("SELECT kind, context_json FROM pending", [], |r| r.get(1));
    let _ = PendingContext::default();
}"#,
    );
    assert_eq!(mentioned.unaccessed.len(), 1, "{:?}", mentioned.unaccessed);
    // A typed read inside a block comment is not a read.
    let blocked = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT kind, context_json FROM pending", [], |r| r.get(1));
    /* r.get::<_, PendingContext>(1) */
    /* PendingContext::parse( */
}"#,
    );
    assert_eq!(blocked.unaccessed.len(), 1, "{:?}", blocked.unaccessed);
    // Block comments nest: the read after an inner one's end is still inside the outer one.
    let nested = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT kind, context_json FROM pending", [], |r| r.get(1));
    /* outer /* inner */ r.get::<_, PendingContext>(1) */
}"#,
    );
    assert_eq!(nested.unaccessed.len(), 1, "{:?}", nested.unaccessed);
    // Comment marks inside strings do not hide the code between them.
    let marks = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT kind, context_json FROM pending", [], |r| r.get(1));
    let open = "/*";
    let v: Value = serde_json::from_str(&s).unwrap();
    let close = "*/";
    let _ = PendingContext::lossy("{}");
}"#,
    );
    assert_eq!(marks.unaccessed.len(), 1, "{:?}", marks.unaccessed);
    // The accessor named and the text still parsed raw.
    let mixed = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT id, context_json FROM pending", [], |r| r.get(1));
    let v: Value = serde_json::from_str(&s).unwrap();
    let _ = PendingContext::lossy("{}");
}"#,
    );
    assert_eq!(mixed.unaccessed.len(), 1, "{:?}", mixed.unaccessed);
    // Another column taken as the accessor.
    let other = read_alone(
        r#"fn a() { c.query_row("SELECT id, context_json FROM pending", [], |r| r.get::<_, PendingContext>(0)); }"#,
    );
    assert_eq!(other.unaccessed.len(), 1, "{:?}", other.unaccessed);
    // A later query's typed read does not cover an earlier raw one.
    let two = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT context_json FROM pending WHERE id = 1", [], |r| r.get(0));
    let v: Value = serde_json::from_str(&s).unwrap();
    let t = c.query_row("SELECT context_json FROM pending WHERE id = 2", [], |r| r.get::<_, PendingContext>(0));
}"#,
    );
    assert_eq!(two.unaccessed, vec!["src/x.rs:2".to_string()]);
    let typed = read_alone(
        r#"fn a() { c.query_row("SELECT p.id, p.context_json FROM pending p", [], |r| r.get::<_, PendingContext>(1)); }"#,
    );
    assert!(typed.unaccessed.is_empty(), "{:?}", typed.unaccessed);
    let parsed = read_alone(
        r#"fn a() {
    let s: String = c.query_row("SELECT context_json FROM pending", [], |r| r.get(0));
    PendingContext::parse(&s)
}"#,
    );
    assert!(parsed.unaccessed.is_empty(), "{:?}", parsed.unaccessed);
    let inside = read_alone(
        r#"fn a() { c.query_row("SELECT json_extract(context_json, '$.by') FROM pending", [], |r| r.get(0)); }"#,
    );
    assert!(inside.unaccessed.is_empty(), "{:?}", inside.unaccessed);
}
