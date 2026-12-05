//! Issue 617: every `gh api graphql` call in src/daemon names github.com as its host.
//!
//! Without `--hostname github.com`, `gh api graphql` uses the host gh resolves from its own
//! config and environment, which is not necessarily github.com. This test reads the source of
//! every `*.rs` file under src/daemon and finds each `gh api graphql` call site: the string
//! literal `"api"` followed by the literal `"graphql"` and then by a further literal (an argument
//! list being built). Each one must go on with the literals `"--hostname"` and `"github.com"`.
//!
//! A `"graphql"` literal that does not follow `"api"`, or one that is not followed by a further
//! argument, is a form this reader does not know, and fails too: a new way of building the
//! arguments must be taught here, not passed over. The one exception (Issue 895) is a list that
//! ends at `"graphql"` as a top-level operand of `assert_eq!` or `assert_ne!`, a unit test's
//! assertion on the arguments; a list ending there anywhere else may get its arguments in a later
//! step, which this reader does not follow, so it fails.
//! Comments are dropped before the source is read.

use std::path::{Path, PathBuf};

/// A piece of source: a string literal's value, or the code between two literals.
#[derive(Debug)]
enum Piece {
    Lit { value: String, line: usize },
    Code(String),
}

/// The source cut into string literals and the code between them, comments dropped.
fn pieces(src: &str) -> Vec<Piece> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut code = String::new();
    let mut line = 1;
    let mut i = 0;
    let flush = |code: &mut String, out: &mut Vec<Piece>| {
        if !code.is_empty() {
            out.push(Piece::Code(std::mem::take(code)));
        }
    };
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < b.len() {
                if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if b[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            code.push(' ');
            continue;
        }
        let ident_before = i > 0 && (b[i - 1].is_alphanumeric() || b[i - 1] == '_');
        // A raw string: r"..", r#".."#, br#".."#.
        if !ident_before && (c == 'r' || (c == 'b' && next == Some('r'))) {
            let mut j = if c == 'b' { i + 2 } else { i + 1 };
            let mut hashes = 0;
            while b.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) == Some(&'"') {
                let start_line = line;
                let mut value = String::new();
                j += 1;
                loop {
                    if j >= b.len() {
                        break;
                    }
                    if b[j] == '"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&'#')) {
                        j += 1 + hashes;
                        break;
                    }
                    if b[j] == '\n' {
                        line += 1;
                    }
                    value.push(b[j]);
                    j += 1;
                }
                flush(&mut code, &mut out);
                out.push(Piece::Lit {
                    value,
                    line: start_line,
                });
                i = j;
                continue;
            }
        }
        if c == '"' {
            let start_line = line;
            let mut value = String::new();
            let mut j = i + 1;
            while j < b.len() && b[j] != '"' {
                if b[j] == '\\' {
                    value.push(b[j]);
                    j += 1;
                }
                if j < b.len() {
                    if b[j] == '\n' {
                        line += 1;
                    }
                    value.push(b[j]);
                }
                j += 1;
            }
            flush(&mut code, &mut out);
            out.push(Piece::Lit {
                value,
                line: start_line,
            });
            i = j + 1;
            continue;
        }
        if c == '\'' {
            // A char literal ('x', '\'', '"', '\u{..}'), else a lifetime.
            if next == Some('\\') {
                let mut j = i + 2;
                j += 1;
                while j < b.len() && b[j] != '\'' {
                    j += 1;
                }
                code.push_str("' '");
                i = j + 1;
                continue;
            }
            if b.get(i + 2) == Some(&'\'') {
                code.push_str("' '");
                i += 3;
                continue;
            }
        }
        if c == '\n' {
            line += 1;
        }
        code.push(c);
        i += 1;
    }
    flush(&mut code, &mut out);
    out
}

/// Whether the code between two literals only separates arguments of one list: a comma, after
/// an optional conversion of the literal before it.
fn separator(code: &str) -> bool {
    let s: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        s.as_str(),
        "," | ".to_string(),"
            | ".into(),"
            | ".to_owned(),"
            | "String::from("
            | "),"
            | "),String::from("
    )
}

/// The literal at `pieces[k + 1]` when the code at `pieces[k]` only separates it from the one
/// before.
fn next_arg(p: &[Piece], k: usize) -> Option<&str> {
    match (p.get(k), p.get(k + 1)) {
        (Some(Piece::Code(c)), Some(Piece::Lit { value, .. })) if separator(c) => Some(value),
        _ => None,
    }
}

/// The literal before the one at `pieces[k]`, when only a separator stands between them.
fn prev_arg(p: &[Piece], k: usize) -> Option<&str> {
    if k < 2 {
        return None;
    }
    match (&p[k - 2], &p[k - 1]) {
        (Piece::Lit { value, .. }, Piece::Code(c)) if separator(c) => Some(value),
        _ => None,
    }
}

/// Whether the code after a list's last literal closes the list, after an optional conversion of
/// that literal (only to name the problem).
fn ends_list(p: &[Piece], k: usize) -> bool {
    match p.get(k) {
        Some(Piece::Code(c)) => {
            let s: String = c.chars().filter(|c| !c.is_whitespace()).collect();
            let s = [".to_string()", ".into()", ".to_owned()", ")"]
                .iter()
                .find_map(|conv| s.strip_prefix(conv))
                .unwrap_or(&s);
            s.starts_with(']') || s.starts_with(",]")
        }
        _ => false,
    }
}

/// Issue 895: whether the list holding `"api", "graphql"` (the `"graphql"` literal at
/// `pieces[k]`) ends there as a top-level operand of `assert_eq!` or `assert_ne!`. The code before
/// `"api"`, cut after its last `;`, `{` or `}`, must open the macro and then the list after a
/// comma, with every `()` and `[]` between them balanced (the list is not an argument of a call
/// inside the assertion) and no comma outside them (the list is the second argument, not a
/// message's); the code after `"graphql"` must close the list and the macro.
fn assertion_operand(p: &[Piece], k: usize) -> bool {
    let squeeze = |c: &str| -> String { c.chars().filter(|c| !c.is_whitespace()).collect() };
    let Some(Piece::Code(before)) = k.checked_sub(3).and_then(|i| p.get(i)) else {
        return false;
    };
    let Some(Piece::Code(after)) = p.get(k + 1) else {
        return false;
    };
    let after = squeeze(after);
    if !(after.starts_with("])") || after.starts_with(",])")) {
        return false;
    }
    let before = squeeze(before);
    let stmt = match before.rfind([';', '{', '}']) {
        Some(i) => &before[i + 1..],
        None => &before[..],
    };
    let Some(inner) = ["assert_eq!(", "assert_ne!("]
        .iter()
        .find_map(|m| stmt.strip_prefix(m))
        .and_then(|s| s.strip_suffix(",["))
    else {
        return false;
    };
    let (mut paren, mut square) = (0i32, 0i32);
    for c in inner.chars() {
        match c {
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => square += 1,
            ']' => square -= 1,
            // A comma outside every bracket: the list is not the second argument.
            ',' if paren == 0 && square == 0 => return false,
            _ => {}
        }
        if paren < 0 || square < 0 {
            return false;
        }
    }
    paren == 0 && square == 0
}

/// What one file holds: (call sites seen, the problems found, each with its line).
fn read_file(path: &Path, src: &str) -> (usize, Vec<String>) {
    let p = pieces(src);
    let mut calls = 0;
    let mut bad = Vec::new();
    for (k, piece) in p.iter().enumerate() {
        let Piece::Lit { value, line } = piece else {
            continue;
        };
        if value != "graphql" {
            continue;
        }
        let at = format!("{}:{line}", path.display());
        if prev_arg(&p, k) != Some("api") {
            bad.push(format!(
                "{at}: a \"graphql\" literal not right after \"api\": a form this test cannot read"
            ));
            continue;
        }
        match next_arg(&p, k + 1) {
            None if assertion_operand(&p, k) => {}
            None if ends_list(&p, k + 1) => bad.push(format!(
                "{at}: `api graphql` with no argument after it outside an assertion: arguments \
                 added in a later step are a form this test cannot read"
            )),
            None => bad.push(format!(
                "{at}: `api graphql` followed by code this test cannot read"
            )),
            Some(first) => {
                calls += 1;
                let second = next_arg(&p, k + 3);
                if first != "--hostname" || second != Some("github.com") {
                    bad.push(format!(
                        "{at}: `gh api graphql` without `--hostname github.com` right after it \
                         (next arguments: {first:?}, {second:?})"
                    ));
                }
            }
        }
    }
    (calls, bad)
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_daemon_graphql_call_names_github_com() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rs_files(&root.join("src/daemon"), &mut files);
    let mut calls = 0;
    let mut bad = Vec::new();
    for path in &files {
        let src = std::fs::read_to_string(path).expect("read source");
        let (n, b) = read_file(path.strip_prefix(root).unwrap_or(path), &src);
        calls += n;
        bad.extend(b);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // The read, enqueue, dequeue read, queue read and dequeue mutation of merge.rs, and the
    // batched and state reads of prwatch.rs: a reader that finds fewer has stopped reading.
    assert!(calls >= 7, "only {calls} `gh api graphql` call sites found");
}

#[test]
fn the_reader_knows_a_call_with_and_without_the_host() {
    let good = r#"call(p, &["api", "graphql", "--hostname", "github.com", "-f", &q]);
        let v = vec!["api".to_string(), "graphql".into(), "--hostname".into(), "github.com".into(), "-f".into()];"#;
    assert_eq!(read_file(Path::new("good.rs"), good), (2, vec![]));

    let missing = "call(p, &[\n\"api\",\n// a comment \"--hostname\"\n\"graphql\",\n\"-f\", &q]);";
    let (n, b) = read_file(Path::new("m.rs"), missing);
    assert_eq!(n, 1);
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].starts_with("m.rs:4:"), "{b:?}");

    // An assertion on a list that ends after "graphql" is not a call.
    let assertion = r#"assert_eq!(&a[..2], ["api", "graphql"]);"#;
    assert_eq!(read_file(Path::new("a.rs"), assertion), (0, vec![]));

    // A form the reader does not know fails rather than passing over.
    let other = r#"args.push("graphql"); let x = ["api", "graphql", host, "-f"];"#;
    let (n, b) = read_file(Path::new("o.rs"), other);
    assert_eq!((n, b.len()), (0, 2), "{b:?}");

    // A quote inside a char literal or a raw string does not start a literal.
    let tricky =
        "let c = '\"'; let s = r#\"say \"graphql\"\"#; call(&[\"api\", \"graphql\", \"-f\"]);";
    let (n, b) = read_file(Path::new("t.rs"), tricky);
    assert_eq!((n, b.len()), (1, 1), "{b:?}");
}

#[test]
fn the_reader_fails_arguments_added_later() {
    let later = "added in a later step";
    // A list ending at "graphql" whose arguments are added afterwards fails, even when the later
    // step adds the host: the reader does not follow it.
    for src in [
        r#"let mut args = vec!["api", "graphql"]; args.extend(["-f", q]);"#,
        r#"let mut a = vec!["api".to_string(), "graphql".into()];
           a.push("--hostname".into()); a.push("github.com".into());"#,
        r#"call(p, &["api", "graphql"]);"#,
    ] {
        let (n, b) = read_file(Path::new("l.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
        assert!(b[0].contains(later), "{b:?}");
    }

    // A list inside a call nested in an assertion is not the assertion's operand.
    for src in [
        r#"assert_eq!(run(&["api", "graphql"]), 0);"#,
        r#"assert_eq!(v, ["api", "graphql"].len());"#,
        r#"assert!(v == ["api", "graphql"]);"#,
    ] {
        let (n, b) = read_file(Path::new("n.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
    }

    // A list after the second argument (a message's format arguments) is not a compared operand.
    let src = r#"assert_eq!(a, b, message!(), ["api", "graphql"]);"#;
    let (n, b) = read_file(Path::new("f.rs"), src);
    assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");

    // A top-level operand of assert_eq! or assert_ne! is an assertion, not a call.
    for src in [
        r#"assert_eq!(&a[..2], ["api", "graphql"]);"#,
        r#"let x = 1; assert_ne!(v, [
            "api",
            "graphql",
        ]);"#,
        r#"{ assert_eq!(f(&g[..2]), ["api", "graphql"]) }"#,
    ] {
        assert_eq!(read_file(Path::new("a.rs"), src), (0, vec![]), "{src}");
    }
}
