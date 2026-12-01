//! Issue 1090: `secretary-boundary` and `worker-boundary` read the file tool's path through one
//! reader, `worker_boundary::tool_path`. It returns the path byte for byte (`file_path`, or
//! `notebook_path` when `file_path` is absent, null or empty) and refuses a key it reads whose
//! value is not a string.

use makiba::hooks::worker_boundary::tool_path;
use serde_json::{Value, json};

fn payload(input: Value) -> Value {
    json!({"tool_name": "Write", "tool_input": input})
}

#[test]
fn the_path_is_kept_byte_for_byte() {
    for key in ["file_path", "notebook_path"] {
        for name in ["/w/escape\n", " /w/a b ", "rel/x.md", "/w/tab\t"] {
            assert_eq!(
                tool_path(&payload(json!({key: name}))),
                Ok(name.to_string()),
                "{key}: {name:?}"
            );
        }
    }
}

#[test]
fn file_path_comes_first_and_notebook_path_stands_in_when_it_is_empty() {
    assert_eq!(
        tool_path(&payload(
            json!({"file_path": "/w/a", "notebook_path": "/w/b.ipynb"})
        )),
        Ok("/w/a".to_string())
    );
    for empty in [json!(null), json!("")] {
        assert_eq!(
            tool_path(&payload(
                json!({"file_path": empty.clone(), "notebook_path": "/w/b.ipynb"})
            )),
            Ok("/w/b.ipynb".to_string()),
            "file_path {empty}"
        );
    }
    assert_eq!(
        tool_path(&payload(json!({"notebook_path": "/w/b.ipynb"}))),
        Ok("/w/b.ipynb".to_string())
    );
    // A non-empty file_path is the path; notebook_path is not read then.
    assert_eq!(
        tool_path(&payload(json!({"file_path": "/w/a", "notebook_path": 5}))),
        Ok("/w/a".to_string())
    );
    assert_eq!(tool_path(&payload(json!({}))), Ok(String::new()));
    assert_eq!(tool_path(&json!({})), Ok(String::new()));
}

#[test]
fn a_path_that_is_not_a_string_is_refused() {
    for value in [json!(5), json!(true), json!(["a"]), json!({"a": 1})] {
        for key in ["file_path", "notebook_path"] {
            let refusal = tool_path(&payload(json!({key: value.clone()})))
                .expect_err(&format!("{key}: {value} was let through"));
            // The hooks' fail-closed line (`hooks::FAIL_CLOSED`).
            assert_eq!(refusal.line, "L-K11", "{key}: {value}");
            assert_eq!(refusal.matched, "the hook payload", "{key}: {value}");
            assert_eq!(
                refusal.reason,
                format!("the file tool's {key} is not a string"),
                "{key}: {value}"
            );
        }
    }
}
