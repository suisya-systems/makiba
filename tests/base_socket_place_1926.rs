//! Issue 1926 (follow-up of Issue 1919): makiba finds the base's sockets where the base puts them.
//! Measured on the pinned base (0.1.22) outside a sandbox: with `XDG_RUNTIME_DIR` set every
//! session's socket is `$XDG_RUNTIME_DIR/herdr-core/<session>.sock`; with it not set (or empty)
//! each session has a folder `${XDG_STATE_HOME:-$HOME/.local/state}/herdr-core/<session>/`
//! holding `<session>.sock` (an empty `XDG_STATE_HOME` counts as not set). The socket of a
//! session, the listing of the sessions and the resolved deny follow that place; the deny keeps
//! `/tmp/herdr-core`, the folder named before, so no deny is dropped.

use makiba::base::{self, SocketPlace};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

fn os(s: &str) -> Option<&OsStr> {
    Some(OsStr::new(s))
}

#[test]
fn with_a_runtime_folder_the_socket_is_in_its_herdr_core_folder() {
    for state in [None, os("/s")] {
        let place = base::socket_place_of(os("/r"), state, os("/h"));
        assert_eq!(
            base::session_socket_in(&place, "makiba"),
            PathBuf::from("/r/herdr-core/makiba.sock")
        );
    }
}

#[test]
fn without_a_runtime_folder_the_socket_is_in_a_folder_of_its_session_in_the_state_home() {
    type Case<'a> = (
        Option<&'a OsStr>,
        Option<&'a OsStr>,
        Option<&'a OsStr>,
        &'a str,
    );
    let cases: [Case; 6] = [
        // XDG_RUNTIME_DIR unset, XDG_STATE_HOME set (probe case a).
        (None, os("/s"), os("/h"), "/s/herdr-core/makiba/makiba.sock"),
        // XDG_STATE_HOME set but empty (probe case b).
        (
            None,
            os(""),
            os("/h"),
            "/h/.local/state/herdr-core/makiba/makiba.sock",
        ),
        // Both unset (probe case c, #1919).
        (
            None,
            None,
            os("/h"),
            "/h/.local/state/herdr-core/makiba/makiba.sock",
        ),
        // XDG_RUNTIME_DIR set but empty (probe case d).
        (
            os(""),
            os("/s"),
            os("/h"),
            "/s/herdr-core/makiba/makiba.sock",
        ),
        (
            os(""),
            None,
            os("/h"),
            "/h/.local/state/herdr-core/makiba/makiba.sock",
        ),
        // Nothing known: the folder named before.
        (None, None, None, "/tmp/herdr-core/makiba.sock"),
    ];
    for (runtime, state, home, want) in cases {
        let place = base::socket_place_of(runtime, state, home);
        assert_eq!(
            base::session_socket_in(&place, "makiba"),
            PathBuf::from(want),
            "runtime {runtime:?}, state {state:?}, home {home:?}"
        );
    }
}

#[test]
fn the_resolved_deny_names_the_socket_folder_and_keeps_the_one_named_before() {
    let config = Path::new("/c/makiba/base");
    let state = base::denies_in(&base::socket_place_of(None, os("/s"), os("/h")), config);
    assert_eq!(
        state.resolved,
        vec![
            PathBuf::from("/s/herdr-core"),
            PathBuf::from("/tmp/herdr-core"),
            config.to_path_buf()
        ]
    );
    let home = base::denies_in(&base::socket_place_of(None, None, os("/h")), config);
    assert_eq!(
        home.resolved,
        vec![
            PathBuf::from("/h/.local/state/herdr-core"),
            PathBuf::from("/tmp/herdr-core"),
            config.to_path_buf()
        ]
    );
    // With a runtime folder, as before.
    let runtime = base::denies_in(&base::socket_place_of(os("/r"), os("/s"), os("/h")), config);
    assert_eq!(
        runtime.resolved,
        vec![PathBuf::from("/r/herdr-core"), config.to_path_buf()]
    );
    let none = base::denies_in(&base::socket_place_of(None, None, None), config);
    assert_eq!(
        none.resolved,
        vec![PathBuf::from("/tmp/herdr-core"), config.to_path_buf()]
    );
}

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

#[test]
fn in_the_state_layout_the_listing_holds_each_session_folders_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("herdr-core");
    for p in [
        "a/a.sock",
        "a/a.holder.0f.sock",
        "a/notes.txt",
        "a/files/t1/x.sock.txt",
        "b/b.sock",
    ] {
        touch(&f.join(p));
    }
    let place = base::socket_place_of(None, Some(dir.path().as_os_str()), os("/h"));
    assert_eq!(place, SocketPlace::State(f.clone()));
    assert_eq!(
        base::sockets_in(&place).unwrap(),
        vec![
            ("a".to_string(), f.join("a/a.sock")),
            ("a.holder.0f".to_string(), f.join("a/a.holder.0f.sock")),
            ("b".to_string(), f.join("b/b.sock")),
        ]
    );
    let absent = base::socket_place_of(None, Some(dir.path().join("x").as_os_str()), None);
    assert_eq!(base::sockets_in(&absent).unwrap(), Vec::new());
}

#[test]
fn in_the_runtime_layout_the_listing_is_the_folders_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("herdr-core");
    for p in [
        "makiba.sock",
        "makiba.holder.0f.sock",
        "notes.txt",
        "x/x.sock",
    ] {
        touch(&f.join(p));
    }
    let place = base::socket_place_of(Some(dir.path().as_os_str()), os("/s"), os("/h"));
    assert_eq!(
        base::sockets_in(&place).unwrap(),
        vec![
            ("makiba".to_string(), f.join("makiba.sock")),
            (
                "makiba.holder.0f".to_string(),
                f.join("makiba.holder.0f.sock")
            ),
        ]
    );
}
