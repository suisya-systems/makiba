//! The check of what makiba uses of the base (`src/base/uses.rs`) against the running core's own
//! definition (its OpenRPC schema, what `hc schema` and `rpc.discover` answer). A newer release of
//! the pinned line starts only when nothing makiba uses is missing from it
//! (docs/upgrading-the-base.md). `tests/base_compat.rs` runs the same kind of check on the
//! vendored definition when the pin moves.

use super::uses::{USES, Use};
use serde_json::{Value, json};
use std::collections::BTreeSet;

type Res<T> = Result<T, String>;

/// Follow `$ref` (to a place inside the same document) until a schema is reached.
fn deref<'a>(def: &'a Value, mut s: &'a Value) -> Res<&'a Value> {
    for _ in 0..32 {
        let Some(r) = s.get("$ref").and_then(Value::as_str) else {
            return Ok(s);
        };
        let at = r
            .strip_prefix('#')
            .ok_or_else(|| format!("unsupported $ref {r}"))?;
        s = def
            .pointer(at)
            .ok_or_else(|| format!("unresolved $ref {r}"))?;
    }
    Err("$ref loop".into())
}

/// The schema and every schema it is made of (`allOf`, `oneOf`, `anyOf`), with `$ref` followed.
fn parts<'a>(def: &'a Value, s: &'a Value, out: &mut Vec<&'a Value>, depth: u32) -> Res<()> {
    if depth > 32 {
        return Err("schema nests too deeply".into());
    }
    let s = deref(def, s)?;
    out.push(s);
    for key in ["allOf", "oneOf", "anyOf"] {
        for sub in s.get(key).and_then(Value::as_array).into_iter().flatten() {
            parts(def, sub, out, depth + 1)?;
        }
    }
    Ok(())
}

fn all_parts<'a>(def: &'a Value, s: &'a Value) -> Res<Vec<&'a Value>> {
    let mut out = Vec::new();
    parts(def, s, &mut out, 0)?;
    Ok(out)
}

fn types(def: &Value, s: &Value) -> Res<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    for p in all_parts(def, s)? {
        match p.get("type") {
            Some(Value::String(t)) => {
                found.insert(t.clone());
            }
            Some(Value::Array(ts)) => {
                found.extend(ts.iter().filter_map(Value::as_str).map(String::from))
            }
            _ => {}
        }
    }
    Ok(found)
}

/// The schema at a dotted path (`core.version`, `terminals[].labels`), or why there is none.
fn walk<'a>(def: &'a Value, root: &'a Value, path: &str) -> Res<&'a Value> {
    let mut at = root;
    for seg in path.split('.') {
        let (name, array) = match seg.strip_suffix("[]") {
            Some(n) => (n, true),
            None => (seg, false),
        };
        at = all_parts(def, at)?
            .into_iter()
            .find_map(|p| p.pointer(&format!("/properties/{name}")))
            .ok_or("no such field")?;
        if array {
            at = all_parts(def, at)?
                .into_iter()
                .find_map(|p| p.get("items"))
                .ok_or("not an array")?;
        }
    }
    Ok(at)
}

/// Every way `uses` does not hold against `def`, one line each. Each line names the method and the
/// field.
pub fn problems_of(def: &Value, uses: &[Use]) -> Vec<String> {
    let mut out = Vec::new();
    let methods = def.get("methods").and_then(Value::as_array);
    for u in uses {
        let Some(m) = methods.and_then(|ms| {
            ms.iter()
                .find(|m| m.get("name").and_then(Value::as_str) == Some(u.method))
        }) else {
            out.push(format!("{}: the method is not in the definition", u.method));
            continue;
        };
        let declared = m.get("params").and_then(Value::as_array);
        let declared = declared.map(Vec::as_slice).unwrap_or_default();
        for p in u.params {
            if !declared
                .iter()
                .any(|d| d.get("name").and_then(Value::as_str) == Some(p))
            {
                out.push(format!("{}: param {p} is not in the definition", u.method));
            }
        }
        for d in declared {
            let name = d.get("name").and_then(Value::as_str).unwrap_or("?");
            if d.get("required") == Some(&json!(true)) && !u.params.contains(&name) {
                out.push(format!(
                    "{}: param {name} is required and makiba does not give it",
                    u.method
                ));
            }
        }
        let root = m.pointer("/result/schema");
        for f in u.result {
            let found = match root {
                Some(r) => walk(def, r, f.path),
                None => Err("the method has no result schema".into()),
            };
            match found {
                Err(why) => out.push(format!("{}: result field {} ({why})", u.method, f.path)),
                Ok(s) => match types(def, s) {
                    Err(why) => out.push(format!("{}: result field {} ({why})", u.method, f.path)),
                    Ok(t) if f.ty.is_empty() || t.is_empty() || t.contains(f.ty) => {}
                    Ok(t) => out.push(format!(
                        "{}: result field {} is {t:?}, makiba reads {}",
                        u.method, f.path, f.ty
                    )),
                },
            }
        }
    }
    out
}

/// What of `USES` the definition `def` lacks, one line each; empty when nothing is missing.
pub fn problems(def: &Value) -> Vec<String> {
    problems_of(def, USES)
}
