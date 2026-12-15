//! Issue 891: every `gh api` call in src/daemon, REST and GraphQL alike, names github.com as its
//! host.
//!
//! Without `--hostname github.com`, `gh api` uses the host gh resolves from its own config and
//! environment, which is not necessarily github.com. tests/gh_graphql_hostname.rs (Issue 617)
//! holds the GraphQL calls to the host right after `graphql`; this test reads every `gh api` call.
//! It reads the source of every `*.rs` file under src/daemon and finds each string literal
//! `"api"`. Each must open an argument list (the code before it ends with `[`), and that list must
//! hold, at its own level, the literal `"--hostname"` with the literal `"github.com"` right after
//! it, wherever in the list they stand. A pair inside a nested call (`format!(..)` and the like) is
//! not the list's own and does not count.
//!
//! An `"api"` literal that does not open a list is a form this reader does not know, and fails: a
//! new way of building the arguments must be taught here, not passed over. The one exception is a
//! list that is a top-level operand of `assert_eq!` or `assert_ne!`, a unit test's assertion on
//! the arguments (as Issue 895 allows for the GraphQL reader); a list without the host anywhere
//! else may get it in a later step, which this reader does not follow, so it fails.
//! Comments are dropped before the source is read.

// source-scan: yes

use std::path::{Path, PathBuf};

/// A piece of source: a string literal's value, or the code between two literals.
#[derive(Debug)]
enum Piece {
    Lit { value: String, line: usize },
    Code(String),
}

/// The source cut into string literals and the code between them, comments dropped, char
/// literals written as `' '`.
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
            // A char literal ('x', '\'', '"', '\u{..}', '[', ')'), else a lifetime.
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

fn squeeze(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Whether the code between two literals only separates arguments of one list: a comma, after
/// an optional conversion of the literal before it.
fn separator(code: &str) -> bool {
    matches!(
        squeeze(code).as_str(),
        "," | ".to_string(),"
            | ".into(),"
            | ".to_owned(),"
            | "String::from("
            | "),"
            | "),String::from("
    )
}

/// The list opened just before the literal at `pieces[k]`: the literals at the list's own level,
/// as indexes into `pieces`, and the code that follows the list's closing `]` in the piece that
/// closes it; `None` when the list does not close.
fn list_from(p: &[Piece], k: usize) -> Option<(Vec<usize>, String)> {
    let mut own = vec![k];
    let mut depth = 0i32;
    for (j, piece) in p.iter().enumerate().skip(k + 1) {
        match piece {
            Piece::Lit { .. } => {
                if depth == 0 {
                    own.push(j);
                }
            }
            Piece::Code(c) => {
                for (at, ch) in c.char_indices() {
                    match ch {
                        '(' | '[' | '{' => depth += 1,
                        ')' | ']' | '}' => {
                            depth -= 1;
                            if depth < 0 {
                                return (ch == ']').then(|| (own, c[at + 1..].to_string()));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    None
}

/// Whether the list's own literals hold `"--hostname"` with `"github.com"` as the next argument.
fn names_the_host(p: &[Piece], own: &[usize]) -> bool {
    own.windows(2).any(|w| {
        let (a, b) = (w[0], w[1]);
        let lit = |i: usize| match &p[i] {
            Piece::Lit { value, .. } => value.as_str(),
            Piece::Code(_) => "",
        };
        let between = match &p[a + 1] {
            Piece::Code(c) => separator(c),
            Piece::Lit { .. } => false,
        };
        b == a + 2 && between && lit(a) == "--hostname" && lit(b) == "github.com"
    })
}

/// Whether the list that the `"api"` literal at `pieces[k]` opens (closing with `after` behind
/// it) is a top-level operand of `assert_eq!` or `assert_ne!`. The code before `"api"`, cut after
/// its last `;`, `{` or `}`, must open the macro and then the list after a comma, with every `()`
/// and `[]` between them balanced (the list is not an argument of a call inside the assertion) and
/// no comma outside them (the list is the second argument, not a message's); the code after the
/// list must close the macro.
fn assertion_operand(p: &[Piece], k: usize, after: &str) -> bool {
    let Some(Piece::Code(before)) = k.checked_sub(1).and_then(|i| p.get(i)) else {
        return false;
    };
    if !squeeze(after).starts_with(')') {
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

/// What one file holds: (calls seen, the problems found, each with its line).
fn read_file(path: &Path, src: &str) -> (usize, Vec<String>) {
    let p = pieces(src);
    let mut calls = 0;
    let mut bad = Vec::new();
    for (k, piece) in p.iter().enumerate() {
        let Piece::Lit { value, line } = piece else {
            continue;
        };
        if value != "api" {
            continue;
        }
        let at = format!("{}:{line}", path.display());
        let opens = matches!(
            k.checked_sub(1).and_then(|i| p.get(i)),
            Some(Piece::Code(c)) if squeeze(c).ends_with('[')
        );
        let list = if opens { list_from(&p, k) } else { None };
        let Some((own, after)) = list else {
            bad.push(format!(
                "{at}: an \"api\" literal that does not open an argument list: a form this test \
                 cannot read"
            ));
            continue;
        };
        if names_the_host(&p, &own) {
            calls += 1;
        } else if !assertion_operand(&p, k, &after) {
            bad.push(format!(
                "{at}: `gh api` without `--hostname github.com` in its argument list"
            ));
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
fn every_daemon_gh_api_call_names_github_com() {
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
    // The 7 GraphQL calls of merge.rs and prwatch.rs, and the REST calls: the land call of
    // merge.rs, 2 of gate.rs, 8 of prwatch.rs, 2 of required_checks.rs, 4 of approved_steps.rs,
    // 2 of pr_open.rs and 16 of setup.rs. A reader that finds fewer has stopped reading.
    assert!(calls >= 42, "only {calls} `gh api` calls found");
}

#[test]
fn the_reader_knows_a_call_with_and_without_the_host() {
    // The host anywhere in the list's own arguments, in an array or a vec of Strings.
    let good = r#"call(p, &["api", &format!("repos/{r}/x"), "--hostname", "github.com"]);
        call(p, &["api", "--hostname", "github.com", &path]);
        call(p, &["api", "graphql", "--hostname", "github.com", "-f", &q]);
        let v = vec!["api".to_string(), "-X".into(), "--hostname".into(), "github.com".into()];"#;
    assert_eq!(read_file(Path::new("good.rs"), good), (4, vec![]));

    let missing = "call(p, &[\n\"api\",\n// a comment \"--hostname\", \"github.com\"\n&path]);";
    let (n, b) = read_file(Path::new("m.rs"), missing);
    assert_eq!(n, 0);
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].starts_with("m.rs:2:"), "{b:?}");

    // The pair split, reversed, or with another host is not the host.
    for src in [
        r#"call(p, &["api", "--hostname", &path, "github.com"]);"#,
        r#"call(p, &["api", "github.com", "--hostname", &path]);"#,
        r#"call(p, &["api", "--hostname", "example.com", &path]);"#,
    ] {
        let (n, b) = read_file(Path::new("s.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
    }

    // A quote, a bracket or a paren inside a char literal or a raw string does not count.
    let tricky = "let c = ']'; let d = '\"'; let s = r#\"say \"api\"\"#; \
                  call(&[\"api\", &f(')'), \"--hostname\", \"github.com\"]);";
    assert_eq!(read_file(Path::new("t.rs"), tricky), (1, vec![]));
}

#[test]
fn the_reader_fails_forms_it_cannot_read() {
    // The pair inside a nested call is not the list's own.
    for src in [
        r#"call(p, &["api", &f("--hostname", "github.com")]);"#,
        r#"call(p, &["api", &format!("{}", ["--hostname", "github.com"].len())]);"#,
    ] {
        let (n, b) = read_file(Path::new("n.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
    }

    // An "api" literal that opens no list, or a list given its host in a later step, fails.
    for src in [
        r#"args.push("api"); args.push("--hostname"); args.push("github.com");"#,
        r#"let a = ("api", "--hostname", "github.com");"#,
        r#"let mut a = vec!["api", &path]; a.extend(["--hostname", "github.com"]);"#,
        r#"call(p, &[x, "api", "--hostname", "github.com"]);"#,
    ] {
        let (n, b) = read_file(Path::new("l.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
    }

    // A list inside a call nested in an assertion, or after its second argument, is a call.
    for src in [
        r#"assert_eq!(run(&["api", "graphql"]), 0);"#,
        r#"assert_eq!(v, ["api", "x"].len());"#,
        r#"assert!(v == ["api", "x"]);"#,
        r#"assert_eq!(a, b, message!(), ["api", "x"]);"#,
    ] {
        let (n, b) = read_file(Path::new("a.rs"), src);
        assert_eq!((n, b.len()), (0, 1), "{src}: {b:?}");
    }

    // A top-level operand of assert_eq! or assert_ne! is an assertion, not a call.
    for src in [
        r#"assert_eq!(&graphql[..2], ["api", "graphql"]);"#,
        r#"let x = 1; assert_ne!(v, [
            "api",
            &path,
        ]);"#,
    ] {
        assert_eq!(read_file(Path::new("o.rs"), src), (0, vec![]), "{src}");
    }
}
