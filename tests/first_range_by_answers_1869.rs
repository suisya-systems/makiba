//! Issue 1869 (the bar of Issue 1865, goal G10 "It installs as one binary"): a person with only
//! the install line and a repository name reaches "first range approved" by answering questions.
//!
//! A scripted run on a clean host, every folder a temporary one: `sh install.sh --with-base` from
//! release folders read through `file://` (as tests/install_one_command_1746.rs), then the
//! installed `makiba up` on the stand-in base, `makiba setup acme/shop` answered `y` and `2`, and
//! `makiba range approve <id>` answered `y`. The stand-ins are `gh` (GitHub: answers by the last
//! argument of `gh api`, and the Issue lists of a range's read), `claude`, `hc` and the base
//! (`MAKIBA_BASE=stub`); the repository is a bare one that `MAKIBA_GIT_URL` points at. The range is
//! proposed with the secretary's token, as the secretary's act: nothing the person types.
//!
//! Not on main yet, so not run here: the ruleset and required checks (Issue 1868) and the shell
//! profile and the Claude login probe (Issue 1870). makibad reaches an approved range without them;
//! their own Issues' tests show those steps.
//!
//! Every wait is on a record (a status row, a ledger read); the time caps only stop a hang.

mod common;

use common::makibad;
use makiba::base::version::PINNED;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGETS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];

/// `gh api ... <path>`: the file named by the path (`/?=&%` made `_`) in `$GH_ANSWERS`, else a
/// failure; every `api` call is kept in `$GH_CALLS`. `gh issue|pr list ... --state <s>`: the file
/// `<what>-<s>.json`, else `[]`. Anything else fails.
const GH: &str = r#"#!/bin/sh
if [ "$1" = api ]; then
  printf '%s\n' "$*" >> "$GH_CALLS"
  for a; do last=$a; done
  f="$GH_ANSWERS/$(printf %s "$last" | tr '/?=&%' '_____')"
  if [ -f "$f" ]; then cat "$f"; exit 0; fi
  echo 'gh: Not Found (HTTP 404)' >&2; exit 1
fi
what="$1 $2"
case "$what" in
  "issue list"|"pr list") ;;
  *) echo "unexpected call: $*" >&2; exit 1 ;;
esac
state=
while [ $# -gt 0 ]; do
  case "$1" in --state) state=$2; shift 2 ;; *) shift ;; esac
done
f="$GH_ANSWERS/${what%% *}-$state.json"
if [ -f "$f" ]; then cat "$f"; else echo '[]'; fi
"#;

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn sha256(file: &Path) -> String {
    let out = Command::new("sha256sum")
        .arg(file)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(file)
                .output()
        })
        .expect("sha256sum or shasum");
    String::from_utf8_lossy(&out.stdout)[..64].to_string()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait_until(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < until, "watchdog: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    /// What the person typed, in order: only answers.
    typed: Vec<String>,
    /// Everything printed to the person.
    said: String,
}

impl Host {
    fn new() -> Host {
        let tmp = common::exe::private_folder("first-range-");
        let root = tmp.path().to_path_buf();
        let host = Host {
            _tmp: tmp,
            root,
            typed: Vec::new(),
            said: String::new(),
        };
        for d in [
            "stage",
            "prefix",
            "scratch",
            "shims",
            "home",
            "config",
            "state",
            "run",
            "tmp",
            "answers",
            "repos",
            "workers",
            "remote/acme",
        ] {
            fs::create_dir_all(host.p(d)).unwrap();
        }
        // not an executable: the socket folder's mode, owner only
        fs::set_permissions(host.p("run"), fs::Permissions::from_mode(0o700)).unwrap();
        // The releases: the real makiba, and a base the stand-in replaces when it runs.
        common::exe::copy(Path::new(MAKIBA), &host.p("stage/makiba"));
        fs::write(host.p("stage/herdr-core"), "#!/bin/sh\necho the core\n").unwrap();
        host.release(
            &host.p("rel/latest/download"),
            "makiba",
            |t| format!("makiba-{VERSION}-{t}.tar.gz"),
            VERSION,
        );
        host.release(
            &host.p("base").join("core").join(PINNED),
            "herdr-core",
            |_| "herdr-core.tar.gz".to_string(),
            PINNED,
        );
        // The stand-ins.
        let (a, b, c) = makiba::agents::version::LOWEST;
        host.script("claude", &format!("echo '{a}.{b}.{c} (Claude Code)'"));
        host.script("hc", ":");
        let one: &[(&str, &[i64])] = &[("acme/shop", &[1])];
        common::exe::write(
            &host.p("shims/gh"),
            common::issue_authors::answers(GH, common::issue_authors::Known::These(one)),
        );
        // GitHub's repository: main with a README and a test, nothing of makiba's yet.
        let tree = json!({"truncated": false, "tree": [
            {"path": "README", "type": "blob", "mode": "100644", "sha": "r1"},
            {"path": "tests/a.rs", "type": "blob", "mode": "100644", "sha": "t1"}]});
        for (name, body) in [
            (
                "repos_acme_shop",
                r#"{"default_branch": "main"}"#.to_string(),
            ),
            (
                "repos_acme_shop_git_trees_main_recursive_1",
                tree.to_string(),
            ),
            // Both history rules active, so that setup proposes no ruleset (Issue 1868).
            (
                "repos_acme_shop_rules_branches_main",
                r#"[{"type": "deletion"}, {"type": "non_fast_forward"}]"#.into(),
            ),
            (
                "repos_acme_shop_pulls_head_acme:makiba-setup_state_open",
                "[]".into(),
            ),
            (
                "repos_acme_shop_git_ref_heads_main",
                r#"{"object": {"sha": "s1"}}"#.into(),
            ),
            ("repos_acme_shop_git_refs", "{}".into()),
            ("repos_acme_shop_contents_.github_trust-paths", "{}".into()),
            (
                "repos_acme_shop_contents_.github_acceptance-approvers",
                "{}".into(),
            ),
            (
                "repos_acme_shop_pulls",
                r#"{"number": 1, "html_url": "https://github.com/acme/shop/pull/1"}"#.into(),
            ),
        ] {
            fs::write(host.p("answers").join(name), body).unwrap();
        }
        let one = json!({"number": 1, "title": "One", "body": "Do one.", "labels": [],
                         "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                         "updatedAt": "2026-11-01T00:00:00Z", "comments": []});
        fs::write(host.p("answers/issue-open.json"), json!([one]).to_string()).unwrap();
        // The repository makibad clones.
        let work = host.p("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("README"), "one\n").unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["add", "README"]);
        git(&work, &["commit", "-q", "-m", "one"]);
        let bare = host.p("remote/acme/shop.git");
        git(
            &host.root,
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
        host
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn script(&self, name: &str, body: &str) {
        common::exe::write(&self.p("shims").join(name), format!("#!/bin/sh\n{body}\n"));
    }

    /// In `folder`, one archive of `member`, linked under each target's name, and the manifest.
    fn release(&self, folder: &Path, member: &str, name: impl Fn(&str) -> String, version: &str) {
        fs::create_dir_all(folder).unwrap();
        let archive = folder.join("archive");
        let tar = Command::new("tar")
            .arg("czf")
            .arg(&archive)
            .arg("-C")
            .arg(self.p("stage"))
            .arg(member)
            .status()
            .expect("tar runs");
        assert!(tar.success());
        let sha = sha256(&archive);
        let entries = TARGETS.map(|t| {
            let file = folder.join(name(t));
            if !file.exists() {
                fs::hard_link(&archive, &file).unwrap();
            }
            format!(
                r#""{t}": {{"url": "file://{}", "sha256": "{sha}"}}"#,
                file.display()
            )
        });
        fs::write(
            folder.join("manifest.json"),
            format!(
                r#"{{"version": "{version}", "targets": {{{}}}}}"#,
                entries.join(",")
            ),
        )
        .unwrap();
    }

    /// The person's shell: only what is set here.
    fn shell(&self, c: &mut Command) {
        c.env_clear()
            .env(makibad::KNOWLEDGE_ENV, makibad::knowledge(&self.root))
            .env(
                "PATH",
                format!(
                    "{}:{}:/usr/bin:/bin",
                    self.p("shims").display(),
                    self.p("prefix/bin").display()
                ),
            )
            .env("HOME", self.p("home"))
            .env("TMPDIR", self.p("tmp"))
            .env("XDG_CONFIG_HOME", self.p("config"))
            .env("XDG_STATE_HOME", self.p("state"))
            .env("XDG_RUNTIME_DIR", self.p("run"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HC_BIN", self.p("shims/hc"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_STUB_LAUNCHES", self.p("launches"))
            .env("MAKIBA_GH", self.p("shims/gh"))
            .env("GH_ANSWERS", self.p("answers"))
            .env("GH_CALLS", self.p("gh-calls"))
            .env(
                "MAKIBA_GIT_URL",
                format!("file://{}", self.p("remote").display()),
            )
            .env("MAKIBA_REPOS_DIR", self.p("repos"))
            .env("MAKIBA_WORKERS_DIR", self.p("workers"))
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1);
    }

    /// The person types `line` at the shell, then `answers`, each a line.
    fn person(&mut self, line: &[&str], answers: &[&str]) -> Output {
        let (program, args) = line.split_first().unwrap();
        let mut c = Command::new(program);
        c.args(args);
        self.shell(&mut c);
        if *program == "sh" {
            // The install line on the clean host: no stand-in of the base comes first, and the
            // releases are where the line reads them.
            c.env_remove("HC_BIN")
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.p("prefix/bin").display()),
                )
                .env(
                    "MAKIBA_RELEASES_URL",
                    format!("file://{}", self.p("rel").display()),
                )
                .env(
                    "HERDR_RELEASES_URL",
                    format!("file://{}", self.p("base").display()),
                )
                .env("TMPDIR", self.p("scratch"));
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for a in answers {
            self.typed.push(a.to_string());
            let _ = writeln!(stdin, "{a}");
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        self.said.push_str(&String::from_utf8_lossy(&out.stdout));
        self.said.push_str(&String::from_utf8_lossy(&out.stderr));
        out
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.p("state/makiba/state.db")).unwrap_or(json!({}))
    }

    /// The secretary's token and the agents' port, from the secretary's launch on the stand-in.
    fn secretary(&self) -> (String, u16) {
        let launches = fs::read_to_string(self.p("launches")).unwrap_or_default();
        for line in launches.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            let argv: Vec<&str> = v["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let Some(i) = argv.iter().position(|a| *a == "--mcp-config") else {
                continue;
            };
            // The configuration is in the door file the argument names (Issue 2509).
            let text =
                fs::read_to_string(argv[i + 1]).unwrap_or_else(|e| panic!("{}: {e}", argv[i + 1]));
            let config: Value = serde_json::from_str(&text).unwrap();
            let server = &config["mcpServers"]["makiba"];
            let token = server["headers"]["Authorization"]
                .as_str()
                .and_then(|a| a.strip_prefix("Bearer "))
                .unwrap();
            let url = server["url"].as_str().unwrap();
            let port = url
                .rsplit_once(':')
                .unwrap()
                .1
                .trim_end_matches("/mcp")
                .parse()
                .unwrap();
            return (token.to_string(), port);
        }
        panic!("no secretary launch: {launches}");
    }

    /// The secretary's tool call `name` with `args`.
    fn tool(&self, name: &str, args: Value) -> Value {
        let (token, port) = self.secretary();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": name, "arguments": args}})
        .to_string();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let v: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{all:?}: {e}"));
        let result = &v["result"];
        assert_ne!(result["isError"], json!(true), "{v}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn range(&self, id: i64) -> Value {
        self.status()["ranges"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

impl Drop for Host {
    /// The `makibad` that `up` started is ended here.
    fn drop(&mut self) {
        let lock = self.p("state/makiba/makibad.lock");
        if let Some(pid) = fs::read_to_string(lock)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until && unsafe { libc::kill(pid, 0) } == 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[test]
fn the_install_line_and_a_repository_name_reach_an_approved_range_by_answers() {
    let mut host = Host::new();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    let prefix = host.p("prefix");

    // 1. The install line.
    let out = host.person(
        &[
            "sh",
            script.to_str().unwrap(),
            "--with-base",
            "--prefix",
            prefix.to_str().unwrap(),
        ],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out));
    let makiba = host.p("prefix/bin/makiba");
    let makiba = makiba.to_str().unwrap().to_string();

    // 2. makiba up.
    let out = host.person(&[&makiba, "up"], &[]);
    assert!(out.status.success(), "{}", text(&out));
    wait_until("makibad records its merge approval mode", 60, || {
        let mode = host.status()["merge_approval_mode"].clone();
        mode == json!("human") || mode == json!("acceptance")
    });

    // 3. makiba setup with the repository's name: yes, then 2.
    let out = host.person(&[&makiba, "setup", "acme/shop"], &["y", "2"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(said.contains("Apply 1 to 3? [y/N] "), "{said}");
    assert!(
        said.contains("Applied 3: pull request https://github.com/acme/shop/pull/1"),
        "{said}"
    );
    let calls = fs::read_to_string(host.p("gh-calls")).unwrap();
    // The body holds new lines: the call that opens it spans lines of the record.
    assert!(
        calls.contains("api -X POST -f title=")
            && calls.contains("-f head=makiba-setup -f base=main")
            && calls.lines().any(|l| l.ends_with(" repos/acme/shop/pulls")),
        "{calls}"
    );
    assert!(
        calls.lines().any(|l| l.contains("-X PUT")
            && l.ends_with("repos/acme/shop/contents/.github/acceptance-approvers")),
        "the approval key's line is in the pull request: {calls}"
    );
    wait_until("project shop is registered with the answer 2", 120, || {
        host.status()["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| {
                p["slug"] == json!("shop") && p["merge_approval_mode_set"] == json!("acceptance")
            })
    });

    // 4. The secretary proposes a range of Issue 1; makibad reads it.
    let id = host.tool(
        "range",
        json!({"action": "propose", "project": "shop", "issues": [1], "at_once": 1,
               "budget_tasks": 1, "brief_head": "The first range."}),
    )["id"]
        .as_i64()
        .unwrap();
    wait_until("the range has a complete read", 120, || {
        host.range(id)["read_id"].is_i64()
    });

    // 5. The person approves it: the line, then yes.
    let out = host.person(&[&makiba, "range", "approve", &id.to_string()], &["y"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        host.range(id)["status"],
        json!("active"),
        "{}",
        host.range(id)
    );

    // Only answers were typed, and nothing asked the person to copy a line or open a page.
    assert_eq!(host.typed, ["y", "2", "y"]);
    assert!(
        !host.said.contains("github.com/acme/shop/new/"),
        "{}",
        host.said
    );
    assert!(!host.said.contains("open this page"), "{}", host.said);
}
