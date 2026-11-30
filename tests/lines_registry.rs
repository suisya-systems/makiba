//! Issue 1127 (slice 1 of Issue 1114): the lines and steps makiba keeps are defined in
//! src/lines.rs.
//!
//! - Every id a hook uses (the L- ids and S-1, S-2, S-21) is an entry of `lines::ENTRIES`, and the
//!   hooks hold no id as a bare string.
//! - Every holder named by an entry exists: a hook of the binary, a role's settings entry, a test
//!   file or function, or an Open Issue.
//! - Every silent deny rule of the roles' settings has a reason in `lines::SILENT_DENY_RULES`.

use makiba::lines::{self, Holder, Id, Kind};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

const ROLES: [&str; 3] = ["worker", "secretary", "curator"];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

/// A quoted line or step id in `text`, outside comment lines, or `None`.
fn quoted_id(text: &str) -> Option<String> {
    for line in text.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        for (at, _) in line.match_indices('"') {
            let rest = &line[at + 1..];
            let id_len = ["L-K", "L-N", "S-"].iter().find_map(|p| {
                let digits = rest.strip_prefix(p)?;
                let n = digits.chars().take_while(char::is_ascii_digit).count();
                (n > 0 && digits[n..].starts_with('"')).then_some(p.len() + n)
            });
            if let Some(len) = id_len {
                return Some(rest[..len].to_string());
            }
        }
    }
    None
}

#[test]
fn every_id_has_one_entry_and_the_hooks_ids_are_entries() {
    let ids: Vec<Id> = lines::ENTRIES.iter().map(|e| e.id).collect();
    assert_eq!(ids, lines::ALL, "ENTRIES is not one entry per id, in order");
    for e in lines::ENTRIES {
        assert!(!e.statement.trim().is_empty(), "{} has no statement", e.id);
        assert!(!e.holders.is_empty(), "{} names no holder", e.id);
        assert_eq!(lines::statement(e.id), e.statement, "{}", e.id);
    }

    // The ids the hooks use, by the constants they name.
    let used = [
        (lines::L_K2, "L-K2", Kind::Line),
        (lines::L_K3, "L-K3", Kind::Line),
        (lines::L_K4, "L-K4", Kind::Line),
        (lines::L_K5, "L-K5", Kind::Line),
        (lines::L_K6, "L-K6", Kind::Line),
        (lines::L_K8, "L-K8", Kind::Line),
        (lines::L_K9, "L-K9", Kind::Line),
        (lines::L_K11, "L-K11", Kind::Line),
        (lines::L_K12, "L-K12", Kind::Line),
        (lines::L_K13, "L-K13", Kind::Line),
        (lines::L_N2, "L-N2", Kind::Line),
        (lines::S_1, "S-1", Kind::Step),
        (lines::S_2, "S-2", Kind::Step),
        (lines::S_21, "S-21", Kind::Step),
    ];
    for (id, text, kind) in used {
        assert_eq!(id.to_string(), text);
        let e = lines::entry(id);
        assert_eq!(e.id, id, "{text}");
        assert_eq!(e.kind(), kind, "{text}");
    }

    // Each hook names its id through the typed constants, never as a bare string.
    let dir = root().join("src/hooks");
    let mut bare = Vec::new();
    for f in std::fs::read_dir(&dir).unwrap() {
        let path = f.unwrap().path();
        if path.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            if let Some(id) = quoted_id(&text) {
                bare.push(format!("{}: \"{id}\"", path.display()));
            }
        }
    }
    assert!(bare.is_empty(), "hooks hold ids as strings: {bare:?}");
}

/// True when `v` holds a string equal to `text` or ending with it.
fn holds_string(v: &Value, text: &str) -> bool {
    match v {
        Value::String(s) => s == text || s.ends_with(text),
        Value::Array(a) => a.iter().any(|x| holds_string(x, text)),
        Value::Object(o) => o.values().any(|x| holds_string(x, text)),
        _ => false,
    }
}

/// Why `holder` of an entry of kind `kind` names nothing that exists, or `None`.
fn missing(holder: &Holder, kind: Kind, home: &Path, issues: &[u64]) -> Option<String> {
    match *holder {
        Holder::Hook(name) => {
            let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
                .args(["hook", name])
                .current_dir(home)
                .env("HOME", home)
                .env_remove("CLAUDE_PROJECT_DIR")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stderr)
                .contains("usage:")
                .then(|| format!("no hook named {name}"))
        }
        Holder::Settings { file, entry } => {
            let Ok(raw) = std::fs::read_to_string(root().join(file)) else {
                return Some(format!("no file {file}"));
            };
            let settings: Value = serde_json::from_str(&raw).unwrap();
            let held = if entry.starts_with('/') {
                settings.pointer(entry).is_some()
            } else {
                holds_string(&settings, entry)
            };
            (!held).then(|| format!("{file} holds no {entry:?}"))
        }
        Holder::Test { file, func } => {
            let Ok(text) = std::fs::read_to_string(root().join(file)) else {
                return Some(format!("no test file {file}"));
            };
            func.filter(|f| !text.contains(&format!("fn {f}(")))
                .map(|f| format!("{file} has no fn {f}"))
        }
        Holder::Open(Some(n)) => {
            let newest = issues.iter().max().copied().unwrap_or(0);
            let n = u64::from(n);
            (!issues.contains(&n) && n <= newest)
                .then(|| format!("#{n} is not an Issue of the plan"))
        }
        Holder::Open(None) => {
            (kind != Kind::Step).then(|| "a line's Open names no Issue".to_string())
        }
    }
}

#[test]
fn every_holder_of_every_entry_exists() {
    let home = tempfile::tempdir().unwrap();
    let numbers: Value = serde_json::from_str(&read("issues/numbers.json")).unwrap();
    let issues: Vec<u64> = numbers
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_u64)
        .collect();
    let mut failed = Vec::new();
    for e in lines::ENTRIES {
        for h in e.holders {
            if let Some(why) = missing(h, e.kind(), home.path(), &issues) {
                failed.push(format!("{}: `{h}`: {why}", e.id));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn every_silent_deny_rule_has_a_reason() {
    let mut missing = Vec::new();
    for role in ROLES {
        let s: Value = serde_json::from_str(&read(&format!("roles/{role}/settings.json"))).unwrap();
        for r in s["permissions"]["deny"].as_array().into_iter().flatten() {
            let r = r.as_str().unwrap();
            let reason = lines::SILENT_DENY_RULES
                .iter()
                .find(|(rule, _)| *rule == r)
                .map(|(_, why)| why.trim());
            if reason.is_none_or(str::is_empty) {
                missing.push(format!("{role}: {r}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "these deny rules have no reason in lines::SILENT_DENY_RULES: {missing:?}"
    );
}
