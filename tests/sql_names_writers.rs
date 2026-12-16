//! The event kinds Rust writes and binds are kinds `src/spec.rs` lists (Issue 963,
//! docs/design/record-names.md section 4, step 4).
//!
//! `tests/sql_names_close.rs` reads the kinds SQL text names. This test reads the two places a kind
//! reaches the ledger without being SQL text:
//!
//! - the `kind` of each `NewEvent { .. }` (a Rust writer);
//! - the value bound to `kind = ?N` in an SQL string: the element N-1 of the parameter list
//!   (`params![..]`, or `[..]` as an argument) of the call that holds the string, or of the first
//!   call of the statement prepared from it (`let st = c.prepare(..)?; st.query_map([..], ..)`).
//!
//! A value is resolved to kinds through what fills it: a string literal; each branch of an `if` or
//! a `match` (every branch must resolve); a `const` (by its module, else its own file, else the
//! module a `use` names, else the one const of that name in `src/`); a parameter of the enclosing
//! fn or closure (the argument at its position in each call of that definition); a name bound by a
//! `for` over an array or by a `let` (a tuple `let` takes the element at the name's position of
//! each branch); a field `x.kind` (each `kind` of the struct literals of the same file whose struct
//! has a `kind: &str` field). A `mut` binding or parameter, and a field of a file that assigns a
//! `.kind` field, are not followed: they may be assigned again. A value it cannot resolve is reported and fails the test, as a kind
//! that is not an event kind of `src/spec.rs` does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use makiba::spec;
use regex::Regex;

/// How many steps a value is followed through calls and bindings before it is reported.
const DEPTH: usize = 6;

/// One file of `src/`: its text, and the same text with the inside of every string, character
/// literal and comment blanked (`mask`), so brackets and words are read only from code.
struct File {
    path: String,
    text: String,
    mask: String,
    /// The module the file is: its stem, or its folder's name for `mod.rs`.
    module: String,
    /// `const NAME: &str = "..."` of the file, by name.
    consts: BTreeMap<String, Vec<String>>,
    /// The `mod name { .. }` blocks of the file: (open brace, close brace).
    mods: Vec<(usize, usize)>,
    defs: Vec<Def>,
    /// The string literals: (opening quote, closing quote).
    strings: Vec<(usize, usize)>,
}

/// A fn or a closure bound by `let`.
struct Def {
    name: String,
    /// The byte of `fn` or of `let`.
    start: usize,
    params: Vec<String>,
    /// Whether each parameter is `mut`: it may be assigned again in the body.
    mutable: Vec<bool>,
    /// The body: a block's braces, or a closure's expression.
    body: (usize, usize),
    closure: bool,
    /// Where a closure can be called: up to the end of the block that holds its `let`.
    scope_end: usize,
    method: bool,
}

struct Src {
    files: Vec<File>,
}

/// What was read: each kind with the places that write or bind it, what could not be resolved,
/// and the sites read.
#[derive(Default, Debug)]
struct Found {
    kinds: BTreeMap<String, BTreeSet<String>>,
    unresolved: Vec<String>,
    writers: Vec<String>,
    bound: Vec<String>,
    /// The calls of a fn whose kind is its own parameter, met while one site was resolved: writers
    /// when that site is a `NewEvent` (Issue 2224), nothing when it is a bound kind.
    calls: Vec<String>,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The text with the inside of strings, character literals and comments blanked, and the spans of
/// its string literals.
fn mask(text: &str) -> (String, Vec<(usize, usize)>) {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let mut spans = Vec::new();
    let n = b.len();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for x in out.iter_mut().take(to).skip(from) {
            *x = b' ';
        }
    };
    let mut i = 0;
    while i < n {
        if b[i..].starts_with(b"//") {
            let end = text[i..].find('\n').map_or(n, |e| i + e);
            blank(&mut out, i, end);
            i = end;
        } else if b[i..].starts_with(b"/*") {
            let end = text[i + 2..].find("*/").map_or(n, |e| i + 2 + e + 2);
            blank(&mut out, i, end);
            i = end;
        } else if b[i] == b'r'
            && (i == 0 || !is_ident(b[i - 1]) || b[i - 1] == b'b')
            && i + 1 < n
            && (b[i + 1] == b'"' || b[i + 1] == b'#')
        {
            let mut j = i + 1;
            while j < n && b[j] == b'#' {
                j += 1;
            }
            if j >= n || b[j] != b'"' {
                i += 1;
                continue;
            }
            let hashes = j - i - 1;
            let close = format!("\"{}", "#".repeat(hashes));
            let end = text[j + 1..].find(&close).map_or(n - 1, |e| j + 1 + e);
            blank(&mut out, i, j);
            blank(&mut out, j + 1, end);
            blank(&mut out, end + 1, (end + 1 + hashes).min(n));
            spans.push((j, end));
            i = end + 1 + hashes;
        } else if b[i] == b'"' {
            let mut j = i + 1;
            while j < n && b[j] != b'"' {
                if b[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = j.min(n - 1);
            blank(&mut out, i + 1, end);
            spans.push((i, end));
            i = end + 1;
        } else if b[i] == b'\'' && i + 2 < n {
            if b[i + 1] == b'\\' {
                let end = text[i + 2..].find('\'').map_or(n - 1, |e| i + 2 + e);
                blank(&mut out, i + 1, end);
                i = end + 1;
                continue;
            }
            let len = text[i + 1..].chars().next().map_or(1, char::len_utf8);
            if i + 1 + len < n && b[i + 1 + len] == b'\'' {
                blank(&mut out, i + 1, i + 1 + len);
                i += 2 + len;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    (String::from_utf8(out).unwrap(), spans)
}

/// The byte of the bracket that closes the one at `open`; brackets of every kind count together.
fn close_of(mask: &str, open: usize) -> usize {
    let mut depth = 0i32;
    for (i, c) in mask[open..].bytes().enumerate() {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return open + i;
                }
            }
            _ => {}
        }
    }
    mask.len()
}

/// The ranges of `mask[a..b]` split at its top-level `sep`.
fn split_top(mask: &str, a: usize, b: usize, sep: u8) -> Vec<(usize, usize)> {
    let bytes = mask.as_bytes();
    let (mut out, mut start, mut i) = (Vec::new(), a, a);
    while i < b {
        match bytes[i] {
            b'(' | b'[' | b'{' => i = close_of(mask, i),
            c if c == sep => {
                out.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push((start, b));
    out
}

/// `mask[a..b]` without its blanks at either end.
fn trim(mask: &str, a: usize, b: usize) -> (usize, usize) {
    let s = &mask[a..b];
    let lead = s.len() - s.trim_start().len();
    let tail = s.len() - s.trim_end().len();
    if lead == s.len() {
        return (a, a);
    }
    (a + lead, b - tail)
}

/// The first top-level `{` of `mask[a..b]`: one inside parentheses or brackets is skipped.
fn first_brace(mask: &str, a: usize, b: usize) -> Option<usize> {
    let bytes = mask.as_bytes();
    let mut i = a;
    while i < b {
        match bytes[i] {
            b'{' => return Some(i),
            b'(' | b'[' => i = close_of(mask, i),
            b';' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The first top-level `;` of `mask[a..]` (or the end).
fn statement_end(mask: &str, a: usize) -> usize {
    let bytes = mask.as_bytes();
    let mut i = a;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'{' => i = close_of(mask, i),
            b';' | b'}' | b')' | b']' => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// The innermost `{ .. }` around `pos`, or the whole text.
fn enclosing_block(mask: &str, pos: usize) -> (usize, usize) {
    let bytes = mask.as_bytes();
    let mut depth = 0;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'}' => depth += 1,
            b'{' if depth == 0 => return (i, close_of(mask, i)),
            b'{' => depth -= 1,
            _ => {}
        }
    }
    (0, mask.len())
}

/// The name a parameter or a pattern element binds: `mut x: T` gives `x`.
fn bound_name(s: &str) -> String {
    let s = s.split(':').next().unwrap_or("").trim();
    let s = s.trim_start_matches('&').trim();
    let s = s.strip_prefix("mut ").unwrap_or(s).trim();
    let s = s.strip_prefix("ref ").unwrap_or(s).trim();
    s.to_string()
}

/// Whether a parameter or a pattern element binds its name `mut`.
fn is_mut(s: &str) -> bool {
    let s = s.split(':').next().unwrap_or("").trim();
    s.trim_start_matches('&').trim().starts_with("mut ")
}

fn line_of(text: &str, pos: usize) -> usize {
    text[..pos].matches('\n').count() + 1
}

impl File {
    fn new(path: &str, text: &str) -> File {
        let (mask, strings) = mask(text);
        let p = Path::new(path);
        let stem = p.file_stem().unwrap().to_string_lossy().to_string();
        let module = if stem == "mod" {
            p.parent()
                .and_then(|d| d.file_name())
                .map_or(stem.clone(), |d| d.to_string_lossy().to_string())
        } else {
            stem
        };
        let c = Regex::new(
            r#"\bconst\s+([A-Z_][A-Z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;"#,
        )
        .unwrap();
        let mut consts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for m in c.captures_iter(text) {
            // A const inside a comment is not one.
            if mask[m.get(0).unwrap().start()..].starts_with("const") {
                consts
                    .entry(m[1].to_string())
                    .or_default()
                    .push(m[2].to_string());
            }
        }
        let mods = Regex::new(r"\bmod\s+\w+\s*\{")
            .unwrap()
            .find_iter(&mask)
            .map(|m| (m.end() - 1, close_of(&mask, m.end() - 1)))
            .collect();
        let defs = defs_of(&mask);
        File {
            path: path.to_string(),
            text: text.to_string(),
            mask,
            module,
            consts,
            mods,
            defs,
            strings,
        }
    }

    /// The innermost `mod` block around `pos` (the whole file when none).
    fn module_range(&self, pos: usize) -> (usize, usize) {
        self.mods
            .iter()
            .filter(|(a, b)| *a < pos && pos < *b)
            .min_by_key(|(a, b)| b - a)
            .copied()
            .unwrap_or((0, self.mask.len()))
    }

    fn place(&self, pos: usize) -> String {
        format!("{}:{}", self.path, line_of(&self.text, pos))
    }

    /// `mask[a..b]` is one string literal: its value. A raw string's `r#` is blanked in the mask,
    /// so the trimmed range starts at its quote.
    fn literal(&self, a: usize, b: usize) -> Option<String> {
        let (a, b) = trim(&self.mask, a, b);
        self.strings
            .iter()
            .find(|(o, c)| *o == a && *c + 1 == b)
            .map(|(o, c)| self.text[o + 1..*c].to_string())
    }
}

/// The fns and the closures bound by `let` of a masked text.
fn defs_of(mask: &str) -> Vec<Def> {
    let mut out = Vec::new();
    let f = Regex::new(r"\bfn\s+(\w+)\s*(?:<[^(]*>)?\s*\(").unwrap();
    for m in f.captures_iter(mask) {
        let open = m.get(0).unwrap().end() - 1;
        let close = close_of(mask, open);
        let Some(body) = first_brace(mask, close + 1, mask.len()) else {
            continue;
        };
        let (mut params, mut mutable) = params_of(mask, open + 1, close);
        let method = params.first().is_some_and(|p| p == "self");
        if method {
            params.remove(0);
            mutable.remove(0);
        }
        out.push(Def {
            name: m[1].to_string(),
            start: m.get(0).unwrap().start(),
            params,
            mutable,
            body: (body, close_of(mask, body)),
            closure: false,
            scope_end: mask.len(),
            method,
        });
    }
    let c = Regex::new(r"\blet\s+(?:mut\s+)?(\w+)\s*=\s*(?:move\s+)?\|").unwrap();
    for m in c.captures_iter(mask) {
        let open = m.get(0).unwrap().end() - 1;
        let Some(close) = mask[open + 1..].find('|').map(|e| open + 1 + e) else {
            continue;
        };
        let (params, mutable) = params_of(mask, open + 1, close);
        let after = trim(mask, close + 1, mask.len()).0;
        let body = if mask[after..].starts_with("->") {
            let brace = first_brace(mask, after, mask.len()).unwrap_or(after);
            (brace, close_of(mask, brace))
        } else if mask[after..].starts_with('{') {
            (after, close_of(mask, after))
        } else {
            (after, statement_end(mask, after))
        };
        let start = m.get(0).unwrap().start();
        out.push(Def {
            name: m[1].to_string(),
            start,
            params,
            mutable,
            body,
            closure: true,
            scope_end: enclosing_block(mask, start).1,
            method: false,
        });
    }
    out
}

/// The names of the parameters of `mask[a..b]`, and whether each is `mut`.
fn params_of(mask: &str, a: usize, b: usize) -> (Vec<String>, Vec<bool>) {
    split_top(mask, a, b, b',')
        .into_iter()
        .map(|(x, y)| (bound_name(&mask[x..y]), is_mut(&mask[x..y])))
        .filter(|(p, _)| !p.is_empty())
        .unzip()
}

/// Where a name is bound for a place: what fills it.
enum Binding {
    /// A `mut` binding: it may be assigned again, so its first value is not its only one.
    Mutable,
    /// Parameter `index` of the definition `def` of file `file`.
    Param {
        file: usize,
        def: usize,
        index: usize,
    },
    /// A `for` over `iter`; the name is element `index` of a tuple pattern (`None`: the pattern
    /// is the name).
    For {
        iter: (usize, usize),
        index: Option<usize>,
    },
    /// A `let`; the name is element `index` of a tuple pattern (`None`: the pattern is the name).
    Let {
        value: (usize, usize),
        index: Option<usize>,
    },
}

/// The position of `name` in a pattern (`None` when the pattern is the name itself), and whether
/// it is bound `mut`.
fn in_pattern(pat: &str, name: &str) -> Option<(Option<usize>, bool)> {
    let p = pat.trim();
    if let Some(inner) = p.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        let elems: Vec<&str> = inner.split(',').collect();
        let i = elems.iter().position(|e| bound_name(e) == name)?;
        return Some((Some(i), is_mut(elems[i])));
    }
    (bound_name(p) == name).then(|| (None, is_mut(p)))
}

impl Src {
    fn of(files: &[(&str, &str)]) -> Src {
        Src {
            files: files.iter().map(|(p, t)| File::new(p, t)).collect(),
        }
    }

    /// The binding of `name` at `pos` of file `fi`: the latest one whose scope holds `pos`.
    fn binding(&self, fi: usize, pos: usize, name: &str) -> Option<Binding> {
        let f = &self.files[fi];
        let mask = &f.mask;
        let mut best: Option<(usize, Binding)> = None;
        let take = |start: usize, b: Binding, best: &mut Option<(usize, Binding)>| {
            if best.as_ref().is_none_or(|(s, _)| start > *s) {
                *best = Some((start, b));
            }
        };
        for (di, d) in f.defs.iter().enumerate() {
            if d.body.0 <= pos
                && pos < d.body.1
                && let Some(index) = d.params.iter().position(|p| p == name)
            {
                let b = if d.mutable[index] {
                    Binding::Mutable
                } else {
                    Binding::Param {
                        file: fi,
                        def: di,
                        index,
                    }
                };
                take(d.start, b, &mut best);
            }
        }
        let fr = Regex::new(r"\bfor\s+(\w+|\([^)]*\))\s+in\s").unwrap();
        for m in fr.captures_iter(mask) {
            let at = m.get(0).unwrap();
            if at.start() >= pos {
                break;
            }
            let Some((index, mutable)) = in_pattern(&m[1], name) else {
                continue;
            };
            let Some(brace) = first_brace(mask, at.end(), mask.len()) else {
                continue;
            };
            if brace < pos && pos < close_of(mask, brace) {
                let iter = trim(mask, at.end(), brace);
                let b = if mutable {
                    Binding::Mutable
                } else {
                    Binding::For { iter, index }
                };
                take(at.start(), b, &mut best);
            }
        }
        let lr =
            Regex::new(r"\blet\s+((?:mut\s+)?(?:\w+|\([^=;]*?\)))\s*(?::[^=;]*)?=[^=>]").unwrap();
        for m in lr.captures_iter(mask) {
            let at = m.get(0).unwrap();
            if at.start() >= pos {
                break;
            }
            let Some((index, mutable)) = in_pattern(&m[1], name) else {
                continue;
            };
            let from = at.end() - 1;
            let end = statement_end(mask, from);
            let (ba, bb) = enclosing_block(mask, at.start());
            if end < pos && ba <= pos && pos < bb {
                let b = if mutable {
                    Binding::Mutable
                } else {
                    Binding::Let {
                        value: (from, end),
                        index,
                    }
                };
                take(at.start(), b, &mut best);
            }
        }
        best.map(|(_, b)| b)
    }

    /// The definition a call of `name` at `pos` of file `fi` calls, given the path before it.
    fn callee(
        &self,
        fi: usize,
        pos: usize,
        name: &str,
        qual: Option<&str>,
    ) -> Option<(usize, usize)> {
        let f = &self.files[fi];
        match qual {
            None => {
                let closure = f
                    .defs
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| {
                        d.closure && d.name == name && d.body.1 <= pos && pos < d.scope_end
                    })
                    .max_by_key(|(_, d)| d.start);
                if let Some((di, _)) = closure {
                    return Some((fi, di));
                }
                let local = f
                    .defs
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| !d.closure && !d.method && d.name == name)
                    .filter(|(_, d)| {
                        let (a, b) = f.module_range(d.start);
                        a <= pos && pos < b
                    })
                    .min_by_key(|(_, d)| {
                        let (a, b) = f.module_range(d.start);
                        b - a
                    });
                if let Some((di, _)) = local {
                    return Some((fi, di));
                }
                // A fn another file's module holds, brought in by a `use` of this file.
                let used = Regex::new(&format!(
                    r"\buse\s[^;]*\b(\w+)::(?:\{{[^;]*\b{name}\b|{name}\b)"
                ))
                .unwrap();
                for m in used.captures_iter(&f.mask) {
                    if let Some(found) = self.fn_of_module(&m[1], name) {
                        return Some(found);
                    }
                }
                None
            }
            Some("self" | "Self" | "super" | "crate") => None,
            Some(module) => self.fn_of_module(module, name),
        }
    }

    /// The fn `name` of the file of module `module`: the one outside any `mod` block of the file
    /// when there is one, else the only one.
    fn fn_of_module(&self, module: &str, name: &str) -> Option<(usize, usize)> {
        let mut found = Vec::new();
        for (fi, f) in self.files.iter().enumerate() {
            if f.module != module {
                continue;
            }
            for (di, d) in f.defs.iter().enumerate() {
                if !d.closure && !d.method && d.name == name {
                    found.push((fi, di, f.module_range(d.start) == (0, f.mask.len())));
                }
            }
        }
        if let Some((fi, di, _)) = found.iter().find(|(_, _, top)| *top) {
            return Some((*fi, *di));
        }
        (found.len() == 1).then(|| (found[0].0, found[0].1))
    }

    /// The calls of definition `di` of file `fi`: (file, the text inside their parentheses).
    fn calls(&self, fi: usize, di: usize) -> Vec<(usize, usize, usize)> {
        let d = &self.files[fi].defs[di];
        let re = Regex::new(&format!(r"\b{}\s*\(", regex::escape(&d.name))).unwrap();
        let mut out = Vec::new();
        for (ci, f) in self.files.iter().enumerate() {
            for m in re.find_iter(&f.mask) {
                let s = m.start();
                let before = f.mask[..s].trim_end();
                if before.ends_with('.') || before.ends_with("fn") {
                    continue;
                }
                let qual = before.strip_suffix("::").map(|p| {
                    let seg = p
                        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .next();
                    seg.unwrap_or("")
                });
                if self.callee(ci, s, &d.name, qual) == Some((fi, di)) {
                    let open = m.end() - 1;
                    out.push((ci, open + 1, close_of(&f.mask, open)));
                }
            }
        }
        out
    }

    /// The tails of an expression: each branch of an `if`, a `match` or a block, followed down; a
    /// branch that leaves (`return`, `continue`, `break`, a panic) gives none.
    fn tails(&self, fi: usize, a: usize, b: usize, out: &mut Vec<(usize, usize)>) {
        let mask = &self.files[fi].mask;
        let (a, b) = trim(mask, a, b);
        let s = &mask[a..b];
        let word =
            |w: &str| s.starts_with(w) && s.as_bytes().get(w.len()).is_none_or(|c| !is_ident(*c));
        if [
            "return",
            "continue",
            "break",
            "panic!",
            "unreachable!",
            "todo!",
        ]
        .iter()
        .any(|w| {
            if w.ends_with('!') {
                s.starts_with(w)
            } else {
                word(w)
            }
        }) || a == b
        {
            return;
        }
        if word("if") {
            let mut from = a;
            while let Some(brace) = first_brace(mask, from, b) {
                let close = close_of(mask, brace);
                self.block_tail(fi, brace, close, out);
                let rest = trim(mask, close + 1, b).0;
                if !mask[rest..b].starts_with("else") {
                    break;
                }
                from = rest + 4;
            }
        } else if word("match") {
            let Some(brace) = first_brace(mask, a + 5, b) else {
                out.push((a, b));
                return;
            };
            let close = close_of(mask, brace);
            let bytes = mask.as_bytes();
            let mut i = brace + 1;
            while i < close {
                match bytes[i] {
                    b'(' | b'[' | b'{' => i = close_of(mask, i),
                    b'=' if bytes[i + 1] == b'>' => {
                        let from = trim(mask, i + 2, close).0;
                        let end = if bytes[from] == b'{' {
                            close_of(mask, from) + 1
                        } else {
                            split_top(mask, from, close, b',')[0].1
                        };
                        self.tails(fi, from, end, out);
                        i = end;
                    }
                    _ => {}
                }
                i += 1;
            }
        } else if s.starts_with('{') {
            self.block_tail(fi, a, close_of(mask, a), out);
        } else {
            out.push((a, b));
        }
    }

    fn block_tail(&self, fi: usize, open: usize, close: usize, out: &mut Vec<(usize, usize)>) {
        let parts = split_top(&self.files[fi].mask, open + 1, close, b';');
        let (a, b) = *parts.last().unwrap();
        self.tails(fi, a, b, out);
    }

    /// Records the kinds `mask[a..b]` of file `fi` may hold, for the site at `site`.
    fn resolve(&self, fi: usize, a: usize, b: usize, depth: usize, site: &str, into: &mut Found) {
        let f = &self.files[fi];
        let mask = &f.mask;
        let (mut a, mut b) = trim(mask, a, b);
        while mask[a..b].starts_with('&') {
            a += 1;
        }
        for tail in [".into()", ".to_string()", ".as_str()"] {
            if mask[a..b].ends_with(tail) {
                b -= tail.len();
            }
        }
        let (a, b) = trim(mask, a, b);
        let expr = &mask[a..b];
        let fail = |into: &mut Found, why: String| {
            into.unresolved
                .push(format!("{site}: {why} (at {})", f.place(a)));
        };
        if depth > DEPTH {
            return fail(into, format!("{expr:?} is followed too far"));
        }
        if let Some(v) = f.literal(a, b) {
            into.kinds.entry(v).or_default().insert(site.to_string());
            return;
        }
        let word = |w: &str| {
            expr.starts_with(w) && expr.as_bytes().get(w.len()).is_none_or(|c| !is_ident(*c))
        };
        if word("if") || word("match") || expr.starts_with('{') {
            let mut tails = Vec::new();
            self.tails(fi, a, b, &mut tails);
            if tails.is_empty() {
                return fail(into, format!("no branch of {expr:?} gives a value"));
            }
            for (ta, tb) in tails {
                self.resolve(fi, ta, tb, depth + 1, site, into);
            }
            return;
        }
        let path = Regex::new(r"^(?:\w+::)*(\w+)$").unwrap();
        if let Some(m) = path.captures(expr) {
            let last = &m[1];
            if last
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return match self.konst(fi, expr) {
                    Ok(v) => {
                        into.kinds.entry(v).or_default().insert(site.to_string());
                    }
                    Err(why) => fail(into, why),
                };
            }
            if expr.contains("::") {
                return fail(into, format!("{expr:?} is not a const or a string"));
            }
            return self.resolve_name(fi, a, expr, depth, site, into, &fail);
        }
        if Regex::new(r"^[\w.]+\.kind$").unwrap().is_match(expr) {
            return self.resolve_field(fi, a, expr, depth, site, into, &fail);
        }
        fail(into, format!("{expr:?} is not a form this reader resolves"))
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_name(
        &self,
        fi: usize,
        pos: usize,
        name: &str,
        depth: usize,
        site: &str,
        into: &mut Found,
        fail: &dyn Fn(&mut Found, String),
    ) {
        let f = &self.files[fi];
        match self.binding(fi, pos, name) {
            None => fail(into, format!("{name:?} is bound nowhere this reader reads")),
            Some(Binding::Mutable) => fail(
                into,
                format!("{name:?} is a mutable binding: it may be assigned another kind"),
            ),
            Some(Binding::Param { file, def, index }) => {
                let calls = self.calls(file, def);
                let d = &self.files[file].defs[def];
                if calls.is_empty() {
                    return fail(into, format!("{} has no call", d.name));
                }
                for (ci, ca, cb) in calls {
                    if depth == 0 {
                        into.calls.push(self.files[ci].place(ca));
                    }
                    let args = split_top(&self.files[ci].mask, ca, cb, b',');
                    match args.get(index) {
                        Some((x, y)) => self.resolve(ci, *x, *y, depth + 1, site, into),
                        None => fail(
                            into,
                            format!(
                                "a call of {} at {} has no argument {index}",
                                d.name,
                                self.files[ci].place(ca)
                            ),
                        ),
                    }
                }
            }
            Some(Binding::For { iter, index }) => {
                let mask = &f.mask;
                if !mask[iter.0..iter.1].starts_with('[') {
                    return fail(into, format!("{name:?} is bound by a for over no array"));
                }
                let close = close_of(mask, iter.0);
                for (ea, eb) in split_top(mask, iter.0 + 1, close, b',') {
                    let (ea, eb) = trim(mask, ea, eb);
                    if ea == eb {
                        continue;
                    }
                    self.element(fi, ea, eb, index, depth, site, into, fail);
                }
            }
            Some(Binding::Let { value, index }) => match index {
                None => self.resolve(fi, value.0, value.1, depth + 1, site, into),
                Some(_) => {
                    let mut tails = Vec::new();
                    self.tails(fi, value.0, value.1, &mut tails);
                    if tails.is_empty() {
                        return fail(
                            into,
                            format!("no branch of the let of {name:?} gives a value"),
                        );
                    }
                    for (ta, tb) in tails {
                        self.element(fi, ta, tb, index, depth, site, into, fail);
                    }
                }
            },
        }
    }

    /// Resolves element `index` of the tuple `mask[a..b]` (the whole of it for `None`).
    #[allow(clippy::too_many_arguments)]
    fn element(
        &self,
        fi: usize,
        a: usize,
        b: usize,
        index: Option<usize>,
        depth: usize,
        site: &str,
        into: &mut Found,
        fail: &dyn Fn(&mut Found, String),
    ) {
        let Some(i) = index else {
            return self.resolve(fi, a, b, depth + 1, site, into);
        };
        let mask = &self.files[fi].mask;
        if !mask[a..b].starts_with('(') {
            return fail(into, format!("{:?} is not a tuple", &mask[a..b]));
        }
        let close = close_of(mask, a);
        match split_top(mask, a + 1, close, b',').get(i) {
            Some((x, y)) => self.resolve(fi, *x, *y, depth + 1, site, into),
            None => fail(into, format!("{:?} has no element {i}", &mask[a..b])),
        }
    }

    /// A field `x.kind`: each `kind` of the struct literals of the same file whose struct has a
    /// `kind: &str` field. A file that assigns a `.kind` field after its literal is not followed.
    #[allow(clippy::too_many_arguments)]
    fn resolve_field(
        &self,
        fi: usize,
        _pos: usize,
        expr: &str,
        depth: usize,
        site: &str,
        into: &mut Found,
        fail: &dyn Fn(&mut Found, String),
    ) {
        let f = &self.files[fi];
        let mask = &f.mask;
        let st = Regex::new(r"\bstruct\s+(\w+)\s*(?:<[^{]*>)?\s*\{").unwrap();
        let field = Regex::new(r"\bkind\s*:\s*&").unwrap();
        if let Some(m) = Regex::new(r"\.\s*kind\s*=[^=]").unwrap().find(mask) {
            return fail(
                into,
                format!(
                    "{expr:?}: a kind field is assigned at {}, after its struct literal",
                    f.place(m.start())
                ),
            );
        }
        let mut n = 0;
        for m in st.captures_iter(mask) {
            let open = m.get(0).unwrap().end() - 1;
            let body = &mask[open..close_of(mask, open)];
            if !field.is_match(body) {
                continue;
            }
            let lit = Regex::new(&format!(r"\b{}\s*\{{", &m[1])).unwrap();
            for l in lit.find_iter(mask) {
                if mask[..l.start()].trim_end().ends_with("struct") {
                    continue;
                }
                let o = l.end() - 1;
                if let Some((va, vb)) = kind_field(mask, o, close_of(mask, o)) {
                    n += 1;
                    self.resolve(fi, va, vb, depth + 1, site, into);
                }
            }
        }
        if n == 0 {
            fail(
                into,
                format!("{expr:?}: no struct literal of this file fills a kind"),
            );
        }
    }

    /// The value of a const named by `path` from file `fi`.
    fn konst(&self, fi: usize, path: &str) -> Result<String, String> {
        let segs: Vec<&str> = path.split("::").collect();
        let name = *segs.last().unwrap();
        let one = |vals: &[String]| -> Result<String, String> {
            let set: BTreeSet<&String> = vals.iter().collect();
            match set.len() {
                1 => Ok(vals[0].clone()),
                _ => Err(format!("const {name} has {} values", set.len())),
            }
        };
        let of_module = |module: &str| -> Option<Vec<String>> {
            let vals: Vec<String> = self
                .files
                .iter()
                .filter(|f| f.module == module)
                .filter_map(|f| f.consts.get(name).cloned())
                .flatten()
                .collect();
            (!vals.is_empty()).then_some(vals)
        };
        if segs.len() >= 2 {
            let module = segs[segs.len() - 2];
            if !["self", "Self", "super", "crate"].contains(&module) {
                return of_module(module).map_or(
                    Err(format!("{path} names no const of module {module}")),
                    |v| one(&v),
                );
            }
        }
        let f = &self.files[fi];
        if let Some(v) = f.consts.get(name) {
            return one(v);
        }
        let used = Regex::new(&format!(
            r"\buse\s[^;]*\b(\w+)::(?:\{{[^;]*\b{name}\b|{name}\b)"
        ))
        .unwrap();
        for m in used.captures_iter(&f.mask) {
            if let Some(v) = of_module(&m[1]) {
                return one(&v);
            }
        }
        let all: Vec<&File> = self
            .files
            .iter()
            .filter(|f| f.consts.contains_key(name))
            .collect();
        match all.len() {
            1 => one(&all[0].consts[name]),
            0 => Err(format!("{path} is no const of src/")),
            n => Err(format!(
                "{path} is a const of {n} files and nothing here says which"
            )),
        }
    }

    /// Reads every writer and every bound kind of every file.
    fn read(&self) -> Found {
        let mut found = Found::default();
        let writer = Regex::new(r"\bNewEvent\s*\{").unwrap();
        let bound = Regex::new(r"(?i)\bkind\s*=\s*\?(\d+)").unwrap();
        for (fi, f) in self.files.iter().enumerate() {
            let mask = &f.mask;
            for m in writer.find_iter(mask) {
                if mask[..m.start()].trim_end().ends_with("struct") {
                    continue;
                }
                let site = f.place(m.start());
                found.writers.push(site.clone());
                let open = m.end() - 1;
                match kind_field(mask, open, close_of(mask, open)) {
                    Some((a, b)) => self.resolve(fi, a, b, 0, &site, &mut found),
                    None => found
                        .unresolved
                        .push(format!("{site}: a NewEvent with no kind")),
                }
                // Issue 2224: a call of a fn whose `NewEvent` takes its kind straight from a
                // parameter (`write_event`) writes an event at the call, as a literal does.
                let calls = std::mem::take(&mut found.calls);
                found.writers.extend(calls);
            }
            for &(o, c) in &f.strings {
                let sql = &f.text[o + 1..c];
                for cap in bound.captures_iter(sql) {
                    let n: usize = cap[1].parse().unwrap();
                    let site = f.place(o);
                    found.bound.push(site.clone());
                    let Some(open) = params_list(mask, o) else {
                        found
                            .unresolved
                            .push(format!("{site}: no parameter list follows kind = ?{n}"));
                        continue;
                    };
                    let close = close_of(mask, open);
                    match split_top(mask, open + 1, close, b',').get(n - 1) {
                        Some((a, b)) => self.resolve(fi, *a, *b, 0, &site, &mut found),
                        None => found
                            .unresolved
                            .push(format!("{site}: the parameter list has no element {n}")),
                    }
                    // The callers of a fn that binds its kind parameter read events: no writers.
                    found.calls.clear();
                }
            }
        }
        found
    }
}

/// The `(` or `[` that holds `at`, or, when none does inside its statement, where the statement
/// starts.
fn holder(mask: &str, at: usize) -> Result<usize, usize> {
    let bytes = mask.as_bytes();
    let mut depth = 0;
    let mut i = at;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' if depth == 0 => return Ok(i),
            b'{' | b';' if depth == 0 => return Err(i + 1),
            b'(' | b'[' | b'{' => depth -= 1,
            _ => {}
        }
    }
    Err(0)
}

/// The `[` of the parameter list `mask[a..b]` is (`[..]`, or `params![..]` with any path).
fn list_open(mask: &str, a: usize, b: usize) -> Option<usize> {
    let (a, b) = trim(mask, a, b);
    let s = &mask[a..b];
    if s.starts_with('[') {
        return Some(a);
    }
    let m = Regex::new(r"^(?:\w+::)*params!\s*\[").unwrap().find(s)?;
    Some(a + m.end() - 1)
}

/// The `[` of the parameter list bound to the SQL string at `o`: a later argument of the call that
/// holds the string, or of a call that holds that call (the string of a `format!`); else, when the
/// string's statement is `let NAME = ..` (a prepared statement), a list argument of the first
/// `NAME.method(..)` call after that statement in its block. Another query's list is never taken.
fn params_list(mask: &str, o: usize) -> Option<usize> {
    let mut at = o;
    let start = loop {
        match holder(mask, at) {
            Ok(p) => {
                let args = split_top(mask, p + 1, close_of(mask, p), b',');
                let k = args.iter().position(|(x, y)| *x <= at && at < *y)?;
                if let Some(l) = args[k + 1..]
                    .iter()
                    .find_map(|(x, y)| list_open(mask, *x, *y))
                {
                    return Some(l);
                }
                at = p;
            }
            Err(s) => break s,
        }
    };
    let stmt = trim(mask, start, mask.len()).0;
    let name = Regex::new(r"^let\s+(?:mut\s+)?(\w+)\s*(?::[^=;]*)?=")
        .unwrap()
        .captures(&mask[stmt..])?[1]
        .to_string();
    let end = statement_end(mask, stmt);
    let block_end = enclosing_block(mask, stmt).1;
    let call = Regex::new(&format!(r"\b{name}\s*\.\s*\w+\s*\("))
        .unwrap()
        .find(&mask[end..block_end])?;
    let p = end + call.end() - 1;
    split_top(mask, p + 1, close_of(mask, p), b',')
        .into_iter()
        .find_map(|(x, y)| list_open(mask, x, y))
}

/// The value of the top-level `kind` field of the struct literal whose braces are at `open` and
/// `close` (`kind` alone is the field's shorthand).
fn kind_field(mask: &str, open: usize, close: usize) -> Option<(usize, usize)> {
    for (a, b) in split_top(mask, open + 1, close, b',') {
        let (a, b) = trim(mask, a, b);
        let s = &mask[a..b];
        if s == "kind" {
            return Some((a, b));
        }
        if let Some(rest) = s.strip_prefix("kind")
            && rest.trim_start().starts_with(':')
        {
            let colon = a + 4 + (rest.len() - rest.trim_start().len());
            return Some((colon + 1, b));
        }
    }
    None
}

/// Every `.rs` file under `dir`, in path order.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// What `src/` writes and binds.
fn src_found() -> Found {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    let texts: Vec<(String, String)> = files
        .iter()
        .map(|f| {
            let text =
                std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            (f.strip_prefix(root).unwrap().display().to_string(), text)
        })
        .collect();
    let refs: Vec<(&str, &str)> = texts
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    Src::of(&refs).read()
}

/// The event kinds of `src/spec.rs`: a writer writes events, and every `kind = ?N` of `src/`
/// compares the `events` table.
fn event_kinds() -> BTreeSet<&'static str> {
    spec::EVENT_KINDS_CARRIED
        .iter()
        .chain(spec::EVENT_KINDS_NEW)
        .chain(spec::EVENT_KINDS_OUT_OF_FOLDER)
        .copied()
        .collect()
}

/// The lines of what was found and fails: kinds that are no event kind, and what was not resolved.
fn failures(found: &Found) -> Vec<String> {
    let kinds = event_kinds();
    let mut out: Vec<String> = found
        .kinds
        .iter()
        .filter(|(k, _)| !kinds.contains(k.as_str()))
        .map(|(k, at)| {
            format!("kind {k:?} is no event kind of src/spec.rs (written or bound at {at:?})")
        })
        .collect();
    out.extend(
        found
            .unresolved
            .iter()
            .map(|u| format!("not resolved: {u}")),
    );
    out
}

#[test]
fn writers_and_bound_parameters_name_only_listed_kinds() {
    let found = src_found();
    let bad = failures(&found);
    assert!(
        bad.is_empty(),
        "kinds written or bound in src/ that src/spec.rs does not list, or that this test cannot \
         follow (add the kind to src/spec.rs, or write it in a form this test reads):\n{}",
        bad.join("\n")
    );
    // The reader found the sites: a reader that finds nothing would pass anything.
    assert!(found.writers.len() >= 100, "{:?}", found.writers);
    for file in [
        "src/daemon/belt.rs",
        "src/daemon/door.rs",
        "src/daemon/required_checks.rs",
    ] {
        assert!(
            found.bound.iter().any(|s| s.starts_with(file)),
            "no bound kind read in {file}: {:?}",
            found.bound
        );
    }
    for kind in [
        "run_in_review",
        "acceptance_gate",
        "required_checks_read",
        "build_behind",
        "notify_failed",
        "pr_opened",
    ] {
        assert!(
            found.kinds.contains_key(kind),
            "{kind} not read: {:?}",
            found.kinds.keys()
        );
    }
}

/// The kinds one text gives, and what it could not resolve.
fn kinds_of(files: &[(&str, &str)]) -> (BTreeSet<String>, Vec<String>) {
    let found = Src::of(files).read();
    (found.kinds.keys().cloned().collect(), found.unresolved)
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Issue 2224: each call of a fn whose `NewEvent` takes its kind from a parameter is a writer; a
/// call of a fn that binds its kind parameter in SQL is none.
#[test]
fn the_calls_of_a_writer_fn_are_writers_and_of_a_reader_fn_none() {
    let found = Src::of(&[(
        "src/a.rs",
        r#"fn write_event(w: &W, kind: &str) -> Result<i64> {
    w.append_event(&NewEvent { kind, ..Default::default() })
}
fn count(c: &C, kind: &str) -> i64 {
    c.query_row("SELECT COUNT(*) FROM events WHERE kind = ?1", params![kind], |r| r.get(0))
}
fn f(w: &W, c: &C) {
    write_event(w, "k_one");
    write_event(w, "k_two");
    count(c, "k_three");
    count(c, "k_four");
}"#,
    )])
    .read();
    assert!(found.unresolved.is_empty(), "{:?}", found.unresolved);
    assert_eq!(
        found.kinds.keys().cloned().collect::<BTreeSet<_>>(),
        set(&["k_one", "k_two", "k_three", "k_four"])
    );
    // The literal and the two calls of write_event; count's calls are no writers.
    assert_eq!(found.writers.len(), 3, "{:?}", found.writers);
    assert_eq!(found.bound.len(), 1, "{:?}", found.bound);
}

#[test]
fn the_reader_resolves_every_form() {
    // A literal, the branches of an if, and a const of the same file.
    let (k, u) = kinds_of(&[(
        "src/a.rs",
        r#"const KIND: &str = "k_const";
fn f(w: &W, over: bool) {
    w.append_event(&NewEvent { kind: "k_lit", ..Default::default() });
    w.append_event(&NewEvent { actor: None, kind: if over { "k_if" } else { "k_else" }, ..Default::default() });
    w.append_event(&NewEvent { kind: KIND, ..Default::default() });
}"#,
    )]);
    assert_eq!(k, set(&["k_const", "k_else", "k_if", "k_lit"]), "{u:?}");
    assert!(u.is_empty(), "{u:?}");

    // A parameter: each call's argument, through a second function, and from another file that
    // names the module or `use`s the fn; a match's arms bound by a tuple let; a for over an array.
    let (k, u) = kinds_of(&[
        (
            "src/daemon/prw.rs",
            r#"pub fn register(w: &W, kind: &str) { register_with(w, kind, false) }
pub fn register_with(w: &W, kind: &str, b: bool) {
    w.append_event(&NewEvent { kind, ..Default::default() });
}
fn g(w: &W, x: u8) {
    register(w, "k_call");
    let (kind, body) = match x {
        1 => ("k_arm1", "b"),
        2 => { let y = 1; ("k_arm2", "c") }
        _ => return,
    };
    w.append_event(&NewEvent { kind, ..Default::default() });
    for (kind, p) in [("k_for1", 1), ("k_for2", 2)] {
        w.append_event(&NewEvent { kind, ..Default::default() });
    }
}"#,
        ),
        (
            "src/daemon/door.rs",
            r#"use super::prw::{other, register_with};
fn h(w: &W, s: &str) {
    let kind = match s { "a" => "k_let1", _ => { return Err(e); } };
    super::prw::register(w, "k_qualified");
    register_with(w, kind, true);
}"#,
        ),
    ]);
    assert_eq!(
        k,
        set(&[
            "k_arm1",
            "k_arm2",
            "k_call",
            "k_for1",
            "k_for2",
            "k_let1",
            "k_qualified"
        ]),
        "{u:?}"
    );
    assert!(u.is_empty(), "{u:?}");

    // A struct's field, and a kind bound as a parameter of SQL (a const, and a fn's parameter).
    let (k, u) = kinds_of(&[(
        "src/c.rs",
        r#"pub const EVENT: &str = "k_bound_const";
struct Done { kind: &'static str, n: u8 }
fn a(s: &mut S) { s.done = Some(Done { kind: "k_field", n: 1 }); }
fn b(w: &W, d: &Done) { w.append_event(&NewEvent { kind: d.kind, ..Default::default() }); }
fn c(c: &C) { c.query_row("SELECT 1 FROM events WHERE kind = ?1 AND x = ?2", params![EVENT, 2], |r| r.get(0)); }
fn newest(c: &C, run: i64, kind: &str) {
    c.query_row("SELECT 1 FROM events WHERE run_id = ?1 AND kind = ?2", params![run, kind], |r| r.get(0));
}
fn d(c: &C) { newest(c, 1, "k_bound_arg"); }
fn e(c: &C) {
    let payloads = |kind: &str| { let q = c.prepare("SELECT 1 FROM events WHERE kind = ?1")?; q.query_map([kind], f) };
    payloads("k_bound_closure");
}"#,
    )]);
    assert_eq!(
        k,
        set(&["k_bound_arg", "k_bound_closure", "k_bound_const", "k_field"]),
        "{u:?}"
    );
    assert!(u.is_empty(), "{u:?}");
}

/// Two names `src/` holds twice today: the const `KIND` (`src/daemon/behind.rs` and
/// `src/daemon/required_checks.rs`), and `event`, a closure with the kind first and a fn of the
/// tests with the kind second (`src/daemon/prwatch.rs`). Each site reads its own.
#[test]
fn a_name_held_twice_is_read_from_its_own_definition() {
    let (k, u) = kinds_of(&[
        (
            "src/daemon/behind.rs",
            r#"pub const KIND: &str = "k_behind";
fn f(w: &W) { w.append_event(&NewEvent { kind: KIND, ..Default::default() }); }"#,
        ),
        (
            "src/daemon/required_checks.rs",
            r#"pub const KIND: &str = "not_an_event";
pub const EVENT: &str = "k_checks";
fn f(w: &W) { w.append_event(&NewEvent { kind: EVENT, ..Default::default() }); }"#,
        ),
        (
            "src/daemon/other.rs",
            r#"fn f(w: &W) { w.append_event(&NewEvent { kind: super::behind::KIND, ..Default::default() }); }"#,
        ),
        (
            "src/daemon/prwatch.rs",
            r#"fn read(w: &W) {
    let event = |kind: &str, payload: Value| -> Result<i64> {
        w.append_event(&NewEvent { kind, payload: Some(&payload), ..Default::default() })
    };
    event("k_closure", json!({}))?;
}
mod tests {
    use super::*;
    fn event(w: &W, kind: &str, actor: &str) {
        w.append_event(&NewEvent { kind, actor: Some(actor), ..Default::default() });
    }
    fn t(w: &W) { event(w, "k_fn", "a"); }
}"#,
        ),
    ]);
    assert_eq!(
        k,
        set(&["k_behind", "k_checks", "k_closure", "k_fn"]),
        "{u:?}"
    );
    assert!(u.is_empty(), "{u:?}");

    // Named from a file that has no const of that name and no `use` of it: two files hold it.
    let (_, u) = kinds_of(&[
        ("src/a.rs", r#"pub const KIND: &str = "k_a";"#),
        ("src/b.rs", r#"pub const KIND: &str = "k_b";"#),
        (
            "src/c.rs",
            r#"fn f(w: &W) { w.append_event(&NewEvent { kind: KIND, ..Default::default() }); }"#,
        ),
    ]);
    assert_eq!(u.len(), 1, "{u:?}");
    assert!(u[0].contains("const of 2 files"), "{u:?}");
}

/// A kind no list holds fails, through a literal, a call's argument or a bound parameter; a value
/// the reader cannot follow fails, also beside a listed branch; a listed kind passes.
#[test]
fn a_misspelt_or_unresolved_kind_is_reported() {
    let bad = |files: &[(&str, &str)]| failures(&Src::of(files).read());
    let mut missed = Vec::new();
    let listed = bad(&[(
        "src/a.rs",
        r#"fn f(w: &W) { w.append_event(&NewEvent { kind: "run_closed", ..Default::default() }); }"#,
    )]);
    assert!(listed.is_empty(), "{listed:?}");

    for (text, why) in [
        (
            r#"fn f(w: &W) { w.append_event(&NewEvent { kind: "run_closd", ..Default::default() }); }"#,
            "\"run_closd\" is no event kind",
        ),
        (
            r#"fn ev(w: &W, kind: &str) { w.append_event(&NewEvent { kind, ..Default::default() }); }
fn g(w: &W) { ev(w, "run_closed"); ev(w, "pr_opend"); }"#,
            "\"pr_opend\" is no event kind",
        ),
        (
            r#"fn newest(c: &C, kind: &str) { c.query_row("SELECT 1 FROM events WHERE kind = ?1", [kind], f); }
fn g(c: &C) { newest(c, "run_in_reviw"); }"#,
            "\"run_in_reviw\" is no event kind",
        ),
        (
            r#"fn newest(c: &C, kind: &str) { c.query_row("SELECT 1 FROM events WHERE kind = ?1", [kind], f); }
fn g(c: &C) { newest(c, "message"); }"#,
            "\"message\" is no event kind",
        ),
        (
            r#"fn ev(w: &W, kind: &str) { w.append_event(&NewEvent { kind, ..Default::default() }); }
fn g(w: &W, r: &R) { ev(w, r.name()); }"#,
            "not resolved",
        ),
        (
            r#"fn f(w: &W, over: bool, k: String) { w.append_event(&NewEvent { kind: if over { "run_closed" } else { k.as_ref() }, ..Default::default() }); }"#,
            "not resolved",
        ),
        (
            r#"fn ev(w: &W, kind: &str) { w.append_event(&NewEvent { kind, ..Default::default() }); }"#,
            "ev has no call",
        ),
        // A `let mut` may be assigned again: it is not followed (diff review round 1).
        (
            r#"fn f(w: &W) { let mut kind = "run_closed"; kind = "run_closd"; w.append_event(&NewEvent { kind, ..Default::default() }); }"#,
            "is a mutable binding",
        ),
        // A name that starts with `return` is a name, not a branch that leaves.
        (
            r#"fn f(w: &W, flag: bool, return_kind: &str) { w.append_event(&NewEvent { kind: if flag { "run_closed" } else { return_kind }, ..Default::default() }); }"#,
            "f has no call",
        ),
        // A `mut` element of a for's pattern, and a field assigned after its literal (diff review
        // round 2).
        (
            r#"fn f(w: &W) { for (mut kind, n) in [("run_closed", 0)] { kind = "run_closd"; w.append_event(&NewEvent { kind, ..Default::default() }); } }"#,
            "is a mutable binding",
        ),
        (
            r#"struct Done { kind: &'static str }
fn f(w: &W) { let mut d = Done { kind: "run_closed" }; d.kind = "run_closd"; w.append_event(&NewEvent { kind: d.kind, ..Default::default() }); }"#,
            "a kind field is assigned at src/a.rs:2",
        ),
        // The list bound is the one of the statement prepared from the string, not the next list
        // of the block.
        (
            r#"fn f(c: &C) { let mut a = c.prepare("SELECT 1 FROM events WHERE kind = ?1")?; c.query_row("SELECT 2", ["run_closed"], g); a.query_map(["run_closd"], g); }"#,
            "\"run_closd\" is no event kind",
        ),
        (
            r#"fn f(c: &C) { c.query_row("SELECT 1 FROM events WHERE kind = ?1", x, g); c.query_row("SELECT 2", ["run_closed"], g); }"#,
            "no parameter list follows kind = ?1",
        ),
    ] {
        let out = bad(&[("src/a.rs", text)]);
        if !out.iter().any(|l| l.contains(why)) {
            missed.push(format!("{text}\nexpected {why:?} in {out:?}"));
        }
    }
    assert!(missed.is_empty(), "{}", missed.join("\n\n"));
}
