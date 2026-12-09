//! Issue 1762: a newer release of the pinned line starts, with a warning, when the running core's
//! own schema has every operation and field makiba uses; an older release and another minor or
//! major stay refused.

use makiba::base::version::{
    PINNED, SUPPORTED, checked_hello_with_schema, is_newer_same_line, warning,
};
use makiba::base::{BaseError, BaseInfo};
use serde_json::Value;
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;

fn vendored() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/base/hc.openrpc.json");
    serde_json::from_str(&fs::read_to_string(path).expect("the vendored schema")).unwrap()
}

fn info(v: &str) -> Result<BaseInfo, BaseError> {
    Ok(BaseInfo {
        name: "herdr-core".into(),
        version: v.into(),
    })
}

fn newer() -> String {
    let p: Vec<u64> = PINNED.split('.').map(|x| x.parse().unwrap()).collect();
    format!("{}.{}.{}", p[0], p[1], p[2] + 1)
}

fn strip_property(v: &mut Value, name: &str) {
    match v {
        Value::Object(m) => {
            if let Some(Value::Object(props)) = m.get_mut("properties") {
                props.remove(name);
            }
            if let Some(Value::Array(req)) = m.get_mut("required") {
                req.retain(|r| r.as_str() != Some(name));
            }
            m.values_mut().for_each(|x| strip_property(x, name));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| strip_property(x, name)),
        _ => {}
    }
}

fn hello_on(version: &str, schema: Value) -> (Result<BaseInfo, BaseError>, bool) {
    let read = Cell::new(false);
    let r = checked_hello_with_schema(
        || info(version),
        || {
            read.set(true);
            Ok(schema)
        },
    );
    (r, read.get())
}

#[test]
fn a_newer_same_line_release_with_a_complete_schema_starts_with_a_warning() {
    let v = newer();
    let (r, read) = hello_on(&v, vendored());
    assert_eq!(r.expect("starts").version, v);
    assert!(read, "the running core's schema is read");
    assert!(is_newer_same_line(&v));
    let text = warning(&v);
    assert!(text.contains(&v) && text.contains(PINNED), "{text}");
    assert!(!is_newer_same_line(PINNED));
}

#[test]
fn a_newer_release_missing_a_field_is_refused_naming_it() {
    let mut def = vendored();
    strip_property(&mut def, "turn");
    let (r, _) = hello_on(&newer(), def);
    let text = r.expect_err("refused").to_string();
    assert!(
        text.contains("terminal.list: result field terminals[].turn"),
        "{text}"
    );
}

#[test]
fn a_newer_release_missing_an_operation_is_refused_naming_it() {
    let mut def = vendored();
    def["methods"]
        .as_array_mut()
        .unwrap()
        .retain(|m| m["name"] != "terminal.kill");
    let (r, _) = hello_on(&newer(), def);
    let text = r.expect_err("refused").to_string();
    assert!(
        text.contains("terminal.kill: the method is not in the definition"),
        "{text}"
    );
}

#[test]
fn an_older_or_other_line_release_is_refused_without_reading_the_schema() {
    for v in [
        "0.1.21",
        "0.1.0",
        "0.2.0",
        "0.2.30",
        "1.1.22",
        "0.1.23-rc1",
        "junk",
    ] {
        let (r, read) = hello_on(v, vendored());
        match r {
            Err(BaseError::UnsupportedVersion { found, supported }) => {
                assert_eq!(found, v);
                assert_eq!(supported, SUPPORTED);
            }
            other => panic!("{v} must be refused, got {other:?}"),
        }
        assert!(!read, "{v}: refused before the schema");
    }
}

#[test]
fn the_pinned_release_does_not_read_the_schema() {
    let (r, read) = hello_on(PINNED, Value::Null);
    assert!(r.is_ok());
    assert!(!read);
}

#[test]
fn the_document_says_what_the_code_does() {
    let text = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/upgrading-the-base.md"),
    )
    .unwrap();
    assert!(text.contains(SUPPORTED), "the document names {SUPPORTED}");
    assert!(!text.contains(">=0.1.22,<0.1.23"));
    assert!(text.contains("newer release of the same line"));
}
