//! Issue 1893: the git line `makiba up` prints runs as it is on a minimal install of each
//! supported Ubuntu. Where the release's own git is older than makiba's floor, the line takes the
//! git team's PPA and first installs what `add-apt-repository` comes in; elsewhere it installs the
//! distribution's git. The release is read from `/etc/os-release`.

use makiba::prereq::{family_of, git_line};

const PPA: &str = "sudo apt-get update && sudo apt-get install -y software-properties-common && sudo add-apt-repository -y ppa:git-core/ppa && sudo apt-get update && sudo apt-get install -y git";
const DISTRO: &str = "sudo apt-get update && sudo apt-get install -y git";

fn line(os_release: &str) -> String {
    git_line(family_of(os_release))
}

fn ubuntu(version: &str, codename: &str) -> String {
    format!(
        "NAME=\"Ubuntu\"\nVERSION_ID=\"{version}\"\nVERSION_CODENAME={codename}\nID=ubuntu\nID_LIKE=debian\nUBUNTU_CODENAME={codename}\n"
    )
}

#[test]
fn a_release_whose_git_is_below_the_floor_takes_the_ppa_with_its_prerequisite() {
    for (version, codename) in [("20.04", "focal"), ("22.04", "jammy")] {
        assert_eq!(line(&ubuntu(version, codename)), PPA, "{version}");
    }
}

#[test]
fn a_release_whose_git_meets_the_floor_takes_the_distributions_git() {
    for (version, codename) in [
        ("24.04", "noble"),
        ("24.10", "oracular"),
        ("25.04", "plucky"),
        ("25.10", "questing"),
        ("26.04", "resolute"),
    ] {
        assert_eq!(line(&ubuntu(version, codename)), DISTRO, "{version}");
    }
}

#[test]
fn a_system_like_ubuntu_is_read_by_the_ubuntu_release_it_is_built_on() {
    // Linux Mint names its own codename beside Ubuntu's.
    let mint = |own: &str, base: &str| {
        format!(
            "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_CODENAME={own}\nUBUNTU_CODENAME={base}\n"
        )
    };
    assert_eq!(line(&mint("virginia", "jammy")), PPA);
    assert_eq!(line(&mint("wilma", "noble")), DISTRO);
}

#[test]
fn an_ubuntu_that_names_no_release_takes_the_ppa() {
    assert_eq!(line("ID=ubuntu\nID_LIKE=debian\n"), PPA);
}

#[test]
fn debian_takes_the_distributions_git_as_before() {
    assert_eq!(line("ID=debian\nVERSION_CODENAME=bookworm\n"), DISTRO);
}
