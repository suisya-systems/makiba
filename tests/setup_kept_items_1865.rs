//! Issue 1865: a repository set up through the secretary is offered what `makiba setup` offers. The
//! read `makibad` prepares at the secretary's request (`project` with `prepare`) keeps the required
//! checks, the ruleset and the pull request of Issues 1868 and 1869 beside its items; the screen's
//! card says them, and the person's approval of that read (`makiba setup <repo> --slug <s> --read
//! <n>`, the screen's approval adding `--yes`) applies them with the person's `gh`. A no applies
//! nothing.
//!
//! The door runs in this process while `makibad` does not run; `makibad` then runs on the stub
//! base with a stand-in `gh` until no preparation is left, and is stopped. The wait is on the
//! command rows `makibad` finishes; the time cap is only a hang watchdog. The stand-in answers each
//! `api` read from a file and logs each write (`-X`) with the body it was given.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use makiba::words::Words;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const LINE: &str = "person ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPERSON";
const OTHER: &str = "alice ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIALICE";
const PR: &str = "https://example.com/pull/1";
const RULESET_FAILS: &str = "gh: Forbidden (HTTP 403)\n";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    gh: PathBuf,
    answers: PathBuf,
    log: PathBuf,
    _ghdir: tempfile::TempDir,
}

/// The door of one stretch without `makibad`, with keys of that moment.
struct Keys {
    door: Door,
    person: String,
    secretary: String,
}

impl Keys {
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(key), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }
}

fn mangled(path: &str) -> String {
    path.chars()
        .map(|c| if "/?=&%".contains(c) { '_' } else { c })
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// How a repository of the case is on GitHub.
struct Repo<'a> {
    name: &'a str,
    /// Both history rules are active.
    history: bool,
    /// The checks the default branch requires.
    checks: &'a [&'a str],
    trust_paths: bool,
    /// The signers file at the commit read, with its object id.
    signers: Option<(&'a str, &'a str)>,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "home", "goals"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let ghdir = common::exe::private_folder("kept-items-gh");
        let answers = ghdir.path().join("answers");
        let log = ghdir.path().join("log");
        std::fs::create_dir(&answers).unwrap();
        std::fs::create_dir(&log).unwrap();
        let gh = ghdir.path().join("gh");
        common::exe::write(
            &gh,
            format!(
                "#!/bin/sh\n\
                 for a; do last=$a; done\n\
                 key=$(printf %s \"$last\" | tr '/?=&%' '_____')\n\
                 case \" $* \" in *' -X '*)\n\
                   printf '%s\\n' \"$*\" >> '{log}/writes'\n\
                   pp=; prev=\n\
                   for a; do\n\
                     if [ \"$prev\" = --input ]; then\n\
                       key=$(printf %s \"$pp\" | tr '/?=&%' '_____'); cat \"$a\" > '{log}/body_'\"$key\"\n\
                     fi\n\
                     pp=$prev; prev=$a\n\
                   done\n\
                   if [ -f '{log}/fail_'\"$key\" ]; then cat '{log}/fail_'\"$key\" >&2; exit 1; fi\n\
                   echo '{{\"id\": 42, \"html_url\": \"{PR}\"}}'; exit 0;;\n\
                 esac\n\
                 f='{answers}'/$key\n\
                 if [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\n\
                 if [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\n\
                 echo 'gh: Not Found (HTTP 404)' >&2\n\
                 exit 1\n",
                answers = answers.display(),
                log = log.display()
            ),
        );
        Org {
            _tmp: tmp,
            root,
            gh,
            answers,
            log,
            _ghdir: ghdir,
        }
    }

    fn answer(&self, path: &str, body: &str) {
        std::fs::write(self.answers.join(mangled(path)), body).unwrap();
    }

    /// The write to `path` fails with `error`.
    fn write_fails(&self, path: &str, error: &str) {
        std::fs::write(self.log.join(format!("fail_{}", mangled(path))), error).unwrap();
    }

    /// `acme/<name>` on main at the commit `c-<name>`.
    fn repo(&self, r: &Repo) {
        let repo = format!("acme/{}", r.name);
        self.answer(&format!("repos/{repo}"), r#"{"default_branch": "main"}"#);
        let mut tree = vec![json!({"path": "src/lib.rs", "type": "blob", "sha": "b1"})];
        if r.trust_paths {
            tree.push(json!({"path": ".github/trust-paths", "type": "blob", "sha": "t1"}));
        }
        if let Some((id, _)) = r.signers {
            tree.push(json!({"path": ".github/acceptance-approvers", "type": "blob", "sha": id}));
        }
        self.answer(
            &format!("repos/{repo}/git/trees/main?recursive=1"),
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        let mut rules: Vec<Value> = Vec::new();
        if r.history {
            rules.push(json!({"type": "deletion"}));
            rules.push(json!({"type": "non_fast_forward"}));
        }
        if !r.checks.is_empty() {
            let checks: Vec<Value> = r.checks.iter().map(|c| json!({"context": c})).collect();
            rules.push(json!({"type": "required_status_checks",
                              "parameters": {"required_status_checks": checks}}));
        }
        self.answer(
            &format!("repos/{repo}/rules/branches/main"),
            &format!("{}\n", Value::from(rules)),
        );
        self.answer(
            &format!("repos/{repo}/branches/main/protection/required_status_checks.err"),
            "gh: Branch not protected (HTTP 404)\n",
        );
        self.answer(
            &format!("repos/{repo}/git/ref/heads/main"),
            &json!({"object": {"sha": format!("c-{}", r.name)}}).to_string(),
        );
        self.answer(
            &format!("repos/{repo}/pulls?head=acme:makiba-setup&state=open"),
            "[]",
        );
        if let Some((id, content)) = r.signers {
            self.signers_at(r.name, &format!("c-{}", r.name), id, content);
        }
    }

    /// The signers file of `acme/<name>` at `at`.
    fn signers_at(&self, name: &str, at: &str, id: &str, content: &str) {
        self.answer(
            &format!("repos/acme/{name}/contents/.github/acceptance-approvers?ref={at}"),
            &json!({"sha": id, "encoding": "base64",
                    "content": format!("{}\n", base64(content.as_bytes()))})
            .to_string(),
        );
    }

    fn keys(&self) -> Keys {
        let w = StateWriter::open(&self.root.join("state/state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        Keys {
            door: Door::new(w, Arc::new(Stub::new()), "claude_code".into()),
            person,
            secretary,
        }
    }

    /// Run `makibad` until no preparation is left to carry out, then stop it.
    fn carry_out(&self) {
        let root = &self.root;
        let log = root.join("makibad.stderr");
        let mut c = makibad::daemon(root);
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_PERSON_KEY", root.join("elsewhere/person.key"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_GOALS_DIR", root.join("goals"))
            .env("MAKIBA_GH", &self.gh)
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_BASE", "stub");
        for v in [
            "MAKIBA_FAKE_AGENT",
            "MAKIBA_LAUNCH_AGENT",
            "MAKIBA_SECRETARY",
            "MAKIBA_SECRETARY_REMOTE_CONTROL",
        ] {
            c.env_remove(v);
        }
        let mut daemon = c
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let db = Connection::open_with_flags(
            root.join("state/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(120);
        let left = loop {
            let left: i64 = db
                .query_row(
                    "SELECT count(*) FROM commands WHERE verb = 'setup' AND status = 'accepted'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(-1);
            let ended = daemon.try_wait().unwrap().is_some();
            if left == 0 || ended || Instant::now() >= until {
                break left;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = daemon.kill();
        let _ = daemon.wait();
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(left, 0, "the preparations did not finish: {said}");
    }

    /// `makiba screen model`'s `setups`.
    fn cards(&self, lang: &str) -> Vec<Value> {
        let out = Command::new(MAKIBA)
            .args(["screen", "model", "--lang", lang])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["model"]["setups"].as_array().cloned().unwrap_or_default()
    }

    fn count(&self, sql: &str) -> i64 {
        Connection::open(self.root.join("state/state.db"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn applied(&self, repo: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'setup_applied'
             AND json_extract(payload_json, '$.repo') = '{repo}'"
        ))
    }

    /// The writes the stand-in `gh` was asked for on `acme/<name>`.
    fn writes(&self, name: &str) -> Vec<String> {
        let mark = format!("repos/acme/{name}/");
        std::fs::read_to_string(self.log.join("writes"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(&mark))
            .map(String::from)
            .collect()
    }

    fn ruleset_body(&self, name: &str) -> Value {
        let path = self.log.join(format!(
            "body_{}",
            mangled(&format!("repos/acme/{name}/rulesets"))
        ));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The notices to the secretary that name `repo`.
    fn notices(&self, repo: &str) -> Vec<String> {
        let db = Connection::open(self.root.join("state/state.db")).unwrap();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND instr(body, ?1) > 0
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([repo], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn card<'a>(cards: &'a [Value], repo: &str) -> &'a Value {
    cards
        .iter()
        .find(|c| c["repo"] == repo)
        .unwrap_or_else(|| panic!("no card of {repo}: {cards:?}"))
}

fn notes(card: &Value) -> Vec<String> {
    card["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect()
}

/// Apply the kept read of `acme/<name>` as the screen's approval does (`yes`) or as the shell asks,
/// typed `typed`, with the approval key's line `signer`: the result and what was printed.
fn approve(
    org: &Org,
    k: &Keys,
    name: &str,
    yes: bool,
    typed: &str,
    signer: Result<String, String>,
) -> (Result<(), setup::Failure>, String) {
    let repo = format!("acme/{name}");
    let read = card(&org.cards("en"), &repo)["read"].as_i64().unwrap();
    let mut door = |verb: &str, args: Value| k.call(&k.person, verb, args);
    let mut out = Vec::new();
    let r = setup::apply_read_offering(
        &repo,
        name,
        read,
        yes,
        &org.gh.display().to_string(),
        &Offer { signer },
        &mut door,
        &mut typed.as_bytes(),
        &mut out,
    );
    (r, String::from_utf8(out).unwrap())
}

fn checks_of(k: &Keys, slug: &str) -> Value {
    k.call(
        &k.person,
        "config",
        json!({"action": "get", "key": "required_checks", "project": slug}),
    )
    .unwrap()["value"]
        .clone()
}

/// The `-f` field `name` of a logged write.
fn field<'a>(write: &'a str, name: &str) -> Option<&'a str> {
    let mark = format!("-f {name}=");
    let at = write.find(&mark)? + mark.len();
    write[at..].split(" -f ").next()?.split(' ').next()
}

#[test]
fn a_prepared_read_offers_and_applies_what_setup_offers() {
    let org = Org::new();
    let signers = format!("{OTHER}\n");
    let with_line = format!("{OTHER}\n{LINE}\n");
    let missing_all = |name| Repo {
        name,
        history: false,
        checks: &["lint", "tests"],
        trust_paths: false,
        signers: Some(("s-1", &signers)),
    };
    for name in ["full", "fails", "renamed", "moved", "keyless", "unread"] {
        org.repo(&missing_all(name));
    }
    // Everything is there; whether the approval key's line is, only the person's process knows.
    org.repo(&Repo {
        name: "done",
        history: true,
        checks: &[],
        trust_paths: true,
        signers: Some(("s-2", &with_line)),
    });
    org.repo(&Repo {
        name: "trust",
        history: true,
        checks: &[],
        trust_paths: false,
        signers: Some(("s-3", &with_line)),
    });
    // Registered already, its owner allowed: the ruleset is all it lacks that makiba can see.
    org.repo(&Repo {
        name: "rules",
        history: false,
        checks: &[],
        trust_paths: true,
        signers: None,
    });
    std::fs::remove_file(
        org.answers
            .join(mangled("repos/acme/rules/git/ref/heads/main")),
    )
    .unwrap();

    let k = org.keys();
    let set = json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"});
    k.call(&k.person, "config", set).unwrap();
    StateWriter::open(&org.root.join("state/state.db"))
        .unwrap()
        .ensure_project("rules", None, Some("https://github.com/acme/rules"))
        .unwrap();
    for name in [
        "full", "fails", "renamed", "moved", "keyless", "unread", "done", "trust", "rules",
    ] {
        let args = json!({"prepare": true, "repo": format!("acme/{name}")});
        let r = k.call(&k.secretary, "project", args);
        assert!(r.is_ok(), "prepare {name}: {r:?}");
    }
    drop(k);
    org.carry_out();
    let none: Vec<String> = Vec::new();
    for name in ["full", "done", "rules"] {
        assert_eq!(org.writes(name), none, "preparing writes nothing: {name}");
    }

    // The card says what the approval also does, after every note of today, in both languages.
    for lang in ["en", "ja"] {
        let w = Words::new(lang);
        let repo = || ("repo", "acme/full".to_string());
        let full = notes(card(&org.cards(lang), "acme/full"));
        let files = ".github/trust-paths, .github/acceptance-approvers".to_string();
        let expected = [
            w.fill("setup.note.checks", &[repo(), ("x", "lint, tests".into())]),
            w.fill("setup.note.ruleset", &[repo()]),
            w.fill("setup.note.pull", &[repo(), ("x", files)]),
            w.get("setup.note.pull_line"),
        ];
        assert!(full.len() > expected.len(), "{lang}: {full:?}");
        assert_eq!(full[full.len() - expected.len()..], expected, "{lang}");
        assert_eq!(full[0], w.get("setup.note.secretary"), "{lang}: {full:?}");
        for n in &expected {
            assert!(!n.contains('{') && !n.starts_with("setup."), "{lang}: {n}");
        }
        if lang == "ja" {
            assert!(expected.iter().all(|n| !n.is_ascii()), "{expected:?}");
        }
    }

    // A read whose only lack is the ruleset is still put to the person.
    let rules = card(&org.cards("en"), "acme/rules").clone();
    assert!(!rules["approve"].is_null(), "{rules}");
    assert_eq!(
        notes(&rules).last().unwrap(),
        &Words::new("en").fill("setup.note.ruleset", &[("repo", "acme/rules".into())])
    );
    let notice = org.notices("The preparation of acme/rules");
    assert_eq!(notice.len(), 1, "{notice:?}");
    assert!(notice[0].contains("waits for their approval"), "{notice:?}");

    let k = org.keys();
    let key = || Ok(LINE.to_string());

    // The other side: answered no, nothing is applied.
    let (r, out) = approve(&org, &k, "full", false, "n\n", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Apply 1 to 4? [y/N]"), "{out}");
    assert!(out.contains("Nothing applied."), "{out}");
    assert_eq!(org.writes("full"), none, "{out}");
    assert_eq!(checks_of(&k, "full"), Value::Null);
    assert_eq!(org.applied("acme/full"), 0);

    // The branch moved since the read: the pull request is made from the commit read, and appends
    // to the signers file of that commit.
    org.answer(
        "repos/acme/full/git/ref/heads/main",
        r#"{"object": {"sha": "c-newer"}}"#,
    );
    org.signers_at("full", "main", "s-newer", "someone else\n");
    let (r, out) = approve(&org, &k, "full", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    for said in ["Applied 1.", "Applied 2.", "Applied 3."] {
        assert!(out.contains(said), "{said}: {out}");
    }
    assert!(
        out.contains(&format!("Applied 4: pull request {PR}")),
        "{out}"
    );
    assert_eq!(checks_of(&k, "full"), json!("lint,tests"));
    assert_eq!(org.applied("acme/full"), 1);
    let writes = org.writes("full");
    let ruleset: Vec<&String> = writes.iter().filter(|w| w.contains("/rulesets ")).collect();
    assert_eq!(ruleset.len(), 1, "{writes:?}");
    let body = org.ruleset_body("full");
    assert_eq!(body["enforcement"], "active", "{body}");
    assert_eq!(body["bypass_actors"], json!([]), "{body}");
    assert_eq!(
        body["rules"],
        json!([{"type": "deletion"}, {"type": "non_fast_forward"}])
    );
    let made = writes
        .iter()
        .find(|w| w.ends_with("/git/refs"))
        .expect("a branch");
    assert_eq!(field(made, "sha"), Some("c-full"), "{made}");
    let put = |path: &str| {
        writes
            .iter()
            .find(|w| w.contains("-X PUT") && w.ends_with(path))
            .unwrap_or_else(|| panic!("no write of {path}: {writes:?}"))
            .clone()
    };
    let signed = put("contents/.github/acceptance-approvers");
    assert_eq!(field(&signed, "sha"), Some("s-1"), "{signed}");
    assert_eq!(
        field(&signed, "content"),
        Some(base64(format!("{OTHER}\n{LINE}\n").as_bytes()).as_str()),
        "{signed}"
    );
    let trust = put("contents/.github/trust-paths");
    assert_eq!(field(&trust, "sha"), None, "{trust}");
    assert!(writes.iter().any(|w| w.ends_with("/pulls")), "{writes:?}");
    let order: Vec<usize> = ["Applied 2.", "Applied 3.", "Applied 4:"]
        .iter()
        .map(|s| out.find(s).unwrap())
        .collect();
    assert!(order.windows(2).all(|p| p[0] < p[1]), "{out}");

    // The ruleset is refused: it is said after the checks' outcome, and the pull request is still
    // opened.
    org.write_fails("repos/acme/fails/rulesets", RULESET_FAILS);
    let (r, out) = approve(&org, &k, "fails", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    let checks = out.find("Applied 2.").expect(&out);
    let refused = out.find("Not applied 3: ").expect(&out);
    assert!(checks < refused, "{out}");
    assert!(!out.contains("Applied 3."), "{out}");
    assert!(
        out.contains(&format!("Applied 4: pull request {PR}")),
        "{out}"
    );

    // The default branch is another now: none of the three is applied, said once.
    org.answer("repos/acme/renamed", r#"{"default_branch": "trunk"}"#);
    let (r, out) = approve(&org, &k, "renamed", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert_eq!(out.matches("Not applied 2 to 4: ").count(), 1, "{out}");
    assert!(out.contains("trunk"), "{out}");
    assert_eq!(org.writes("renamed"), none, "{out}");
    assert_eq!(checks_of(&k, "renamed"), Value::Null);

    // The signers file at the commit read is not the one read: no pull request.
    org.signers_at("moved", "c-moved", "s-other", &signers);
    let (r, out) = approve(&org, &k, "moved", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("Not applied 4: .github/acceptance-approvers"),
        "{out}"
    );
    assert!(
        !org.writes("moved")
            .iter()
            .any(|w| w.contains("/git/refs") || w.contains("-X PUT")),
        "{:?}",
        org.writes("moved")
    );

    // The approval key cannot be read: no pull request, said why.
    let (r, out) = approve(&org, &k, "keyless", true, "", Err("no key here".into()));
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("Not applied 4: approval key: no key here"),
        "{out}"
    );
    assert!(
        !org.writes("keyless")
            .iter()
            .any(|w| w.contains("/git/refs")),
        "{:?}",
        org.writes("keyless")
    );

    // The signers file cannot be read at the commit read: no pull request, said why.
    std::fs::remove_file(org.answers.join(mangled(
        "repos/acme/unread/contents/.github/acceptance-approvers?ref=c-unread",
    )))
    .unwrap();
    let (r, out) = approve(&org, &k, "unread", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("Not applied 4: cannot read .github/acceptance-approvers"),
        "{out}"
    );
    assert!(
        !org.writes("unread").iter().any(|w| w.contains("/git/refs")),
        "{:?}",
        org.writes("unread")
    );

    // Both files there and the line in the signers file: nothing is opened, and it is said.
    let (r, out) = approve(&org, &k, "done", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Nothing to add for 2: "), "{out}");
    assert_eq!(org.writes("done"), none, "{out}");

    // The trust list alone is missing: the pull request adds it alone.
    let (r, out) = approve(&org, &k, "trust", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains(&format!("Applied 2: pull request {PR}")),
        "{out}"
    );
    let writes = org.writes("trust");
    let puts: Vec<&String> = writes.iter().filter(|w| w.contains("-X PUT")).collect();
    assert_eq!(puts.len(), 1, "{writes:?}");
    assert!(
        puts[0].ends_with("contents/.github/trust-paths"),
        "{writes:?}"
    );

    // The registered repository's ruleset, applied with nothing the door sets.
    let (r, out) = approve(&org, &k, "rules", true, "", key());
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Applied 1."), "{out}");
    assert_eq!(org.writes("rules").len(), 1, "{:?}", org.writes("rules"));
    assert_eq!(org.applied("acme/rules"), 1);
}
