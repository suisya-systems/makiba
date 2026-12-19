//! Issue 2431: whether a change holds only words or comments, decided by program from the diff
//! between two commits, never by anyone's say. A diff review round past the task's cap is run by
//! makibad itself, as one short round, only on a change this module answers `Some` for.
//!
//! The rule, in order; anything it cannot decide counts as code (`None`):
//!
//! - The base's lists: the trust list (`design_approval::trust_list`) must be readable; the word
//!   list is the union of `WORD_FILES` at the base, read in the trust list's strict form, and an
//!   unreadable place answers `None` (no place holds it: no word files). Both are read at the base
//!   from the project's clone, so the change under review cannot alter them.
//! - Every entry of `git diff --raw -z` from `from` to `to` is a modification (`M`) of a regular
//!   file whose mode stays the same; an add, a delete, a mode or type change, a link or a
//!   submodule is code.
//! - A path the trust list or a built-in boundary covers, a test (`gate::is_test`, or an existing
//!   test at the base), a path an `Acceptance-Test` or `Acceptance-Kept` trailer of `base..to`
//!   declares, or a `.rs` file holding a test item at either end is never words or comments.
//! - A word file is a path a word list entry covers whose extension is one of `WORD_EXTS`.
//! - A comment-only change is decided for Rust alone: both blobs lex as `proc_macro2` tokens, which
//!   drop plain comments and whitespace and keep doc comments as `#[doc]` attributes, and print
//!   the same; when a token moved, the file must also call no macro at all, carry no attribute
//!   outside `PLACELESS_ATTRIBUTES` and name no `Location`, since those can read a token's place
//!   as a value. A place reported
//!   through a `#[track_caller]` function is where a log records its source location, which is not
//!   behaviour by that alone. Any other file is code.

use super::design_approval;
use super::gate;
use std::path::Path;
use std::process::Command;

/// The places of a project's word list at its base; the list is their union.
pub const WORD_FILES: [&str; 2] = [".github/word-paths", ".makiba/word-paths"];

/// The extensions of a word file: text data no build runs. A listed path of another extension is
/// not a word file.
pub const WORD_EXTS: &[&str] = &["md", "txt", "tsv", "csv", "po", "ftl"];

/// What a changed path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A word file of the base's word list.
    Word,
    /// A Rust file whose tokens are the same at both ends: only comments or layout changed.
    Comment,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Word => "word",
            Kind::Comment => "comment",
        }
    }
}

/// The base's word list from the project's clone `clone`: `None` when a place cannot be read.
pub fn word_list(clone: &Path, base: &str) -> Option<Vec<String>> {
    match design_approval::places(clone, base, &WORD_FILES) {
        Err(_) => None,
        Ok(None) => Some(Vec::new()),
        Ok(Some(entries)) => Some(entries.into_iter().map(|(e, _)| e).collect()),
    }
}

/// The changed paths of `from..to`, each with its kind, when the change holds only words or
/// comments; `None` when it holds anything else or anything the rule cannot decide. `clone` is
/// the project's clone, where the base's lists are read; `git` makes a `git` command on the
/// repository that holds `from`, `to` and `base` (the run's own), from which only objects are read.
pub fn classify(
    clone: &Path,
    git: &dyn Fn() -> Command,
    base: &str,
    from: &str,
    to: &str,
) -> Option<Vec<(String, Kind)>> {
    let out = classify_inner(clone, git, base, from, to);
    // The spans of each parse stay in a table of this thread until it is cleared.
    proc_macro2::extra::invalidate_current_thread_spans();
    out
}

fn classify_inner(
    clone: &Path,
    git: &dyn Fn() -> Command,
    base: &str,
    from: &str,
    to: &str,
) -> Option<Vec<(String, Kind)>> {
    let id = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !id(base) || !id(from) || !id(to) || from == to {
        return None;
    }
    let run = |args: &[&str]| -> Option<Vec<u8>> {
        let o = git().args(args).output().ok()?;
        o.status.success().then_some(o.stdout)
    };
    // `from` is an ancestor of `to`: git answers exit 0 alone for yes.
    let ancestor = git()
        .args(["merge-base", "--is-ancestor", from, to])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    if ancestor.code() != Some(0) {
        return None;
    }
    let trust = design_approval::trust_list(clone, base)?;
    let words = word_list(clone, base)?;
    let raw = run(&[
        "diff",
        "--raw",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=none",
        "--abbrev=40",
        from,
        to,
    ])?;
    let entries = raw_entries(&raw)?;
    if entries.is_empty() {
        return None;
    }
    let declared = declared(&run, base, to)?;
    let existing = |p: &str| design_approval::existing_test(clone, base, p);
    // A blob read as text: UTF-8 with no NUL byte, so that no reader of its diff can be shown it
    // as binary; any other blob is not decided.
    let blob = |sha: &str| -> Option<String> {
        String::from_utf8(run(&["cat-file", "blob", sha])?)
            .ok()
            .filter(|t| !t.contains('\0'))
    };
    let mut out = Vec::new();
    for e in entries {
        let p = e.path.as_str();
        if design_approval::touches(p, &trust, &existing)
            || gate::is_test(p)
            || declared.iter().any(|d| d == p)
        {
            return None;
        }
        let (old, new) = (blob(&e.old)?, blob(&e.new)?);
        let rust = p.ends_with(".rs");
        if rust && (gate::holds_tests(&old) || gate::holds_tests(&new)) {
            return None;
        }
        let ext = p
            .rsplit('/')
            .next()
            .and_then(|n| n.rsplit_once('.'))
            .map(|(_, x)| x);
        let listed = words.iter().any(|w| design_approval::overlaps(w, p));
        if listed && ext.is_some_and(|x| WORD_EXTS.contains(&x)) {
            out.push((e.path, Kind::Word));
        } else if rust && same_tokens(&old, &new)? {
            out.push((e.path, Kind::Comment));
        } else {
            return None;
        }
    }
    Some(out)
}

/// Whether two Rust sources lex to the same tokens; `None` when either does not lex, or when the
/// tokens moved (a line or column of one differs) and either may read its place in the source
/// (`reads_place`): there a moved token can be a changed value. Tokens that keep every place read
/// the same places as before.
fn same_tokens(old: &str, new: &str) -> Option<bool> {
    let a = old.parse::<proc_macro2::TokenStream>().ok()?;
    let b = new.parse::<proc_macro2::TokenStream>().ok()?;
    if a.to_string() != b.to_string() {
        return Some(false);
    }
    if places(a.clone()) != places(b.clone()) && (reads_place(a) || reads_place(b)) {
        return None;
    }
    Some(true)
}

/// The start and end of every token and group delimiter of `tokens`, in order.
fn places(tokens: proc_macro2::TokenStream) -> Vec<(usize, usize, usize, usize)> {
    use proc_macro2::TokenTree;
    let at = |s: proc_macro2::Span| {
        let (a, b) = (s.start(), s.end());
        (a.line, a.column, b.line, b.column)
    };
    let mut out = Vec::new();
    for t in tokens {
        match t {
            TokenTree::Group(g) => {
                out.push(at(g.span_open()));
                out.extend(places(g.stream()));
                out.push(at(g.span_close()));
            }
            other => out.push(at(other.span())),
        }
    }
    out
}

/// The built-in attributes that read no place in the source: a macro of the crate cannot take
/// these names, and none of them expands to code that reads a span. Any other attribute (a
/// `derive`, `cfg_attr`, a procedural attribute) may run a macro that reads a span's line.
const PLACELESS_ATTRIBUTES: &[&str] = &[
    "doc",
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "cfg",
    "inline",
    "must_use",
    "non_exhaustive",
    "repr",
    "deprecated",
    "test",
];

/// Whether `tokens` may read a place in their source as a value, at any depth: any `Location`
/// (`std::panic::Location::caller()` and the like); any macro call (a name, `!`, then a group),
/// whatever its name, since a macro of the crate may take any name and wrap `line!()`; or any
/// attribute other than `PLACELESS_ATTRIBUTES`.
fn reads_place(tokens: proc_macro2::TokenStream) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, t) in trees.iter().enumerate() {
        match t {
            TokenTree::Group(g) if reads_place(g.stream()) => return true,
            TokenTree::Ident(id) => {
                if *id == "Location" {
                    return true;
                }
                let bang =
                    matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!');
                let call = matches!(trees.get(i + 2), Some(TokenTree::Group(_)));
                if bang && call {
                    return true;
                }
            }
            TokenTree::Punct(p) if p.as_char() == '#' => {
                // `#[...]` or `#![...]`: the attribute's first name.
                let at = match trees.get(i + 1) {
                    Some(TokenTree::Punct(b)) if b.as_char() == '!' => i + 2,
                    _ => i + 1,
                };
                if let Some(TokenTree::Group(g)) = trees.get(at)
                    && g.delimiter() == Delimiter::Bracket
                {
                    // The attribute is a built-in one only when its name stands alone: followed by
                    // nothing, `=` or its arguments, never by `::` (`#[doc::here]` is a path to a
                    // macro).
                    let inner: Vec<TokenTree> = g.stream().into_iter().take(2).collect();
                    let name = match inner.first() {
                        Some(TokenTree::Ident(n)) => n.to_string(),
                        _ => String::new(),
                    };
                    let alone = match inner.get(1) {
                        None | Some(TokenTree::Group(_)) => true,
                        Some(TokenTree::Punct(p)) => p.as_char() == '=',
                        _ => false,
                    };
                    if !alone || !PLACELESS_ATTRIBUTES.contains(&name.as_str()) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// One entry of `git diff --raw -z --abbrev=40`.
struct Entry {
    old: String,
    new: String,
    path: String,
}

/// The entries of `git diff --raw -z` output, each a modification of a regular file that keeps its
/// mode; `None` for any other entry or any record not of git's exact form
/// `:<old mode> <new mode> <old id> <new id> <status>\0<path>\0`.
fn raw_entries(raw: &[u8]) -> Option<Vec<Entry>> {
    let mut fields = raw.split(|b| *b == 0);
    let mut out = Vec::new();
    loop {
        let head = match fields.next() {
            None => break,
            Some([]) => {
                // Only the empty piece after the last NUL may end the output.
                if fields.next().is_some() {
                    return None;
                }
                break;
            }
            Some(h) => std::str::from_utf8(h).ok()?,
        };
        let path = std::str::from_utf8(fields.next()?).ok()?;
        let head = head.strip_prefix(':')?;
        let parts: Vec<&str> = head.split(' ').collect();
        let [old_mode, new_mode, old, new, status] = parts[..] else {
            return None;
        };
        let id = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if status != "M"
            || old_mode != new_mode
            || !(old_mode == "100644" || old_mode == "100755")
            || !id(old)
            || !id(new)
            || !design_approval::plain(path)
            || path.ends_with('/')
        {
            return None;
        }
        out.push(Entry {
            old: old.to_string(),
            new: new.to_string(),
            path: path.to_string(),
        });
    }
    Some(out)
}

/// The paths the `Acceptance-Test` and `Acceptance-Kept` trailers of `base..to` declare; `None`
/// when git cannot be read.
fn declared(run: &dyn Fn(&[&str]) -> Option<Vec<u8>>, base: &str, to: &str) -> Option<Vec<String>> {
    let format = format!(
        "--format=%(trailers:key={},key={},valueonly,separator=%x1f)%x1e",
        gate::TRAILER,
        gate::KEPT_TRAILER
    );
    let out = run(&["log", "--no-color", &format, &format!("{base}..{to}")])?;
    let text = String::from_utf8(out).ok()?;
    Some(
        text.split(['\x1e', '\x1f', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::same_tokens;

    #[test]
    fn a_comment_above_a_place_reading_macro_is_not_decided() {
        for body in [
            "fn f() -> u32 { line!() }",
            "fn f() -> u32 { core::column!() }",
            "fn f() -> u32 { std::panic::Location::caller().line() }",
            "mod m { fn f() -> u32 { [line ! ()][0] } }",
            // A macro of the crate, defined elsewhere, may wrap `line!()`, whatever its name.
            "fn f() -> u32 { here!() }",
            "fn f() -> u32 { crate::here![] }",
            "use crate::println; fn f() { println!(\"x\") }",
            "fn f() -> u32 { json!({}) }",
            // A derive or a procedural attribute may read a span's line.
            "#[derive(Here)] struct S;",
            "#[crate::here] fn f() {}",
            "#[cfg_attr(test, here)] fn f() {}",
            // A path that starts with a built-in name is a macro's path.
            "#[doc::here] fn f() {}",
            "#[allow::here(x)] fn f() {}",
            "#![doc::here] fn f() {}",
            // A built-in attribute's value may itself call a macro.
            "#[doc = here!()] fn f() {}",
        ] {
            let moved = format!("// A comment that moves it.\n{body}");
            assert_eq!(same_tokens(body, &moved), None, "{body}");
        }
    }

    #[test]
    fn a_comment_that_moves_no_token_is_decided_whatever_the_file_reads() {
        let a = "fn f() -> u32 { here!() + line!() } // one";
        let b = "fn f() -> u32 { here!() + line!() } // two, longer";
        assert_eq!(same_tokens(a, b), Some(true));
    }

    #[test]
    fn a_comment_elsewhere_is_the_same_tokens() {
        let a =
            "// one\n/// Counts.\n#[allow(dead_code)]\nfn line_count(line: u32) -> u32 { line }";
        let b = "// two\n/* more */\n/// Counts.\n#[allow(dead_code)]\nfn line_count(line: u32) -> u32 { line }";
        assert_eq!(same_tokens(a, b), Some(true));
        let c = "// one\nfn f(a: u32, b: u32) -> bool { a != (b) }";
        assert_eq!(same_tokens(c, &format!("// two\n{c}")), Some(true));
        assert_eq!(same_tokens(a, "fn line_count() -> u32 { 2 }"), Some(false));
    }
}
