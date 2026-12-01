//! Issue 1126: the hooks' word reader (`hooks::words::commands`) expands a variable as bash does:
//! a `$` the shell keeps as text (in single quotes, escaped, in `$'...'`, not followed by a name)
//! is not expanded, a name ends where bash ends it, and each command sees the last assignment
//! made before it. The hooks on the reader also keep today's reading, so that a command either
//! reading shows is refused: a quoted `$X` git subcommand that the old expansion read as an
//! option is refused, and what main refuses stays refused.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use makiba::hooks::words;

/// The words (values) of each command of `text` as the reader expands them.
fn read(text: &str) -> Vec<Vec<String>> {
    words::commands(text)
        .expect("cut into words")
        .into_iter()
        .filter(|c| !c.words.is_empty())
        .map(|c| c.words.into_iter().map(|w| w.value).collect())
        .collect()
}

fn line(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn a_dollar_the_shell_keeps_as_text_is_not_expanded() {
    assert_eq!(
        read("X=--; rm '$X' -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=--; rm \\$X -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=--; rm \"\\$X\" -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=--; rm $'$X' -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=--; rm \"$\"X -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    // In double quotes the shell expands it.
    assert_eq!(
        read("X=--; rm \"$X\" -rf /w/x"),
        vec![line(&["rm", "--", "-rf", "/w/x"])]
    );
    // A name ends where bash ends it: `$X"Y"` and `$X\Y` are X's value, then Y.
    assert_eq!(
        read("X=foo; XY=bar; echo $X\"Y\""),
        vec![line(&["echo", "fooY"])]
    );
    assert_eq!(
        read("X=foo; XY=bar; echo $X\\Y"),
        vec![line(&["echo", "fooY"])]
    );
    assert_eq!(
        read("X=foo; XY=bar; echo ${X}Y $XY"),
        vec![line(&["echo", "fooY", "bar"])]
    );
}

#[test]
fn each_command_sees_the_last_assignment_made_before_it() {
    assert_eq!(
        read("X=--; X=foo; rm $X -rf /w/x"),
        vec![line(&["rm", "foo", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=foo; X=--; rm $X -rf /w/x"),
        vec![line(&["rm", "--", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=a; echo $X; X=b; echo $X"),
        vec![line(&["echo", "a"]), line(&["echo", "b"])]
    );
    // A command's own prefix is not in its words' expansion, and is not kept after it.
    assert_eq!(
        read("X=-- rm $X -rf /w/x"),
        vec![line(&["rm", "$X", "-rf", "/w/x"])]
    );
    assert_eq!(
        read("X=-- true; rm $X -rf /w/x"),
        vec![line(&["true"]), line(&["rm", "$X", "-rf", "/w/x"])]
    );
    // export and its kin set the name for the commands after them.
    assert_eq!(
        read("export X=--; rm $X -rf /w/x"),
        vec![
            line(&["export", "X=--"]),
            line(&["rm", "--", "-rf", "/w/x"])
        ]
    );
    // An assignment's value is expanded where it is made.
    assert_eq!(read("Y=--; X=$Y; Y=foo; rm $X"), vec![line(&["rm", "--"])]);
}

/// The exit code of `makiba hook <name>` on a Bash call of `command`, with `home` as HOME and the
/// workers folder left at its default (`~/makiba-workers`).
fn hook(name: &str, home: &Path, command: &str) -> i32 {
    let payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", name])
        .env("HOME", home)
        .env_remove("MAKIBA_WORKERS_DIR")
        .env_remove("MAKIBA_DOCS_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn makiba");
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    child.wait().expect("wait for makiba").code().unwrap_or(-1)
}

#[test]
fn a_quoted_dollar_subcommand_is_not_read_as_an_option() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    // Bash runs git with the subcommand `$X` (an alias can make it a push); the old expansion
    // read `git -C push origin x`.
    assert_eq!(hook("deny-push", &home, "X=-C; git '$X' push origin x"), 2);
    assert_eq!(
        hook(
            "deny-no-verify",
            &home,
            "X=-C; git '$X' commit --no-verify -m x"
        ),
        2
    );
}

#[test]
fn what_main_refuses_stays_refused() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let w = home.join("makiba-workers");
    std::fs::create_dir_all(w.join("makiba/r1")).unwrap();
    let w = w.display().to_string();
    assert_eq!(
        hook(
            "deny-workers-delete",
            &home,
            &format!("X=--; rm '$X' -rf {w}/x")
        ),
        2
    );
    assert_eq!(
        hook(
            "deny-workers-delete",
            &home,
            &format!("X=--; X=foo; rm $X -rf {w}/x")
        ),
        2
    );
    // The new reading is lost (the expanded wrappers nest too deep) where the old one is not:
    // the old reading still refuses.
    let y = vec!["command"; 65].join(" ");
    assert_eq!(
        hook(
            "deny-workers-delete",
            &home,
            &format!("Y=\"{y}\"; X=$Y; FLAGS=-r; $X; rm $FLAGS {w}/file")
        ),
        2
    );
    // The old reading still reads this recursive (a known limit of keeping it).
    assert_eq!(
        hook(
            "deny-workers-delete",
            &home,
            &format!("FLAGS=-r; rm '$FLAGS' {w}/file")
        ),
        2
    );
}
