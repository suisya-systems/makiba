//! The SQL of `src/` names only the event kinds and payload paths `src/spec.rs` lists (Issue 698,
//! docs/design/record-names.md section 3).
//!
//! Every `.rs` and `.sql` file under `src/` is read as text. A literal compared with a `kind`
//! column (`kind = 'x'`, `kind IN ('x', 'y')`, `NOT IN`, `<>`, `!=`) must be a kind of one of the
//! lists of `src/spec.rs`; a `'$...'` path inside a `json_*` call on `payload_json` must be in
//! `spec::EVENT_PAYLOAD_PATHS`. So a kind or a path misspelt in a query, or added with no line in
//! `src/spec.rs`, fails here and not at a review.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use makiba::spec;
use regex::Regex;

/// What a text names: each kind literal and each payload path, with the places that name it, and
/// each `format!` placeholder of a kind list or a path whose values the reader could not find.
#[derive(Default, Debug)]
struct Names {
    kinds: BTreeMap<String, BTreeSet<String>>,
    paths: BTreeMap<String, BTreeSet<String>>,
    unresolved: Vec<String>,
}

/// Blanks between the parts of an SQL text inside a Rust string: white space, and the `\` of a
/// line continuation.
const GAP: &str = r"[\s\\]*";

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

/// The arguments of a call (`args` is the text inside its parentheses), split at its top-level
/// commas: a comma inside a string or a nested call does not split.
fn split_args(args: &str) -> Vec<&str> {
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
            ',' if depth == 0 => {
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

/// The values the `format!` placeholder `{name}` (`{}` when `name` is empty) whose `{` is at byte
/// `at` of `text` may take:
/// - for `{}`, the `format!`'s argument at the placeholder's position;
/// - a `const` of that name in any file;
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
    if let Some(v) = src.consts.get(name) {
        return Ok(v.clone());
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

/// Records each single-quoted literal of `sql` as a kind named at `place`, but a `format!`
/// placeholder. The number recorded.
fn kinds_of(sql: &str, place: &str, into: &mut Names) -> usize {
    let literal = Regex::new(r"'([^'\n]*)'").unwrap();
    let mut n = 0;
    for l in literal.captures_iter(sql) {
        let k = &l[1];
        if !k.contains('{') {
            into.kinds
                .entry(k.to_string())
                .or_default()
                .insert(place.to_string());
            n += 1;
        }
    }
    n
}

/// Reads the kinds and payload paths `text` names, recording `place` for each; `src` resolves a
/// list or a path put into a query with `format!`.
fn read(text: &str, place: &str, src: &Src, into: &mut Names) {
    let kind = Regex::new(&format!(
        r"(?i)\bkind{GAP}(?:==|=|<>|!=|NOT{GAP}IN|IN)({GAP}\(?(?:{GAP}'[^'\n]*'{GAP},?)+)"
    ))
    .unwrap();
    for m in kind.captures_iter(text) {
        kinds_of(&m[1], place, into);
    }
    // A list put into `kind IN ({...})` with `format!`: read from what fills the placeholder. A
    // list of `?` marks (bound parameters) names no kind.
    let in_format = Regex::new(&format!(
        r"(?i)\bkind{GAP}(?:NOT{GAP})?IN{GAP}\({GAP}(\{{([A-Za-z0-9_]*)\}})"
    ))
    .unwrap();
    for m in in_format.captures_iter(text) {
        let name = &m[2];
        match placeholder_values(text, m.get(1).unwrap().start(), name, src) {
            Ok(values) => {
                for v in values {
                    if kinds_of(&v, place, into) == 0 && v.trim() != "?" {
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
    let call = Regex::new(&format!(
        r"(?i)\bjson_[a-z_]+\({GAP}(?:[a-z_][a-z0-9_]*\.)?payload_json\b"
    ))
    .unwrap();
    let path = Regex::new(r"'(\$[^']*)'").unwrap();
    let hole = Regex::new(r"\{([A-Za-z0-9_]*)\}").unwrap();
    for m in call.find_iter(text) {
        for p in path.captures_iter(to_close(text, m.end())) {
            let template = &p[1];
            let paths = match hole.captures(template) {
                None => vec![template.to_string()],
                Some(h) => {
                    let at = m.end() + p.get(1).unwrap().start() + h.get(0).unwrap().start();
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
                let p = p.split('[').next().unwrap();
                into.paths
                    .entry(p.to_string())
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
    let paths: BTreeSet<&str> = spec::EVENT_PAYLOAD_PATHS.iter().copied().collect();
    let mut out = Vec::new();
    for (k, at) in &names.kinds {
        if !kinds.contains(k.as_str()) {
            out.push(format!(
                "kind {k:?} is not in src/spec.rs (named in {at:?})"
            ));
        }
    }
    for (p, at) in &names.paths {
        if !paths.contains(p.as_str()) {
            out.push(format!(
                "payload path {p:?} is not in spec::EVENT_PAYLOAD_PATHS (named in {at:?})"
            ));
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
    assert!(names.kinds.contains_key("merge_done"), "{names:?}");
    assert!(names.paths.contains_key("$.task_id"), "{names:?}");
    assert!(
        names.unresolved.is_empty(),
        "the list put into these queries was not found: {:?}",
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

/// The kinds of `EVENT_KINDS_OUT_OF_FOLDER` are event kinds spec.md section 10 names in its prose:
/// each is named there and in `src/` outside `src/spec.rs`, is listed once, and is not a payload
/// field.
#[test]
fn every_kind_out_of_the_folder_is_named_in_spec_section_10() {
    let spec_md = include_str!("../docs/design/spec.md");
    let start = spec_md.find("\n## 10. ").expect("spec.md has a section 10");
    let rest = &spec_md[start + 1..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    let section = &rest[..end];
    let texts = src_texts();
    let mut seen = BTreeSet::new();
    for k in spec::EVENT_KINDS_OUT_OF_FOLDER {
        assert!(
            section.contains(&format!("`{k}`")),
            "{k} is in EVENT_KINDS_OUT_OF_FOLDER but spec.md section 10 does not name it"
        );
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

#[test]
fn the_reader_finds_kinds_in_every_form() {
    let text = "SELECT 1 FROM events e WHERE e.kind = 'a_kind' AND kind IN ('b_kind', \\\n         'c_kind') AND m.kind<>'d_kind' AND kind NOT IN ('e_kind') AND kind != 'f_kind' \
                AND kind in ('g_kind') AND KIND Not In ('h_kind') AND e2.Kind == 'i_kind' \
                AND error_kind = 'not_a_kind' AND kind = ?1 AND kind = '{dynamic}'";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    let got: Vec<&str> = n.kinds.keys().map(String::as_str).collect();
    assert_eq!(
        got,
        vec![
            "a_kind", "b_kind", "c_kind", "d_kind", "e_kind", "f_kind", "g_kind", "h_kind",
            "i_kind"
        ]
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
fn the_reader_finds_payload_paths_in_every_form() {
    let text = "SELECT json_extract(payload_json, '$.one'), json_extract(e.payload_json,\n \
                '$.two.three'), json_type(NEW.payload_json, '$.four') FROM events \
                WHERE EXISTS (SELECT 1 FROM json_each(e.payload_json, '$.five[' || 1 || ']')) \
                AND json_extract(args_json, '$.not_payload') AND json_extract(payload_json, '$.{field}') \
                AND json_set(payload_json, '$.six', json('[]')) AND json_extract(payload_json, ?1) \
                AND json_extract(e2.payload_json, '$.seven') AND JSON_EXTRACT(Payload_Json, '$.eight')";
    let mut n = Names::default();
    read_alone(text, "here", &mut n);
    let got: Vec<&str> = n.paths.keys().map(String::as_str).collect();
    assert_eq!(
        got,
        vec![
            "$.eight",
            "$.five",
            "$.four",
            "$.one",
            "$.seven",
            "$.six",
            "$.two.three"
        ]
    );
    // A path whose placeholder nothing fills is reported, not skipped.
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
    let got: Vec<&str> = n.paths.keys().map(String::as_str).collect();
    assert_eq!(got, vec!["$.head_oid", "$.merge_state", "$.pr", "$.repo"]);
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

/// A kind or a path misspelt in a query is reported, with its place; a listed one is not.
#[test]
fn a_misspelt_kind_or_path_fails_and_a_listed_one_passes() {
    let mut n = Names::default();
    read_alone(
        "SELECT json_extract(payload_json, '$.task_id') FROM events WHERE kind = 'run_closed'",
        "good.rs",
        &mut n,
    );
    assert_eq!(unlisted(&n), Vec::<String>::new());
    read_alone(
        "SELECT json_extract(payload_json, '$.taskid') FROM events WHERE kind = 'run_close'",
        "bad.rs",
        &mut n,
    );
    assert_eq!(
        unlisted(&n),
        vec![
            "kind \"run_close\" is not in src/spec.rs (named in {\"bad.rs\"})".to_string(),
            "payload path \"$.taskid\" is not in spec::EVENT_PAYLOAD_PATHS (named in {\"bad.rs\"})"
                .to_string(),
        ]
    );
}
