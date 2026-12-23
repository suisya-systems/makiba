//! Issue 2747: `makiba setup` proposes PyPI's two hosts, from the table of package hosts, for a
//! repository whose Python lockfile or requirements file shows PyPI. Each file is read in a strict
//! form: another index, or a form that is not read, is a question and never a host.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` path from a fixture file.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Org {
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    _tmp: tempfile::TempDir,
    _ghdir: tempfile::TempDir,
}

impl Org {
    /// The repository `acme/shop` holding `files`, each with its content.
    fn new(files: &[(&str, &str)]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-python-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let org = Org {
            door,
            person,
            gh,
            answers,
            _tmp: tmp,
            _ghdir: ghdir,
        };
        org.answer(
            "repos/acme/shop",
            r#"{"full_name": "acme/shop", "default_branch": "main"}"#,
        );
        org.holds(files);
        org
    }

    /// From here the repository holds `files`.
    fn holds(&self, files: &[(&str, &str)]) {
        let tree: Vec<Value> = files
            .iter()
            .map(|(p, _)| json!({"path": p, "type": "blob"}))
            .collect();
        self.answer(
            "repos/acme/shop/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        for (path, text) in files {
            self.answer(&format!("repos/acme/shop/contents/{path}?ref=main"), text);
        }
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn call(&self, verb: &str, args: Value) -> Result<Value, (makiba::spec::ErrorKind, String)> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }

    fn hosts(&self) -> String {
        let got = self
            .call(
                "config",
                json!({"action": "get", "key": "network_hosts", "project": "shop"}),
            )
            .unwrap();
        got["value"].as_str().unwrap_or_default().to_string()
    }

    fn setup(&self, typed: &str) -> String {
        let mut door = |verb: &str, args: Value| self.call(verb, args);
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let r = setup::run(
            "acme/shop",
            None,
            &self.gh.display().to_string(),
            &mut door,
            &mut input,
            &mut out,
        );
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }
}

/// What `setup` prints for a repository of `files`, answered no.
fn read(files: &[(&str, &str)]) -> String {
    Org::new(files).setup("n\n")
}

/// The line that lists the proposed hosts, empty when none is.
fn hosts_line(out: &str) -> &str {
    out.lines()
        .find(|l| l.contains("network_hosts of shop:"))
        .unwrap_or("")
}

const PYPI_HOSTS: &str = "network_hosts of shop: files.pythonhosted.org,pypi.org";

const UV_PYPI: &str = "version = 1
requires-python = \">=3.12\"

[[package]]
name = \"shop\"
version = \"0.1.0\"
source = { editable = \".\" }

[[package]]
name = \"anyio\"
version = \"4.4.0\"
source = { registry = \"https://pypi.org/simple\" }
sdist = { url = \"https://files.pythonhosted.org/packages/a.tar.gz\", size = 1 }
";

const UV_MIRROR: &str = "version = 1

[[package]]
name = \"anyio\"
version = \"4.4.0\"
source = { registry = \"https://pypi.org/simple\" }

[[package]]
name = \"b\"
version = \"1.0.0\"
source = { registry = \"https://mirror.example.com/simple\" }
";

const PYPROJECT: &str = "[project]\nname = \"shop\"\ndependencies = [\"anyio\"]\n";

#[test]
fn a_lockfile_of_pypi_proposes_both_hosts_and_lists_them_only_on_yes() {
    let files = [("pyproject.toml", PYPROJECT), ("uv.lock", UV_PYPI)];
    let org = Org::new(&files);
    let out = org.setup("n\n");
    assert!(hosts_line(&out).contains(PYPI_HOSTS), "{out}");
    for line in [
        "   - pypi.org: packages from PyPI, as uv.lock shows",
        "   - files.pythonhosted.org: packages from PyPI, as uv.lock shows",
    ] {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
    // The lockfile beside it says where its packages come from.
    assert!(!out.contains("- pyproject.toml:"), "{out}");
    assert_eq!(org.hosts(), "", "nothing listed on no");
    org.setup("y\n");
    assert_eq!(org.hosts(), "files.pythonhosted.org,pypi.org");
}

#[test]
fn another_index_is_a_question_and_no_host() {
    for (name, text) in [
        ("uv.lock", UV_MIRROR),
        (
            "requirements.txt",
            "--index-url https://mirror.example.com/simple\nrequests==2.0\n",
        ),
    ] {
        let out = read(&[(name, text)]);
        assert_eq!(hosts_line(&out), "", "{name}: {out}");
        let question = format!("- {name}: ");
        assert!(out.contains(&question), "{name}: {out}");
        assert!(out.contains("mirror.example.com"), "{name}: {out}");
    }
}

#[test]
fn a_pyproject_with_no_lockfile_beside_it_is_a_question_and_no_host() {
    let out = read(&[("pyproject.toml", PYPROJECT)]);
    assert_eq!(hosts_line(&out), "", "{out}");
    assert!(
        out.contains("- pyproject.toml: makiba does not read this file"),
        "{out}"
    );
    // A lockfile in a folder above may not cover the project.
    let out = read(&[("uv.lock", UV_PYPI), ("tool/pyproject.toml", PYPROJECT)]);
    assert!(hosts_line(&out).contains(PYPI_HOSTS), "{out}");
    assert!(
        out.contains("- tool/pyproject.toml: makiba does not read this file"),
        "{out}"
    );
}

#[test]
fn each_file_is_read_in_its_accepted_form_alone() {
    let poetry = |source: &str| {
        format!(
            "[[package]]\nname = \"anyio\"\nversion = \"4.4.0\"\n\n[[package]]\nname = \"b\"\nversion = \"1\"\n{source}\n[metadata]\nlock-version = \"2.1\"\n"
        )
    };
    let source = |kind: &str| {
        format!("\n[package.source]\ntype = \"{kind}\"\nurl = \"https://example.com/x\"\n")
    };
    let pipfile = |url: &str, entry: &str| {
        format!(
            r#"{{"_meta": {{"pipfile-spec": 6, "sources": [{{"name": "pypi", "url": "{url}"}}]}}, "default": {{"anyio": {entry}}}, "develop": {{}}}}"#
        )
    };
    const PYPI: &str = "https://pypi.org/simple";
    let hash = "a".repeat(64);
    let pinned = format!(
        "# by pip-compile\n-i https://pypi.org/simple\nanyio[trio]==4.4.0 \\\n    --hash=sha256:{hash}\n    # via shop\nidna>=2,<4 ; python_version < \"3.9\"  # why\n"
    );
    // (file, content, whether the hosts are proposed, whether it is asked about)
    let cases: Vec<(&str, String, bool, bool)> = vec![
        (
            "uv.lock",
            UV_PYPI.replace("version = 1", "version = 2"),
            false,
            true,
        ),
        (
            "uv.lock",
            format!(
                "{UV_PYPI}\n[[package]]\nname = \"c\"\nsource = {{ git = \"https://example.com/c\" }}\n"
            ),
            true,
            true,
        ),
        (
            "uv.lock",
            format!("{UV_PYPI}\n[[package]]\nname = \"c\"\n"),
            false,
            true,
        ),
        ("poetry.lock", poetry(""), true, false),
        ("poetry.lock", poetry(&source("directory")), true, false),
        ("poetry.lock", poetry(&source("git")), true, true),
        ("poetry.lock", poetry(&source("legacy")), false, true),
        ("poetry.lock", poetry("").replace("2.1", "1.1"), false, true),
        (
            "Pipfile.lock",
            pipfile(PYPI, r#"{"version": "==4.4.0", "index": "pypi"}"#),
            true,
            false,
        ),
        (
            "Pipfile.lock",
            pipfile("https://example.com/simple", r#"{"version": "==4.4.0"}"#),
            false,
            true,
        ),
        ("Pipfile.lock", pipfile(PYPI, "null"), false, true),
        ("Pipfile.lock", pipfile(PYPI, "1"), false, true),
        ("Pipfile.lock", pipfile(PYPI, "{}"), false, true),
        (
            "Pipfile.lock",
            pipfile(PYPI, r#"{"version": ">=4"}"#),
            false,
            true,
        ),
        ("requirements.txt", pinned, true, false),
        (
            "requirements-dev.txt",
            "-r requirements.txt\npytest\n".into(),
            false,
            true,
        ),
        (
            "requirements.txt",
            "--extra-index-url https://example.com/s\nanyio\n".into(),
            false,
            true,
        ),
        (
            "requirements.txt",
            "anyio @ https://example.com/anyio.whl\n".into(),
            false,
            true,
        ),
        (
            "requirements.txt",
            "git+https://example.com/a.git\n".into(),
            false,
            true,
        ),
        ("requirements.txt", "anyio-1.0.tar.gz\n".into(), false, true),
        (
            "requirements.txt",
            "anyio ; os_name == \"a\" --index-url=https://example.com\n".into(),
            false,
            true,
        ),
        ("requirements.txt", "# nothing\n".into(), false, false),
    ];
    // One door for all of them: each is read and answered no, so nothing of one stays for the next.
    let org = Org::new(&[]);
    for (name, text, proposed, asked) in cases {
        org.holds(&[(name, &text)]);
        let out = org.setup("n\n");
        assert_eq!(
            hosts_line(&out).contains(PYPI_HOSTS),
            proposed,
            "{name}\n{text}\n{out}"
        );
        assert_eq!(
            out.contains(&format!("- {name}: ")),
            asked,
            "{name}\n{text}\n{out}"
        );
        assert!(!hosts_line(&out).contains("example.com"), "{out}");
    }
    // A configuration that is not read stops a requirements file, not a lockfile.
    let out = read(&[("uv.toml", ""), ("api/requirements.txt", "anyio\n")]);
    assert_eq!(hosts_line(&out), "", "{out}");
    assert!(out.contains("- api/requirements.txt: "), "{out}");
    let out = read(&[("pip.conf", ""), ("uv.lock", UV_PYPI)]);
    assert!(hosts_line(&out).contains(PYPI_HOSTS), "{out}");
}

#[test]
fn the_screen_words_name_the_source_in_english_and_japanese() {
    let record = json!({"repo": "acme/shop", "slug": "shop", "slug_why": null, "read": 1,
        "register": true, "ci_reported": false, "add_owner": false, "owners_read": "",
        "hosts_read": "", "notes": [], "blocked": null,
        "hosts": [{"host": "pypi.org", "sources": [{"kind": "pypi", "path": "uv.lock"}]}]});
    let status = json!({
        "makibad": {"pid": 1, "heartbeat_at": "2026-11-24T09:00:00.000Z", "subscribed": true,
                    "running": true},
        "organization": "makiba", "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pull_requests": [], "ranges": [], "pending": [], "next_work": null, "setups": [record],
    });
    for (lang, reason) in [
        ("en", "uv.lock takes packages from PyPI"),
        (
            "ja",
            // "uv.lock takes packages from PyPI"; no Japanese may stand under tests/.
            "uv.lock \u{304c} PyPI \u{304b}\u{3089}\u{30d1}\u{30c3}\u{30b1}\u{30fc}\u{30b8}\u{3092}\u{53d6}\u{5f97}\u{3057}\u{307e}\u{3059}",
        ),
    ] {
        let model = screen::model(&status, 1_795_514_400_000, &Words::new(lang));
        assert_eq!(model["setups"][0]["hosts"][0]["reason"], reason, "{model}");
    }
}
