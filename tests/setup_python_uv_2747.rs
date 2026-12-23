//! Issue 2747: uv takes its index from `pyproject.toml` also when it installs a requirements file,
//! so a `pyproject.toml` at or above such a file that holds `tool.uv`, or cannot be read, stops it.
//! The text is searched, not read as TOML.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

/// What `setup` prints, answered no, for a repository of `requirements` and a `pyproject` file;
/// with no `text`, reading the `pyproject.toml` fails.
fn read(requirements: &str, pyproject: &str, text: Option<&str>) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("setup-python-uv-gh");
    let at = ghdir.path();
    let tree = json!({"truncated": false, "tree": [
        {"path": requirements, "type": "blob"},
        {"path": pyproject, "type": "blob"},
    ]});
    std::fs::write(at.join("tree"), tree.to_string()).unwrap();
    if let Some(text) = text {
        std::fs::write(at.join("pyproject"), text).unwrap();
    }
    let gh = at.join("gh");
    common::exe::write(
        &gh,
        format!(
            "#!/bin/sh\nfor a; do last=$a; done\ncase \"$last\" in\nrepos/acme/shop) echo '{{\"default_branch\": \"main\"}}';;\n*/git/trees/*) cat '{at}/tree';;\n*pyproject.toml*) cat '{at}/pyproject';;\n*requirements.txt*) echo anyio;;\n*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1;;\nesac\n",
            at = at.display()
        ),
    );
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut out = Vec::new();
    let r = setup::run(
        "acme/shop",
        None,
        &gh.display().to_string(),
        &mut call,
        &mut std::io::Cursor::new(b"n\n".to_vec()),
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    out
}

#[test]
fn a_pyproject_that_may_name_uvs_index_stops_the_requirements_file() {
    const UV: &str = "[project]\nname = \"a\"\n[[tool.uv.index]]\nurl = \"https://example.com\"\n";
    for (requirements, pyproject, text, stopped) in [
        ("requirements.txt", "pyproject.toml", Some(UV), true),
        ("api/requirements.txt", "pyproject.toml", Some(UV), true),
        ("requirements.txt", "pyproject.toml", None, true),
        (
            "requirements.txt",
            "pyproject.toml",
            Some("[project]\nname = \"a\"\n"),
            false,
        ),
        // One beside or below another folder says nothing of this file.
        ("requirements.txt", "tool/pyproject.toml", Some(UV), false),
    ] {
        let out = read(requirements, pyproject, text);
        let proposed = out.contains("   - pypi.org: ");
        let case = format!("{requirements} {pyproject} {text:?}\n{out}");
        assert_eq!(proposed, !stopped, "{case}");
        let asked = format!("- {requirements}: {pyproject} may name another index");
        assert_eq!(out.contains(&asked), stopped, "{case}");
    }
}
