//! Issue 2531: what `makiba up` and `makiba doctor` say on a Mac. The decisions are pure and run
//! here on Linux. Nothing of macOS is measured by them: the paths and the words rest on Homebrew's
//! and Apple's documentation, and the real Mac is a host step.

use makiba::base::socket_len::{SUN_PATH_MAX, own_sockets_problem, own_sockets_problem_from};
use makiba::prereq::{
    BREW_PREFIXES, Family, Problem, add_identity, brew_problem, command_line_tools_problem, lines,
    programs_missing,
};
use makiba::words::Words;
use std::path::PathBuf;

fn long(bytes: usize) -> PathBuf {
    PathBuf::from(format!("/{}", "a".repeat(bytes - 1)))
}

#[test]
fn brew_is_on_the_path_or_at_a_prefix_or_missing() {
    assert_eq!(BREW_PREFIXES, ["/opt/homebrew", "/usr/local"]);
    assert_eq!(brew_problem(true, None), None);
    assert_eq!(brew_problem(true, Some("/opt/homebrew".into())), None);
    assert_eq!(
        brew_problem(false, Some("/usr/local".into())),
        Some(Problem::BrewOffPath("/usr/local".into()))
    );
    assert_eq!(brew_problem(false, None), Some(Problem::BrewMissing));
}

#[test]
fn the_brew_lines_say_what_to_do_in_zsh() {
    let missing = lines(Family::Mac, &[Problem::BrewMissing]);
    assert!(missing[1].contains("https://brew.sh"), "{missing:?}");
    assert!(missing[1].contains("/opt/homebrew"), "{missing:?}");
    assert!(missing[1].contains("/usr/local"), "{missing:?}");
    let off = lines(
        Family::Mac,
        &[Problem::BrewOffPath("/opt/home brew".into())],
    );
    assert!(off[1].contains("~/.zprofile"), "{off:?}");
    assert_eq!(off[2], "    eval \"$('/opt/home brew/bin/brew' shellenv)\"");
}

#[test]
fn a_stub_in_usr_bin_without_the_tools_is_found_for_git_or_python_alone() {
    let both = [
        ("git", "/usr/bin/git".into()),
        ("python3", "/usr/bin/python3".into()),
    ];
    assert_eq!(
        command_line_tools_problem(&both, false),
        Some(Problem::CommandLineTools(vec![
            "git".into(),
            "python3".into()
        ]))
    );
    // A Python-only stub: git comes from Homebrew.
    let python = [
        ("git", "/opt/homebrew/bin/git".into()),
        ("python3", "/usr/bin/python3".into()),
    ];
    assert_eq!(
        command_line_tools_problem(&python, false),
        Some(Problem::CommandLineTools(vec!["python3".into()]))
    );
    let brewed = [("git", "/opt/homebrew/bin/git".into())];
    assert_eq!(command_line_tools_problem(&brewed, false), None);
    assert_eq!(command_line_tools_problem(&both, true), None);
    let said = lines(
        Family::Mac,
        &[Problem::CommandLineTools(vec![
            "git".into(),
            "python3".into(),
        ])],
    );
    assert!(said[1].contains("git and python3"), "{said:?}");
    assert!(said[1].contains("xcode-select --install"), "{said:?}");
}

#[test]
fn shasum_stands_for_sha256sum() {
    let has = |absent: &'static [&'static str]| move |p: &str| !absent.contains(&p);
    assert!(programs_missing(&has(&["sha256sum"])).is_empty());
    assert_eq!(
        programs_missing(&has(&["sha256sum", "shasum"])),
        ["sha256sum"]
    );
    assert_eq!(programs_missing(&has(&["python3", "shasum"])), ["python3"]);
}

#[test]
fn the_seatbelt_line_says_only_that_it_cannot_start() {
    let line = "/usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true".to_string();
    let said = lines(Family::Mac, &[Problem::Seatbelt(line.clone())]);
    assert!(said[1].contains("cannot start here"), "{said:?}");
    assert!(said[1].ends_with(&line), "{said:?}");
}

#[test]
fn a_git_that_is_a_stub_is_not_run_to_find_an_identity() {
    let mut problems = vec![Problem::CommandLineTools(vec!["git".into()])];
    // With no program on PATH a git run would fail and add an item: none was run.
    let empty = std::env::temp_dir().join("mac-prereqs-2531-empty-path");
    std::fs::create_dir_all(&empty).unwrap();
    let before = std::env::var_os("PATH");
    // SAFETY: this file's only test that touches the environment, put back below.
    unsafe { std::env::set_var("PATH", &empty) };
    add_identity(&mut problems);
    match before {
        // SAFETY: as above.
        Some(p) => unsafe { std::env::set_var("PATH", p) },
        None => unsafe { std::env::remove_var("PATH") },
    }
    std::fs::remove_dir(&empty).unwrap();
    assert_eq!(problems, [Problem::CommandLineTools(vec!["git".into()])]);
}

#[test]
fn a_door_from_makiba_door_is_said_by_that_name() {
    let door = long(SUN_PATH_MAX + 1);
    let from_env = own_sockets_problem_from(Some(&door), None, true).unwrap();
    assert!(
        from_env.contains("set MAKIBA_DOOR to a shorter path"),
        "{from_env}"
    );
    let from_xdg = own_sockets_problem_from(Some(&door), None, false).unwrap();
    assert!(from_xdg.contains("Set XDG_RUNTIME_DIR"), "{from_xdg}");
    assert_eq!(own_sockets_problem(Some(&door), None), Some(from_xdg));
    // The base's socket always comes from XDG_RUNTIME_DIR.
    let base = own_sockets_problem_from(None, Some(&door), true).unwrap();
    assert!(base.contains("Set XDG_RUNTIME_DIR"), "{base}");
}

#[test]
fn the_agents_and_the_base_keep_xdg_runtime_dir() {
    let held = makiba::daemon::launch::unset().any(|v| v == "XDG_RUNTIME_DIR");
    assert!(!held);
    assert!(!makiba::base::TERMINAL_VARS.contains(&"XDG_RUNTIME_DIR"));
}

#[test]
fn the_mac_words_are_there_in_both_languages_and_the_reader_line_names_both_readers_needs() {
    for lang in ["en", "ja"] {
        let words = Words::doctor(lang);
        for key in [
            "brew_missing",
            "brew_missing.fix",
            "brew_off_path",
            "brew_off_path.fix",
            "command_line_tools",
            "command_line_tools.fix",
            "seatbelt",
            "seatbelt.fix",
            "reader_boundary_mac",
        ] {
            // A missing row would answer the key itself.
            assert_ne!(words.get(key), key, "{lang}: {key}");
        }
        // Issue 2605: codex reads there, and the Claude reader when codex cannot.
        let reader = words.get("reader_boundary_mac");
        for named in ["macOS", "codex", "auth.json", "Intel", "reader.token"] {
            assert!(reader.contains(named), "{lang}: no {named}: {reader}");
        }
    }
}
