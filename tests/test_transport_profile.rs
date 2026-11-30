//! Issue 945 (docs/design/test-transports.md, B2 and section 4.1): the tests whose subject is the
//! Unix socket live in a module `unix_socket` of their file, and the nextest profile `worker`
//! leaves exactly those out, so a worker runs every other test in its sandbox, which refuses
//! `socket(AF_UNIX)`. The default profile, which CI's tests job runs, still runs all of them.
//!
//! (1) A static check: every call of a Unix listener's bind or a Unix stream's connect in a file
//! under tests/ lies inside a `mod unix_socket { ... }` block. Comments and literals are blanked
//! first, so this file's own patterns (in string literals) are not found.
//! (2) `cargo nextest list` of the targets that hold such a module, under `default` and `worker`.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The calls that open a Unix socket, spelled in literals so that this file holds none.
const CALLS: [&str; 2] = ["UnixListener::bind", "UnixStream::connect"];
/// The module the Unix-only tests live in.
const MODULE: &str = "unix_socket";
/// Targets that must keep a Unix-only module (section 4 of the decision note).
const MUST_HOLD: [&str; 4] = [
    "base_connect",
    "real_base_wire",
    "up_approval_key_not_sessions",
    "up_older_server_started",
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under `dir`, recursively, sorted.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// `src` with every comment and every string, raw string, byte string and char literal replaced
/// by spaces (newlines kept), so that lines and offsets stay where they were.
fn blank(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    let wipe = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to.min(b.len())] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if c == b'/' && next == Some(b'/') {
            let end = src[i..].find('\n').map_or(b.len(), |n| i + n);
            wipe(&mut out, i, end);
            i = end;
        } else if c == b'/' && next == Some(b'*') {
            let mut depth = 0;
            let start = i;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            wipe(&mut out, start, i);
        } else if (c == b'r' || (c == b'b' && next == Some(b'r')))
            && !prev_is_ident(b, i)
            && raw_start(b, if c == b'b' { i + 1 } else { i }).is_some()
        {
            let r = if c == b'b' { i + 1 } else { i };
            let (hashes, body) = raw_start(b, r).unwrap();
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let end = b[body..]
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .map_or(b.len(), |n| body + n + close.len());
            wipe(&mut out, i, end);
            i = end;
        } else if c == b'"' || (c == b'b' && next == Some(b'"') && !prev_is_ident(b, i)) {
            let start = i;
            i += if c == b'b' { 2 } else { 1 };
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            wipe(&mut out, start, i);
        } else if c == b'\'' {
            // A char literal ('x', '\n', '\u{..}'), or else a lifetime, left as it is.
            let end = if next == Some(b'\\') {
                src[i + 2..].find('\'').map(|n| i + 2 + n + 1)
            } else {
                let ch = src[i + 1..].chars().next();
                ch.and_then(|ch| {
                    let after = i + 1 + ch.len_utf8();
                    (b.get(after) == Some(&b'\'')).then_some(after + 1)
                })
            };
            match end {
                Some(end) => {
                    wipe(&mut out, i, end);
                    i = end;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn prev_is_ident(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
}

/// At `r`, an `r` that opens a raw string (`r"`, `r#"`, ...): the count of `#` and where the body
/// starts.
fn raw_start(b: &[u8], r: usize) -> Option<(usize, usize)> {
    if b.get(r) != Some(&b'r') {
        return None;
    }
    let mut j = r + 1;
    while b.get(j) == Some(&b'#') {
        j += 1;
    }
    (b.get(j) == Some(&b'"')).then_some((j - r - 1, j + 1))
}

/// The byte spans of every `mod unix_socket { ... }` block of the blanked text.
fn module_spans(code: &str) -> Vec<(usize, usize)> {
    let b = code.as_bytes();
    let mut spans = Vec::new();
    let head = format!("mod {MODULE}");
    let mut from = 0;
    while let Some(n) = code[from..].find(&head) {
        let at = from + n;
        from = at + head.len();
        let before_ok = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_');
        let rest = code[from..].trim_start();
        if !before_ok || !rest.starts_with('{') {
            continue;
        }
        let open = code.len() - rest.len();
        let mut depth = 0usize;
        let mut end = code.len();
        for (k, &c) in b.iter().enumerate().skip(open) {
            match c {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = k;
                        break;
                    }
                }
                _ => {}
            }
        }
        spans.push((open, end));
    }
    spans
}

struct Scan {
    /// `file:line: call` of every call outside a `unix_socket` module.
    outside: Vec<String>,
    /// The test targets (file stems of tests/*.rs) that hold a `unix_socket` module.
    targets: BTreeSet<String>,
}

fn scan() -> Scan {
    let tests = root().join("tests");
    let mut outside = Vec::new();
    let mut targets = BTreeSet::new();
    for file in rust_files(&tests) {
        let src = std::fs::read_to_string(&file).unwrap();
        let code = blank(&src);
        let spans = module_spans(&code);
        let shown = file.strip_prefix(root()).unwrap().display().to_string();
        if !spans.is_empty() && file.parent() == Some(tests.as_path()) {
            targets.insert(file.file_stem().unwrap().to_string_lossy().into_owned());
        }
        for call in CALLS {
            let mut from = 0;
            while let Some(n) = code[from..].find(call) {
                let at = from + n;
                from = at + call.len();
                if !spans.iter().any(|&(a, z)| a < at && at < z) {
                    let line = code[..at].matches('\n').count() + 1;
                    outside.push(format!("{shown}:{line}: {call}"));
                }
            }
        }
    }
    Scan { outside, targets }
}

#[test]
fn the_lexer_blanks_literals_and_comments_and_finds_module_blocks() {
    let call = CALLS[0];
    let src = format!(
        "// {call}\nlet a = \"{call}\";\nlet b = r#\"{call} \"x\"\"#;\nlet c = '{{';\n\
         fn f<'a>(x: &'a str) {{}}\nmod {MODULE} {{\n    fn g() {{ {call}(p); }}\n}}\n{call}(q);\n"
    );
    let code = blank(&src);
    assert_eq!(code.len(), src.len());
    assert_eq!(code.matches(call).count(), 2, "{code}");
    let spans = module_spans(&code);
    assert_eq!(spans.len(), 1, "{code}");
    let first = code.find(call).unwrap();
    let last = code.rfind(call).unwrap();
    assert!(spans[0].0 < first && first < spans[0].1);
    assert!(last > spans[0].1);
}

#[test]
fn every_unix_socket_call_in_tests_is_in_a_unix_socket_module() {
    let s = scan();
    assert!(
        s.outside.is_empty(),
        "calls that open a Unix socket outside a `mod {MODULE}` block (a worker's sandbox refuses \
         them; move the stand-in to tests/common/stand_in.rs or the test into the module):\n{}",
        s.outside.join("\n")
    );
}

/// `cargo nextest list` of `targets` under `profile`: test name (`<target>::<test>`) to its
/// filter-match (`matches`, or `mismatch <reason>`).
fn listed(profile: &str, targets: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut c = Command::new(env!("CARGO"));
    c.current_dir(root()).args([
        "nextest",
        "list",
        "--locked",
        "--message-format",
        "json",
        "--profile",
        profile,
    ]);
    for t in targets {
        c.args(["--test", t]);
    }
    let out = c.output().expect("cargo nextest runs");
    assert!(
        out.status.success(),
        "cargo nextest list --profile {profile} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)));
    let mut all = BTreeMap::new();
    for (suite, s) in v["rust-suites"].as_object().expect("rust-suites") {
        let target = suite.rsplit("::").next().unwrap();
        for (name, case) in s["testcases"].as_object().expect("testcases") {
            let m = &case["filter-match"];
            let shown = match m["status"].as_str() {
                Some("matches") => "matches".to_string(),
                Some(other) => format!("{other} {}", m["reason"].as_str().unwrap_or("")),
                None => panic!("no filter-match for {target}::{name}: {case}"),
            };
            all.insert(format!("{target}::{name}"), shown);
        }
    }
    all
}

#[test]
fn the_worker_profile_leaves_out_exactly_the_unix_socket_tests() {
    let s = scan();
    for t in MUST_HOLD {
        assert!(
            s.targets.contains(t),
            "tests/{t}.rs holds no `mod {MODULE}` (targets that do: {:?})",
            s.targets
        );
    }
    let default = listed("default", &s.targets);
    let worker = listed("worker", &s.targets);
    let is_unix = |name: &str| {
        name.split_once("::")
            .unwrap()
            .1
            .starts_with("unix_socket::")
    };
    let unix: BTreeSet<&String> = default.keys().filter(|n| is_unix(n)).collect();
    assert!(
        !unix.is_empty(),
        "no test named unix_socket:: in {default:?}"
    );
    assert_eq!(
        default.keys().collect::<BTreeSet<_>>(),
        worker.keys().collect::<BTreeSet<_>>(),
        "the two profiles list other tests"
    );
    // An `#[ignore]`d test (a stand-in a test starts as a process) is `mismatch ignored` under
    // both; every other test runs under default.
    let ignored = "mismatch ignored";
    let mut run_unix = 0;
    for (name, m) in &default {
        assert!(m == "matches" || m == ignored, "{name} under default: {m}");
        let w = worker[name].as_str();
        if !is_unix(name) {
            assert_eq!(w, m, "{name} under worker");
        } else if m == ignored {
            assert!(
                w == ignored || w == "mismatch default-filter",
                "{name} under worker: {w}"
            );
        } else {
            run_unix += 1;
            assert_eq!(w, "mismatch default-filter", "{name} under worker");
        }
    }
    assert!(
        run_unix > 0,
        "no unix_socket:: test runs under default: {default:?}"
    );
}
