//! Issue 2118: the secretary's notice of a set of `secretary_read_paths` names the paths the
//! secretary's Bash will not get, those of the answer's `left_out` (Issue 2096).
//!
//! `makiba`'s door runs in this process on the stand-in base, with `HOME` a folder of the test's
//! own. No daemon, no network and no socket of the base.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// The words of the notice before the paths it names.
const NOT_GIVEN: &str = " Its launch leaves these out, so its Bash will not get them: ";

struct Org {
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    /// The person's `config set secretary_read_paths` of `named`: the answer, and the one notice
    /// the secretary's inbox then holds.
    fn set(&self, named: &[&str]) -> (Value, String) {
        let answer = self
            .door
            .handle(
                Some(&self.person),
                "config",
                json!({"action": "set", "key": "secretary_read_paths", "value": named.join(","), "project": null}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("config set {named:?}: {e:?}"));
        let inbox = self
            .door
            .handle(Some(&self.secretary), "inbox", json!({}), None, false)
            .unwrap_or_else(|e| panic!("inbox: {e:?}"));
        let messages = inbox["messages"].as_array().cloned().unwrap_or_default();
        assert_eq!(messages.len(), 1, "one notice for one set: {inbox}");
        (answer, messages[0]["text"].as_str().unwrap().to_string())
    }
}

#[test]
fn the_secretarys_notice_names_the_paths_its_bash_will_not_get() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    for f in ["home", "state", "config", "share", "plain", "pat[1]"] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    // SAFETY: the one test of this process, before any other thread starts.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::remove_var("GH_CONFIG_DIR");
        std::env::remove_var("XDG_CONFIG_HOME");
        for var in [
            "MAKIBA_GATE_KEY",
            "MAKIBA_APPROVAL_KEY",
            "MAKIBA_OPERATOR_KEY",
        ] {
            std::env::remove_var(var);
        }
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
    }

    let database = root.join("state/state.db");
    let writer = StateWriter::open(&database).unwrap();
    let person = issue_key(&writer, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&writer, Role::Secretary, "secretary", None, None).unwrap();
    let org = Org {
        door: Door::new(
            StateWriter::open(&database).unwrap(),
            Arc::new(Stub::default()),
            "fake".into(),
        ),
        person,
        secretary,
    };

    let shown = |p: &Path| p.display().to_string();
    let pattern = shown(&root.join("pat[1]"));
    let private = shown(&home.join(".aws"));
    let home = shown(&home);
    let plain = shown(&root.join("plain"));

    let (answer, notice) = org.set(&[&pattern, &plain, &home, &private]);
    let left: Vec<&str> = answer["left_out"]
        .as_array()
        .unwrap_or_else(|| panic!("the answer lists no left_out: {answer}"))
        .iter()
        .filter_map(|l| l["path"].as_str())
        .collect();
    assert_eq!(left, [&pattern, &home, &private], "{answer}");
    let named = format!("{NOT_GIVEN}{pattern:?}, {home:?}, {private:?}.");
    assert!(
        notice.contains(&named),
        "the notice does not name the left-out paths, {named:?}: {notice}"
    );

    // Nothing left out: the notice says nothing of it.
    let (answer, notice) = org.set(&[&plain]);
    assert_eq!(answer["left_out"], json!([]), "{answer}");
    assert!(!notice.contains("will not get"), "{notice}");
}
