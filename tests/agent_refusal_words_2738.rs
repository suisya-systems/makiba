//! Issue 2738: where `CLAUDE_CODE_OAUTH_TOKEN`, which a person exports by hand, is the only sign
//! of an agent, every verb that refuses says that it is set and to unset it; with another sign the
//! words stay. Both refuse, and the value is never printed.

use std::process::{Command, Output};

const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const VALUE: &str = "value-that-is-never-printed";

/// The verbs, each with what it says beside another sign of an agent.
const VERBS: &[(&[&str], &str)] = &[
    (&["up"], "inside an agent"),
    (&["approval-key", "--make"], "inside an agent"),
    (&["approval-key", "--operator"], "inside an agent"),
    (&["base", "upgrade"], "inside an agent"),
    (&["down"], "from the person's login shell"),
    (&["upgrade"], "from the person's login shell"),
    (&["upgrade", "--preflight"], " is set\n"),
    (&["move", "out", "org.tar"], "from the person's login shell"),
];

/// Only what is set here: the person's environment is cleared.
fn makiba(args: &[&str], vars: &[(&str, &str)]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(args)
        .current_dir(tmp.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path())
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("MAKIBA_STATE_DIR", tmp.path().join("state"))
        .env("MAKIBA_BASE", "stub")
        .env("MAKIBA_DOOR", "none")
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

fn said(args: &[&str], vars: &[(&str, &str)]) -> String {
    let out = makiba(args, vars);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let denied = makiba::spec::ErrorKind::Denied.exit_code();
    assert_eq!(out.status.code(), Some(denied), "{args:?}: {text}");
    assert!(!text.contains(VALUE), "{args:?}: {text}");
    text
}

#[test]
fn a_hand_set_variable_alone_is_said_to_be_set() {
    for (args, _) in VERBS {
        let text = said(args, &[(TOKEN, VALUE)]);
        assert!(
            text.contains("CLAUDE_CODE_OAUTH_TOKEN is set in this shell")
                && text.contains("`unset CLAUDE_CODE_OAUTH_TOKEN`")
                && text.contains("open a new terminal without it"),
            "{args:?}: {text}"
        );
        assert!(!text.contains("an agent"), "{args:?}: {text}");
    }
}

#[test]
fn beside_another_sign_the_words_stay() {
    for other in ["CLAUDECODE", "HC_SESSION"] {
        for (args, words) in VERBS {
            // Bare `upgrade` with only the base's variable asks `makibad`: the token makes it refuse.
            let text = said(args, &[(TOKEN, VALUE), (other, "1")]);
            assert!(text.contains(words), "{args:?} {other}: {text}");
            assert!(!text.contains("unset"), "{args:?} {other}: {text}");
        }
    }
}
