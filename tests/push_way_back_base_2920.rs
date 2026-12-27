//! Issue 2920: the way back that a refused push names, on a branch that was never pushed, takes no
//! change of the base back out. Its reset goes to the newest commit the branch and the base have in
//! common, not to the base's newest commit, whose changes the index does not hold. Where there is
//! not exactly one such commit, no reset is named.
//!
//! A case with a way back follows the refusal as it is worded: a soft reset to the commit it names,
//! the refused file written, one commit.

use makiba::daemon::tracked_files::{Ledger, dir, push_refusal};
use std::path::PathBuf;
use std::process::Command;

const BRANCH: &str = "makiba/t";

/// A repository whose branch, never pushed, holds one refused file, `mine.txt`.
struct Repo {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    hooks: PathBuf,
    ledger: Ledger,
}

impl Repo {
    fn new() -> Repo {
        let temp = tempfile::tempdir().unwrap();
        let (repo, hooks) = (temp.path().join("repo"), temp.path().join("git-hooks"));
        for d in [&repo, &dir(&hooks, "t")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let r = Repo {
            _temp: temp,
            repo,
            hooks,
            ledger: Ledger::default(),
        };
        r.git(&["init", "-q", "-b", "main"]);
        // Bytes of its own for each file: the push lets through a blob that any trusted file holds.
        for f in ["one.txt", "two.txt", "three.txt"] {
            r.put(f, &format!("old {f}\n"));
        }
        r.commit();
        r.git(&["branch", "side"]);
        r.git(&["switch", "-q", "-c", BRANCH]);
        r.put("mine.txt", "mine\n");
        r.commit();
        r
    }

    /// A git call that must pass: its standard output.
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@e"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "true")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn put(&self, file: &str, text: &str) {
        std::fs::write(self.repo.join(file), text).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "c"]);
    }

    /// `on` commits `text` as `file`; the branch is checked out again.
    fn change(&self, on: &str, file: &str, text: &str) {
        self.git(&["switch", "-q", on]);
        self.put(file, text);
        self.commit();
        self.git(&["switch", "-q", BRANCH]);
    }

    fn merge(&self, rev: &str) {
        self.git(&["merge", "-q", "--no-edit", rev]);
    }

    fn changed(&self, range: &[&str]) -> String {
        self.git(&[&["diff", "--name-only"], range].concat())
    }

    /// What the way back asks to be empty before its reset.
    fn uncommitted(&self) -> String {
        self.git(&["status", "--short", "-uno"])
    }

    fn id(&self, rev: &str) -> String {
        self.git(&["rev-parse", rev])
    }

    fn refusal_of(&self, head: &str) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.repo,
            "t",
            BRANCH,
            &self.id("main"),
            head,
            &self.ledger,
        )
        .unwrap()
    }

    /// Follows the way back.
    fn way_back(&mut self, case: &str) {
        let refused = self.id("HEAD");
        let why = self
            .refusal_of(&refused)
            .expect("content no file tool wrote is refused");
        let (_, to) = why.split_once("`git reset --soft` to ").expect(&why);
        let (_, to) = to.split_once('(').expect(&why);
        let (to, _) = to.split_once(')').expect(&why);

        assert_eq!(self.uncommitted(), "", "{case}");
        self.git(&["reset", "-q", "--soft", to]);
        // The Write of the refused file: its bytes are let through from here on.
        let blob = self.git(&["hash-object", "mine.txt"]);
        self.ledger.approved.insert(blob);
        self.commit();
        assert_eq!(
            self.changed(&["HEAD^", "HEAD"]),
            "mine.txt",
            "{case}: the new commit changes a file the branch never touched: {why}"
        );
        assert_eq!(
            why.contains(&format!("({to}), not to the base's newest")),
            to != self.id("main"),
            "{case}: {why}"
        );
        assert!(!why.contains("again after that commit"), "{case}: {why}");
        assert!(why.contains(&still(&refused)), "{case}: {why}");
        assert_eq!(
            self.changed(&[&refused, "HEAD"]),
            "",
            "{case}: nothing lost"
        );
        let head = self.id("HEAD");
        assert_eq!(self.refusal_of(&head), None, "{case}: it leads to a push");

        // What the base changed is whole once the branch takes the base in.
        self.merge("main");
        assert_eq!(self.changed(&["main", "HEAD"]), "mine.txt", "{case}");
        let head = self.id("HEAD");
        assert_eq!(self.refusal_of(&head), None, "{case}");
    }

    /// The refusal of the branch's head names `mine.txt`, no reset, and nothing of a rebuild.
    fn goes_nowhere(&self) -> String {
        let why = self
            .refusal_of(&self.id("HEAD"))
            .expect("content no file tool wrote is refused");
        assert!(why.contains("mine.txt in commit"), "{why}");
        assert!(
            why.contains("Anything else: report blocked and rebuild nothing"),
            "{why}"
        );
        for word in ["git reset", "after the reset", "rebuilt commits"] {
            assert!(!why.contains(word), "{word}: {why}");
        }
        why
    }
}

/// The way back is for the refused commit alone, with nothing uncommitted beside it.
fn still(refused: &str) -> String {
    format!(
        "where HEAD is still {refused} and `git status --short -uno` prints nothing (else report \
         blocked), for example `git reset --soft`"
    )
}

/// The base changed a file the branch never touched and added another, and the branch took no base
/// in. A reset to the base's newest commit would delete the added one, which no push refuses.
#[test]
fn a_branch_that_merged_no_base_keeps_the_bases_change() {
    let mut r = Repo::new();
    r.change("main", "three.txt", "three on main\n");
    r.way_back("a changed file");

    let mut r = Repo::new();
    r.change("main", "added.txt", "added on main\n");
    r.way_back("an added file");
}

/// The branch took an earlier base in, once or twice, before the base changed another file. Where
/// the branch holds the base's newest commit, the reset goes there.
#[test]
fn a_branch_that_merged_an_earlier_base_keeps_the_later_change() {
    for (case, files, moved) in [
        ("one merge", &["one.txt"][..], true),
        ("two merges", &["one.txt", "two.txt"][..], true),
        ("the newest base merged", &["one.txt"][..], false),
    ] {
        let mut r = Repo::new();
        for f in files {
            r.change("main", f, &format!("{f} on main\n"));
            r.merge("main");
        }
        if moved {
            r.change("main", "three.txt", "three on main\n");
        }
        r.way_back(case);
    }
}

/// The commit refused is an earlier one than HEAD, which took in a base whose change the base has
/// since taken back: a reset would keep that change and lose its merge. The words hold for the
/// refused commit only.
#[test]
fn a_way_back_is_named_for_the_refused_commit_only() {
    let r = Repo::new();
    let refused = r.id("HEAD");
    r.change("main", "one.txt", "one on main\n");
    r.merge("main");
    r.change("main", "one.txt", "old one.txt\n");
    let why = r.refusal_of(&refused).expect("mine.txt is refused");
    assert_ne!(r.id("HEAD"), refused);
    assert!(why.contains(&still(&refused)), "{why}");
}

/// A change staged after the push began would go into the new commit, since the reset keeps the
/// index: here one that takes the base's change back. The condition the words name shows it.
#[test]
fn a_way_back_is_named_with_nothing_uncommitted_only() {
    let r = Repo::new();
    r.change("main", "one.txt", "one on main\n");
    r.merge("main");
    let refused = r.id("HEAD");
    r.put("one.txt", "old one.txt\n");
    r.git(&["add", "one.txt"]);
    let why = r.refusal_of(&refused).expect("mine.txt is refused");
    assert!(why.contains(&still(&refused)), "{why}");
    assert_eq!(r.uncommitted(), "M  one.txt");
    r.git(&["reset", "-q", "--soft", "main"]);
    assert_eq!(r.changed(&["--cached", "main"]), "mine.txt\none.txt");
}

/// The branch and the base each merged a third branch, so they have two newest commits in common,
/// and a reset to either one alone loses the other as a parent.
#[test]
fn a_branch_with_two_commits_in_common_is_told_to_report_blocked() {
    let r = Repo::new();
    r.change("side", "one.txt", "one on the side\n");
    r.change("main", "two.txt", "two on main\n");
    r.merge("main");
    r.merge("side");
    r.git(&["switch", "-q", "main"]);
    r.merge("side");
    r.git(&["switch", "-q", BRANCH]);
    let common = r.git(&["merge-base", "--all", "HEAD", "main"]);
    assert_eq!(common.lines().count(), 2);
    r.goes_nowhere();
}

/// The branch and the base have no commit in common. More files are refused than the refusal names,
/// and a link: the words for these say nothing of a reset or of rebuilt commits either.
#[test]
fn a_branch_with_nothing_in_common_is_told_to_report_blocked() {
    let r = Repo::new();
    r.git(&["checkout", "-q", "--orphan", "alone"]);
    std::os::unix::fs::symlink("elsewhere", r.repo.join("link")).unwrap();
    for n in 0..21 {
        r.put(&format!("z{n:02}.txt"), &format!("file {n}\n"));
    }
    r.commit();
    let why = r.goes_nowhere();
    assert!(why.contains(" more; a later commit"), "{why}");
    assert!(
        why.contains("Symbolic links among them: link;")
            && why.contains("does not clear a link: report blocked for the person's yes"),
        "{why}"
    );
}
