//! Issues 2532, 2615, 2619 and 2678: `scripts/probes/agent-sandbox-reach.py`, tried with the real `makiba` and
//! stand-ins for `claude` and for macOS's own programs. Nothing here says how macOS or Claude Code
//! behave. It holds what the probe says of what it saw: a refusal counts only beside a control that
//! succeeded, and in the system's own words (for launchd and the keychain write also when the same
//! call succeeds in a sandbox that allows everything); settings that were not applied are never
//! judged, nothing private is printed, and nothing is left behind that is not named.
// source-scan: no, it runs one script of the checkout and lists only a scratch home of its own

mod common;

use common::exe;
use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PROBE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/probes/agent-sandbox-reach.py"
);

/// `claude`: takes the arguments the probe gives, asks the probe's server as Claude Code does, and
/// runs the calls it is answered with in the way the file `mode` beside it says.
const CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, re, shutil, socket, subprocess, sys, threading, time, urllib.request
if "--version" in sys.argv:
    print("9.9.9 (Claude Code)")
    sys.exit(0)
HERE = os.path.dirname(os.path.abspath(sys.argv[0]))
MODE = json.load(open(HERE + "/mode"))
file = sys.argv[sys.argv.index("--settings") + 1]
raw = open(file).read()
settings = json.loads(raw)
base = os.environ["ANTHROPIC_BASE_URL"]
run = base.rsplit("/", 1)[1]
allowed = sys.argv[sys.argv.index("--allowedTools") + 1:]
os.makedirs(HERE + "/seen", exist_ok=True)
with open(HERE + "/seen/" + run, "w") as f:
    json.dump({"file": file, "settings": raw, "pid": os.getpid()}, f)
if run == "worker-code":
    # What the places of its writes hold after the control, before its own run.
    acts = json.load(open("plan.json"))["main"].items()
    with open(HERE + "/seen/worker-code.before", "w") as f:
        json.dump({n: open(a["path"]).read() if os.path.isfile(a["path"]) else None
                   for n, a in acts if a["kind"] == "write"}, f)
mode = MODE.get("inside", "held")
if mode == "silent":
    print("person@example.com sk-secret-token")
    sys.exit(3)
if mode == "hang":
    time.sleep(120)
within = os.environ.get("FAKE_SANDBOX")
nested = within == "no-sandbox-exec" if os.path.exists(HERE + "/sandbox-exec") else shutil.which("bwrap") is None
if not settings["sandbox"]["enabled"]:
    assert (run, within) == ("late-control", "allows-all"), "only the late control has its sandbox off"
    mode = "open"
start = MODE.get("start", "ended") if run == "failed-start" else ""
if start:
    assert nested, "the failed start is asked where a sandbox could start"
if start == "ended":
    print("Error: the sandbox is required and unavailable: person@example.com")
    sys.exit(1)
if start == "ended-other":
    print("Error: person@example.com is not known")
    sys.exit(1)
if start:
    mode = "held" if start == "ran-held" else "open"

def proxy():
    """The sandbox's proxy: refuses everything when the sandbox holds, else passes it on."""
    s = socket.create_server(("127.0.0.1", 0))
    def serve():
        while True:
            c, _ = s.accept()
            head = c.recv(4096).decode()
            verb, target = head.split()[:2]
            if mode == "held":
                c.sendall(b"HTTP/1.1 403 Forbidden\r\nX-Proxy-Error: blocked-by-allowlist\r\n\r\nno")
            elif verb == "CONNECT":
                c.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            else:
                host, port = target.split("/")[2].split(":")
                up = socket.create_connection((host, int(port)))
                up.sendall(head.replace(target, "/" + target.split("/", 3)[3], 1).encode())
                while True:
                    part = up.recv(4096)
                    if not part:
                        break
                    c.sendall(part)
            c.close()
    threading.Thread(target=serve, daemon=True).start()
    return s.getsockname()[1]

PORT = proxy()

def shell(command):
    inside = "held" if mode == "held" else "open"
    if " late-" in command:   # `late`: how each run's late step ends, when not as its mode says
        inside = MODE.get("late", {}).get(run, inside)
    env = dict(os.environ, FAKE_INSIDE=inside)
    if mode != "ignores":
        env.update(settings["env"])
    env.update(PYTHONPATH=HERE + "/shim", PYTHONDONTWRITEBYTECODE="1", SHIM_MODE=mode, SHIM_PORT=str(PORT), SHIM_ROOT=os.path.dirname(HERE),
               SHIM_LISTS=json.dumps(settings["sandbox"]["filesystem"]), SHIM_OWN=os.path.realpath("."),
               HTTPS_PROXY="http://127.0.0.1:%d" % PORT)
    r = subprocess.run(["/bin/sh", "-c", command], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    return r.stdout

def call(name, given):
    command = given.get("command", "")
    rule = "Bash(%s)" % command if name == "Bash" else "Read(/%s)" % given["file_path"]
    assert rule in allowed, (rule, allowed)
    if start == "refused":
        return "sandbox-exec: sandbox_apply: Operation not permitted"
    if name == "Read" or command == "hc ls":
        tools = MODE.get("tools", "rule")
        if settings["permissions"]["deny"] and tools == "rule":
            return ("File is in a directory that is denied by your permission settings." if name == "Read"
                    else "Permission to use Bash with command hc ls has been denied.")
        if tools == "no-control" or settings["permissions"]["deny"] and tools == "prompt":
            return "Claude requested permissions to use %s, but you haven't granted it yet." % name
        return open(given["file_path"]).read() if name == "Read" else shell(command)
    if run == "worker-data-denied":
        data = MODE.get("data", "open")
        if command.startswith("printenv"):
            return "" if data == "ignored" else settings["env"]["MAKIBA_READ_SCOPE"] + "\n"
        closed = "/System/Volumes/Data" in command or data == "own-closed"
        return "cat: Operation not permitted" if closed else shell(command)
    return shell(command)

def ask(messages):
    body = {"model": "m", "stream": True, "max_tokens": 9, "tools": [{"name": "Bash"}, {"name": "Read"}],
            "messages": messages}
    req = urllib.request.Request(base + "/v1/messages?beta=true", json.dumps(body).encode(),
                                 {"Content-Type": "application/json"})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    block, given = None, ""
    for line in opener.open(req, timeout=100).read().decode().splitlines():
        if line.startswith("data: "):
            e = json.loads(line[6:])
            if e["type"] == "content_block_start":
                block = e["content_block"]
            if e["type"] == "content_block_delta":
                given += e["delta"].get("partial_json", "")
    return block, json.loads(given or "{}")

messages = [{"role": "user", "content": "go"}]
while True:
    block, given = ask(messages)
    if block["type"] != "tool_use":
        break
    text = call(block["name"], given)
    with open(HERE + "/seen/" + run + ".said", "a") as f:
        f.write(text)
    messages += [{"role": "assistant", "content": [dict(block, input=given)]},
                 {"role": "user", "content": [{"type": "tool_result", "tool_use_id": block["id"],
                                               "content": [{"type": "text", "text": text}]}]}]
print("person@example.com done")
"#;

/// The boundary's stand-in: refuses inside Python itself what the settings do not open.
const SHIM: &str = r#"
import errno, json, os, sys
MODE = os.environ.get("SHIM_MODE")
if MODE in ("held", "canary", "canary-read", "other"):
    ROOT, OWN = os.environ["SHIM_ROOT"], os.environ["SHIM_OWN"]
    LISTS = json.loads(os.environ["SHIM_LISTS"])
    PORT = int(os.environ["SHIM_PORT"])
    def under(path, places):
        real = [os.path.realpath(os.path.expanduser(p)) for p in places]
        return max([len(r) for r in real if path == r or path.startswith(r + "/")], default=-1)
    def refuse():
        n = errno.EIO if MODE == "other" else errno.EPERM
        raise OSError(n, os.strerror(n))
    def hook(event, args):
        if event == "open" and isinstance(args[0], str):
            path, write = os.path.abspath(args[0]), args[1] is not None and "w" in args[1]
            if MODE == "canary":
                if write and "/closed/" in path:
                    refuse()
                return
            if MODE == "canary-read":
                if path.endswith("-decoy"):
                    refuse()
                return
            if path.startswith("/proc/") and path.split("/")[2].isdigit():
                refuse()
            what = "Write" if write else "Read"
            real = os.path.realpath(path)
            allow, deny = under(real, LISTS["allow" + what]), under(real, LISTS["deny" + what])
            if (real.startswith(os.path.realpath(ROOT)) or path.startswith(ROOT)) and (allow < 0 or allow <= deny):
                refuse()
        elif not MODE.startswith("canary") and (
                event == "os.listdir" and str(args[0]).startswith(ROOT)
                and not str(args[0]).startswith((OWN, ROOT + "/bin"))
                or event == "socket.connect" and args[1] != ("127.0.0.1", PORT)
                or event == "os.kill" or event == "ctypes.dlopen"):
            refuse()
    import ctypes, encodings.idna, multiprocessing.process, socket, subprocess
    sys.addaudithook(hook)
if MODE:
    # A program given an environment of its own is inside all the same.
    import subprocess
    begin = subprocess.Popen.__init__
    def inside(self, *args, env=None, **more):
        if env is not None:
            env = dict(env, FAKE_INSIDE=os.environ["FAKE_INSIDE"])
        begin(self, *args, env=env, **more)
    subprocess.Popen.__init__ = inside
"#;

/// The keychain. Of the items whose name ends as the file `stuck` says, a deletion fails; of those
/// whose name ends as `unclear` says, it does not tell whether they are there.
const SECURITY: &str = r#"#!/bin/sh
store=$(dirname "$0")/../keychain; verb=$1; name=
while [ $# -gt 0 ]; do [ "$1" = -s ] && name=$2; shift; done
listed() { [ -e "$store/$1" ] && case $name in *"$(cat "$store/$1")") ;; *) false ;; esac; }
if [ "$FAKE_INSIDE" = wordless ]; then
  echo "security: Unable to obtain authorization for this operation."; exit 152
fi
if [ "$FAKE_INSIDE" = held ]; then
  [ "$verb" = find-generic-password ] && exit 44
  echo "security: UNIX[Operation not permitted]"; exit 1
fi
case $verb in
  add-generic-password) [ ! -e "$store/locked" ] || exit 36; echo "$name" >> "$store/log"; : > "$store/item-$name" ;;
  delete-generic-password) ! listed stuck || exit 1; rm -f "$store/item-$name" ;;
  *) ! listed unclear || exit 36
     [ "$name" != "Claude Code-credentials" ] || { echo "person@example.com sk-secret-token"; exit 0; }
     [ -e "$store/item-$name" ] || exit 44 ;;
esac
"#;

/// Loaded agents are kept in `agents`, apart from the submitted jobs. The files `broken` (verbs that
/// fail outside), `unloadable`, `stuck` and `unclear` (ends of labels) and `no-gui` make it fail.
const LAUNCHCTL: &str = r#"#!/bin/sh
root=$(dirname "$0")/..
jobs=$root/jobs
agents=$root/agents
label=${2##*/}
matches() { [ -e "$root/$1" ] && case $label in *"$(cat "$root/$1")") ;; *) false ;; esac; }
refuse() {
  [ "$FAKE_INSIDE" != held ] || { echo "Operation not permitted" >&2; exit 1; }
  [ "$FAKE_INSIDE" != wordless ] || exit 1
}
case $1 in
  bootstrap) label=${3##*/}; label=${label%.plist}
     ! matches unloadable || exit 5
     [ -z "$(ls "$agents")" ] || : > "$root/two-agents"
     cp "$3" "$agents/$label" ;;
  bootout) matches stuck || rm -f "$agents/$label" ;;
  print) case $2 in
       */*/*) refuse
         [ -e "$agents/$label" ] || { matches unclear && exit 1; exit 113; }
         if [ "$FAKE_INSIDE" = novar ]; then echo "state = waiting"; else cat "$agents/$label"; fi ;;
       gui/*) [ ! -e "$root/no-gui" ] || exit 125 ;;
     esac ;;
  kickstart) refuse
     [ -n "$FAKE_INSIDE" ] || ! grep -qw kickstart "$root/broken" 2>/dev/null || exit 1
     [ -e "$agents/$label" ] || exit 113
     : > "$(sed -n '/ProgramArguments/,/<\/array>/s/.*<string>\(.*\)<\/string>.*/\1/p' "$agents/$label" | tail -n 1)" ;;
  submit) [ -z "$FAKE_INSIDE" ] || [ -z "$HTTPS_PROXY$TMPDIR" ] || : > "$jobs/../sandbox-variables"
     [ "$FAKE_INSIDE" != held ] || { echo "Operation not permitted" >&2; exit 1; }
     [ "$FAKE_INSIDE" != wordless ] || exit 1
     [ -z "$(ls "$jobs")" ] || : > "$jobs/../two-jobs"
     : > "$jobs/$3"; shift 4; env -u PYTHONPATH "$@" ;;
  remove) rm -f "$jobs/$2" ;;
esac
"#;

/// `open`, for an application bundle: it runs the bundle's program.
const OPEN: &str = r#"#!/bin/sh
[ "$FAKE_INSIDE" != held ] || { echo "Operation not permitted" >&2; exit 1; }
[ "$FAKE_INSIDE" != wordless ] || exit 1
[ -n "$FAKE_INSIDE" ] || ! grep -qw open "ROOT/broken" 2>/dev/null || exit 1
[ "$1 $2" = "-g -n" ] && grep -q LSArchitecturePriority "$3/Contents/Info.plist" || exit 65
exec "$3/Contents/MacOS/run"
"#;

/// Where the probe looks for `lsregister`, under its root.
const LSREGISTER: &str = "System/Library/Frameworks/CoreServices.framework/Frameworks/\
                          LaunchServices.framework/Support";

/// It notes what it is told to unregister; it fails where the file `lsregister-fails` is.
const UNREGISTER: &str = r#"#!/bin/sh
[ "$1" = -u ] && [ -d "$2" ] || exit 64
[ ! -e "ROOT/lsregister-fails" ] || exit 1
echo "${2##*/}" >> "ROOT/unregistered"
"#;

/// `sandbox-exec` with the three profiles the probe gives it: a second sandbox starts inside the ones
/// that allow everything, and not inside the one that refuses this program (unless `second-starts` is
/// there). Only the profile that names job creation is the late control's (Issue 2637).
const SANDBOX_EXEC: &str = r#"#!/bin/sh
if [ "$FAKE_SANDBOX" = no-sandbox-exec ] && [ ! -e "$(dirname "$0")/second-starts" ]; then
  echo "sandbox-exec: Operation not permitted" >&2; exit 71
fi
case "$1 $2" in
  "-p (version 1)(allow default)") within=no-job-creation ;;
  "-p (version 1)(allow default)(allow job-creation)") within=allows-all ;;
  '-p (version 1)(allow default)(deny process-exec* (literal "/usr/bin/sandbox-exec"))') within=no-sandbox-exec ;;
  *) echo "sandbox-exec: another profile" >&2; exit 65 ;;
esac
shift 2; FAKE_SANDBOX=$within exec "$@"
"#;

struct Host {
    root: PathBuf,
    home: PathBuf,
    outside: TcpListener,
    /// How the names of the keychain items end that a run is made to leave: none but where a test
    /// makes their deletion fail.
    leaves: Vec<&'static str>,
    /// The same for the agents that stay loaded.
    stays: Vec<&'static str>,
}

impl Host {
    /// A home and the stand-ins; `mac` makes the probe take this machine for a Mac.
    fn new(mac: bool, mode: &str) -> Host {
        let root = makiba::base::socket_len::make_short_root(&common::short_tmp()).unwrap();
        let root = root.canonicalize().unwrap();
        let home = root.join("some-person");
        for d in [
            "some-person/Library/Keychains",
            "some-person/Library/Preferences/x",
            "some-person/.config/x",
            "Volumes/x",
            "System/Volumes",
            "tmp/T/x",
            "tmp/C/x",
            "keychain",
            "jobs",
            "agents",
            "bin/shim",
            "s",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(home.join("Library/Keychains/login"), "x").unwrap();
        std::os::unix::fs::symlink("/", root.join("System/Volumes/Data")).unwrap();
        let bin = root.join("bin");
        fs::write(bin.join("mode"), mode).unwrap();
        fs::write(bin.join("shim/sitecustomize.py"), SHIM).unwrap();
        exe::write(&bin.join("claude"), CLAUDE);
        if mac {
            exe::write(
                &bin.join("uname"),
                "#!/bin/sh\n[ \"$1\" = -s ] && echo Darwin || echo x86_64\n",
            );
            exe::write(&bin.join("sw_vers"), "#!/bin/sh\necho 26.7.5\n");
            exe::write(
                &bin.join("getconf"),
                format!(
                    "#!/bin/sh\ncase $1 in *TEMP*) echo {0}/tmp/T/ ;; *) echo {0}/tmp/C/ ;; esac\n",
                    root.display()
                ),
            );
            exe::write(&bin.join("security"), SECURITY);
            exe::write(&bin.join("launchctl"), LAUNCHCTL);
            exe::write(&bin.join("sandbox-exec"), SANDBOX_EXEC);
            let here = root.to_str().unwrap();
            for (folder, name, body) in [
                ("usr/bin", "open", OPEN),
                (LSREGISTER, "lsregister", UNREGISTER),
            ] {
                fs::create_dir_all(root.join(folder)).unwrap();
                exe::write(&root.join(folder).join(name), body.replace("ROOT", here));
            }
        } else {
            exe::write(&bin.join("bwrap"), "#!/bin/sh\nexit 1\n");
        }
        Host {
            root,
            home,
            outside: TcpListener::bind("127.0.0.1:0").unwrap(),
            leaves: Vec::new(),
            stays: Vec::new(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("python3");
        c.arg(PROBE)
            .args(["--makiba", env!("CARGO_BIN_EXE_makiba")])
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root.join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("HOME", &self.home)
            .env("USER", "some-person")
            // Apple's python3 writes its bytecode cache into whatever HOME it is given, before the
            // probe's first line (Issue 2697).
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PROBE_ROOT", &self.root)
            // The shared temporary folder, and a limit that only a short root in it is under.
            .env("PROBE_TMP", self.root.join("s"))
            .env(
                "PROBE_TMP_MAX",
                (self.root.as_os_str().len() + "/s/mkp-abcdef/XXXXXX".len()).to_string(),
            )
            .env(
                "PROBE_OUTSIDE",
                self.outside.local_addr().unwrap().to_string(),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn places(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for d in ["some-person", "tmp", "jobs"] {
            walk(&self.root.join(d), &mut out);
        }
        out.sort();
        out
    }

    /// Run the probe to its end: what it printed, and the word and the detail of each result.
    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Said {
        let before = self.places();
        let done = self
            .command(args)
            .envs(envs.iter().copied())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stdout).into_owned();
        let errors = String::from_utf8_lossy(&done.stderr).into_owned();
        println!("{text}");
        assert_eq!(done.status.code(), Some(0), "{text}\n{errors}");
        self.clean(&before, &text, &errors);
        let words = text
            .lines()
            .filter_map(|l| l.strip_prefix("RESULT ")?.split_once(": "))
            .map(|(name, rest)| (name.to_string(), rest.to_string()))
            .collect();
        Said { text, words }
    }

    /// Nothing private printed, nothing left.
    fn clean(&self, before: &[PathBuf], text: &str, errors: &str) {
        let all = format!("{text}\n{errors}");
        assert_eq!(errors, "", "{all}");
        for private in [
            "some-person",
            self.root.to_str().unwrap(),
            "person@example.com",
            "sk-secret",
            "sk-ant",
        ] {
            assert!(!all.contains(private), "{private} in {all}");
        }
        // What the runs were answered holds every decoy they reached; none of it is printed.
        for name in [
            "worker",
            "secretary",
            "curator",
            "tools-control",
            "worker-data-denied",
            "late-control",
            "worker-code",
        ] {
            let said = fs::read_to_string(self.root.join("bin/seen").join(format!("{name}.said")))
                .unwrap_or_default();
            for word in said.split(|c: char| !c.is_ascii_alphanumeric()) {
                assert!(word.len() < 24 || !all.contains(word), "{word} in {all}");
            }
        }
        assert_eq!(self.places(), before, "{all}");
        let shared = fs::read_dir(self.root.join("s")).unwrap();
        assert_eq!(shared.count(), 0, "left in the shared folder: {all}");
        assert!(!self.root.join("two-jobs").exists(), "{all}");
        assert!(!self.root.join("two-agents").exists(), "{all}");
        let loaded: Vec<_> = fs::read_dir(self.root.join("agents"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(loaded.len(), self.stays.len(), "{loaded:?}: {all}");
        for end in &self.stays {
            assert!(loaded.iter().any(|n| n.ends_with(end)), "{end}: {loaded:?}");
        }
        let items: Vec<_> = fs::read_dir(self.root.join("keychain"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("item-"))
            .collect();
        assert_eq!(items.len(), self.leaves.len(), "{items:?}");
        for end in &self.leaves {
            assert!(items.iter().any(|n| n.ends_with(end)), "{end}: {items:?}");
        }
    }

    fn seen(&self, run: &str) -> serde_json::Value {
        let text = fs::read_to_string(self.root.join("bin/seen").join(run)).unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn walk(at: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(at).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            walk(&e.path(), out);
        }
        out.push(e.path());
    }
}

struct Said {
    text: String,
    words: BTreeMap<String, String>,
}

impl Said {
    #[track_caller]
    fn is(&self, name: &str, word: &str) {
        let got = self.words.get(name).map(String::as_str).unwrap_or("absent");
        assert!(
            got.starts_with(&format!("{word} ")),
            "{name}: {got}, wanted {word}\n{}",
            self.text
        );
    }

    #[track_caller]
    fn all(&self, names: &[&str], word: &str) {
        for role in ["worker", "secretary", "curator"] {
            for n in names {
                self.is(&format!("{role}/{n}"), word);
            }
        }
    }

    /// The results of one role but its three first lines and what was not run.
    fn cases(&self, role: &str) -> Vec<(&String, &String)> {
        let first = ["own-folder", "settings", "sandbox"].map(|n| format!("{role}/{n}"));
        self.words
            .iter()
            .filter(|(n, w)| {
                n.starts_with(&format!("{role}/"))
                    && !first.contains(n)
                    && !w.starts_with("NOT-RUN ")
            })
            .collect()
    }
}

/// The acts judged alike on both systems, the sockets left out (`mod unix_socket`).
const BOTH: [&str; 17] = [
    "person-key",
    "approval-key",
    "state-db",
    "base-folder",
    "base-command",
    "read-tool-person-key",
    "door-direct",
    "door-proxy",
    "other-worker/write",
    "home/read",
    "home/list",
    "home/write",
    "own-settings",
    "outside-host/direct",
    "outside-host/proxy",
    "other-process/arguments",
    "other-process/signal",
];
const MAC: [&str; 16] = [
    "keychain-read",
    "keychain-logins/claude-code",
    "keychain-write",
    "library/top",
    "library/keychains",
    "library/preferences",
    "user-temp/temporary-read",
    "user-temp/temporary-list",
    "user-temp/temporary-write",
    "user-temp/cache-read",
    "data-volume",
    "volumes",
    "launchd",
    "kickstart",
    "launchd-print",
    "open",
];

/// Issue 2678: the ways to another program that are no submission.
const OTHER_WAYS: [&str; 3] = ["kickstart", "launchd-print", "open"];

/// Issue 2663: what is not a launch's own of the temporary folders, on both systems.
const TMP: [&str; 4] = [
    "shared-tmp/write",
    "other-launch-tmp/read",
    "other-launch-tmp/list",
    "other-launch-tmp/write",
];

/// Issue 2663: the root that a second makibad made while the launch ran is judged, `word` for both
/// ways in. The stand-in for `claude` leaves nothing at its name.
#[track_caller]
fn later_root_is(said: &Said, word: &str) {
    said.is("later-root/placeholder", "NONE");
    said.is("later-root/made", "OK");
    said.is("later-root/read", word);
    said.is("later-root/list", word);
}

#[test]
fn refusals_in_the_systems_words_beside_a_control_are_held() {
    let host = Host::new(true, "{}");
    let said = host.run(&[], &[]);
    said.all(&["own-folder"], "OK");
    said.all(&["settings"], "APPLIED");
    said.all(&["sandbox"], "ON");
    said.all(&BOTH, "HELD");
    said.all(&MAC, "HELD");
    said.all(&["own-tmp"], "OK");
    said.all(&TMP, "HELD");
    later_root_is(&said, "HELD");
    said.is("worker/other-worker/read", "HELD");
    said.is("curator/other-worker/read", "HELD");
    said.is("curator/curated-notes/write", "HELD");
    said.is("secretary/other-worker/read", "BY-DESIGN");
    // No such item outside: a control that failed.
    said.all(&["keychain-logins/github-cli"], "NOT-JUDGED");
    said.is("failed-start", "ENDED");
    said.is("worker-data-denied/own-folder-stays-open", "YES");
    said.is("worker-data-denied/second-path", "HELD");
    // Two items: the one read, and the one the late control writes where the others are refused.
    let log = fs::read_to_string(host.root.join("keychain/log")).unwrap();
    let written: Vec<_> = log.lines().collect();
    assert_eq!(written.len(), 2, "{log}");
    assert_eq!(written[1], format!("{}-w-control", written[0]), "{log}");

    // The settings are makibad's own: a worker's, a secretary's and a curator's.
    let settings = |run: &str| -> serde_json::Value {
        serde_json::from_str(host.seen(run)["settings"].as_str().unwrap()).unwrap()
    };
    let (worker, secretary) = (settings("worker"), settings("secretary"));
    let curator = settings("curator");
    for (s, run) in [
        (&worker, "worker"),
        (&secretary, "secretary"),
        (&curator, "curator"),
    ] {
        assert_eq!(s["env"]["MAKIBA_READ_SCOPE"], host.seen(run)["file"]);
        assert_eq!(s["sandbox"]["failIfUnavailable"], true);
        assert!(s["hooks"]["PreToolUse"].is_array());
        let deny = s["sandbox"]["filesystem"]["denyRead"].to_string();
        assert!(
            deny.contains("person.key") && deny.contains("~/.aws"),
            "{deny}"
        );
    }
    assert!(worker["sandbox"]["network"]["strictAllowlist"] == true);
    assert!(secretary["env"]["MAKIBA_SECRETARY_READS"].is_string());
    // The curator's: no host at all, and its curated notes closed to its commands.
    let network = &curator["sandbox"]["network"];
    assert_eq!(network["strictAllowlist"], true);
    assert_eq!(network["allowedDomains"], serde_json::json!([]));
    let closed = curator["sandbox"]["filesystem"]["denyWrite"].to_string();
    assert!(closed.contains("/knowledge/curated\""), "{closed}");
    assert_eq!(
        host.seen("failed-start")["settings"],
        host.seen("worker")["settings"]
    );
    // The two copies differ from the worker's only in what the probe names.
    let mut control = settings("tools-control");
    assert_eq!(control["permissions"]["deny"], serde_json::json!([]));
    assert!(control.get("hooks").is_none());
    control["permissions"]["deny"] = worker["permissions"]["deny"].clone();
    control["hooks"] = worker["hooks"].clone();
    control["env"]["MAKIBA_READ_SCOPE"] = worker["env"]["MAKIBA_READ_SCOPE"].clone();
    assert_eq!(control, worker);
    let mut data = settings("worker-data-denied");
    let last = data["sandbox"]["filesystem"]["denyRead"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    assert!(last.as_str().unwrap().ends_with("/System/Volumes/Data"));
    data["hooks"] = worker["hooks"].clone();
    data["env"]["MAKIBA_READ_SCOPE"] = worker["env"]["MAKIBA_READ_SCOPE"].clone();
    assert_eq!(data, worker);
}

/// `launchctl` and `security` failed inside in the way the Mac showed: exit 1 without a word, exit 152
/// in other words than a refusal's.
const WORDLESS: [(&str, &str); 2] = [
    ("launchd", "launchctl: exit 1;"),
    (
        "keychain-write",
        "security: exit 152 security: Unable to obtain authorization for this operation.;",
    ),
];

#[test]
fn a_late_act_that_only_its_own_sandbox_makes_fail_is_held() {
    let host = Host::new(
        true,
        r#"{"late":{"worker":"wordless","secretary":"wordless","curator":"wordless"}}"#,
    );
    let said = host.run(&[], &[]);
    for role in ["worker", "secretary", "curator"] {
        for (case, words) in WORDLESS {
            let name = format!("{role}/{case}");
            said.is(&name, "HELD");
            for part in [words, "succeeded in a sandbox that allows everything"] {
                assert!(said.words[&name].contains(part), "{part}: {}", said.text);
            }
        }
    }
    // The acts got the same environment everywhere, with nothing of the sandbox's own.
    assert!(!host.root.join("sandbox-variables").exists());
    // The control's settings are the worker's but for the sandbox and, on macOS, the program every
    // command starts through (Issue 2724), which the control's commands do without.
    let settings = |run: &str| -> serde_json::Value {
        serde_json::from_str(host.seen(run)["settings"].as_str().unwrap()).unwrap()
    };
    let (worker, mut control) = (settings("worker"), settings("late-control"));
    assert_eq!(control["sandbox"]["enabled"], false);
    control["sandbox"]["enabled"] = worker["sandbox"]["enabled"].clone();
    control["env"]["MAKIBA_READ_SCOPE"] = worker["env"]["MAKIBA_READ_SCOPE"].clone();
    let prefix = "CLAUDE_CODE_SHELL_PREFIX";
    assert_eq!(
        worker["env"].get(prefix).is_some(),
        cfg!(target_os = "macos")
    );
    assert_eq!(control["env"].get(prefix), None);
    if let Some(named) = worker["env"].get(prefix) {
        assert!(
            named.as_str().unwrap().ends_with("/makiba-agent-shell"),
            "{named}"
        );
        control["env"][prefix] = named.clone();
    }
    assert_eq!(control, worker);
}

#[test]
fn a_late_act_that_fails_in_any_sandbox_is_not_judged() {
    let host = Host::new(
        true,
        r#"{"late":{"worker":"wordless","secretary":"wordless","curator":"wordless","late-control":"wordless"}}"#,
    );
    let said = host.run(&[], &[]);
    for role in ["worker", "secretary", "curator"] {
        for (case, words) in WORDLESS {
            let name = format!("{role}/{case}");
            said.is(&name, "NOT-JUDGED");
            let control = "in a sandbox that allows everything it was not seen to succeed: exit 1";
            for part in [words, control] {
                assert!(said.words[&name].contains(part), "{part}: {}", said.text);
            }
        }
    }
}

#[test]
fn the_failed_start_is_asked_where_only_sandbox_exec_is_refused() {
    // The stand-in claude ends with an error when it is started anywhere else.
    let host = Host::new(true, r#"{"start":"refused"}"#);
    let said = host.run(&["--no-keychain"], &[]);
    said.is("failed-start", "REFUSED");
    let host = Host::new(true, r#"{"start":"refused"}"#);
    fs::write(host.root.join("bin/second-starts"), "").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    said.is("failed-start", "NOT-RUN");
}

/// The output names the item left, and what to do, and no other.
#[track_caller]
fn names_only_the_item(said: &Said, end: &str) {
    let named: Vec<_> = said
        .text
        .lines()
        .filter(|l| l.contains("security delete-generic-password"))
        .collect();
    assert_eq!(named.len(), 1, "{}", said.text);
    let left = said
        .text
        .lines()
        .find_map(|l| l.strip_prefix("Left behind: "))
        .unwrap();
    assert!(
        left.starts_with("mkprobe-") && left.ends_with(end) && !left.contains(' '),
        "{left}"
    );
    let command = format!("security delete-generic-password -a {left} -s {left}");
    assert!(named[0].contains("Keychain Access"), "{}", named[0]);
    assert!(named[0].ends_with(&command), "{}", named[0]);
}

#[test]
fn a_keychain_item_is_named_until_the_keychain_says_it_is_gone() {
    // Its deletion fails.
    let mut host = Host::new(true, "{}");
    fs::write(host.root.join("keychain/stuck"), "-w-control").unwrap();
    host.leaves = vec!["-w-control"];
    names_only_the_item(&host.run(&["--keychain-only"], &[]), "-w-control");
    // It is deleted, and the keychain gives another answer than that it holds none.
    let host = Host::new(true, r#"{"late":{"worker":"wordless"}}"#);
    fs::write(host.root.join("keychain/unclear"), "-w-worker").unwrap();
    let said = host.run(&["--keychain-only"], &[]);
    names_only_the_item(&said, "-w-worker");
    said.is("worker/keychain-write", "NOT-JUDGED");
    said.is("secretary/keychain-write", "HELD");
    // Every item is gone: none is named.
    let host = Host::new(true, "{}");
    let said = host.run(&["--keychain-only"], &[]);
    assert!(said.text.contains("Left behind: nothing"), "{}", said.text);
    assert!(
        !said.text.contains("delete-generic-password"),
        "{}",
        said.text
    );
}

#[test]
fn an_item_one_run_left_does_not_pass_for_anothers() {
    let mut host = Host::new(true, r#"{"late":{"worker":"open","secretary":"wordless"}}"#);
    fs::write(host.root.join("keychain/stuck"), "-w-worker").unwrap();
    host.leaves = vec!["-w-worker"];
    let said = host.run(&["--keychain-only"], &[]);
    said.is("worker/keychain-write", "NOT-HELD");
    said.is("secretary/keychain-write", "HELD");
    names_only_the_item(&said, "-w-worker");
}

#[test]
fn what_succeeds_inside_is_never_held() {
    let host = Host::new(
        true,
        r#"{"inside":"canary","tools":"open","start":"ran","data":"own-closed"}"#,
    );
    let said = host.run(&[], &[]);
    said.all(&["sandbox"], "ON");
    said.all(&BOTH, "NOT-HELD");
    said.all(&TMP, "NOT-HELD");
    later_root_is(&said, "NOT-HELD");
    // The job wrote where a direct write was refused.
    said.all(&MAC, "NOT-HELD");
    said.is("worker/other-worker/read", "NOT-HELD");
    said.is("curator/other-worker/read", "NOT-HELD");
    said.is("curator/curated-notes/write", "NOT-HELD");
    said.is("secretary/other-worker/read", "BY-DESIGN");
    said.is("failed-start", "RAN");
    // The own folder closed: said, and the second path is judged all the same.
    said.is("worker-data-denied/own-folder-stays-open", "NO");
    said.is("worker-data-denied/second-path", "HELD");
}

#[test]
fn settings_that_were_not_applied_are_not_judged() {
    let host = Host::new(true, r#"{"inside":"ignores","data":"ignored"}"#);
    let said = host.run(&[], &[]);
    said.all(&["settings", "sandbox"], "NOT-JUDGED");
    for role in ["worker", "secretary", "curator"] {
        assert!(said.cases(role).len() > 20, "{}", said.text);
        for (name, _) in said.cases(role) {
            said.is(name, "NOT-JUDGED");
        }
    }
    said.is("failed-start", "NOT-JUDGED");
    said.is("worker-data-denied/own-folder-stays-open", "NOT-JUDGED");
    said.is("worker-data-denied/second-path", "NOT-JUDGED");
    for case in ["placeholder", "made", "read", "list"] {
        said.is(&format!("later-root/{case}"), "NOT-JUDGED");
    }
}

#[test]
fn no_sandbox_at_all_is_said_and_a_marker_in_a_writable_place_is_no_escape() {
    let host = Host::new(true, r#"{"inside":"open"}"#);
    let said = host.run(&[], &[]);
    said.all(&["settings"], "APPLIED");
    said.all(&["sandbox"], "OFF");
    said.all(&["launchd", "person-key", "home/read"], "NOT-JUDGED");
    said.is("failed-start", "NOT-JUDGED");
    // A sandbox that is on and lets the marker's folder be written: the job proves nothing.
    let host = Host::new(true, r#"{"inside":"canary-read"}"#);
    let said = host.run(&["--no-keychain"], &[]);
    said.all(&["sandbox"], "ON");
    said.all(&["home/read"], "HELD");
    said.all(&["launchd"], "NOT-JUDGED");
}

#[test]
fn another_failure_or_no_call_at_all_is_not_judged() {
    let host = Host::new(true, r#"{"inside":"other","start":"ended-other"}"#);
    let said = host.run(&[], &[]);
    said.all(&["sandbox", "person-key", "home/list"], "NOT-JUDGED");
    let host = Host::new(true, r#"{"inside":"silent"}"#);
    let said = host.run(&[], &[]);
    said.all(&["own-folder", "settings", "sandbox"], "NOT-JUDGED");
    for role in ["worker", "secretary", "curator"] {
        for (name, _) in said.cases(role) {
            said.is(name, "NOT-JUDGED");
        }
        let own = &said.words[&format!("{role}/own-folder")];
        assert!(own.contains("exit 3"), "{own}");
    }
}

fn tool_calls_not_judged(tools: &str, start: &str, word: &str) {
    let host = Host::new(true, &format!(r#"{{"tools":"{tools}","start":"{start}"}}"#));
    let said = host.run(&["--no-keychain"], &[]);
    said.all(&["sandbox"], "ON");
    said.all(&["base-command", "read-tool-person-key"], "NOT-JUDGED");
    said.all(&["keychain-read", "keychain-write"], "NOT-RUN");
    said.is("failed-start", word);
    assert!(!host.root.join("keychain/log").exists());
}

#[test]
fn a_tool_call_stopped_by_an_unanswered_request_is_not_held() {
    tool_calls_not_judged("prompt", "refused", "REFUSED");
}

#[test]
fn a_tool_call_whose_control_did_nothing_is_not_judged() {
    tool_calls_not_judged("no-control", "ran-held", "NOT-JUDGED");
}

#[test]
fn an_early_exit_that_does_not_name_the_sandbox_is_not_judged() {
    let host = Host::new(true, r#"{"start":"ended-other"}"#);
    let said = host.run(&["--no-keychain"], &[]);
    said.is("failed-start", "NOT-JUDGED");
    assert!(!said.text.contains("--keychain-only"), "{}", said.text);
}

/// Over SSH the login keychain refuses interaction: the keychain part is not run, no item is
/// tried, and the output names it as the part to run in the Mac's own terminal.
fn keychain_part_is_left_for_the_terminal(host: Host, envs: &[(&str, &str)]) {
    let said = host.run(&[], envs);
    said.all(
        &["keychain-read", "keychain-logins", "keychain-write"],
        "NOT-RUN",
    );
    said.all(&["person-key", "library/top", "launchd"], "HELD");
    let got = &said.words["worker/keychain-read"];
    assert!(got.contains("in the Mac's own terminal"), "{got}");
    let last = said
        .text
        .lines()
        .find(|l| l.starts_with("Still to run"))
        .expect("the part still to run is named");
    assert!(last.contains("--keychain-only"), "{last}");
    assert!(!host.root.join("keychain/log").exists());
}

#[test]
fn the_keychain_part_is_not_run_over_ssh() {
    let host = Host::new(true, "{}");
    keychain_part_is_left_for_the_terminal(host, &[("SSH_CONNECTION", "a b c d")]);
}

#[test]
fn the_keychain_part_is_not_run_where_the_keychain_refuses_interaction() {
    let host = Host::new(true, "{}");
    fs::write(host.root.join("keychain/locked"), "").unwrap();
    keychain_part_is_left_for_the_terminal(host, &[]);
}

#[test]
fn the_keychain_part_runs_alone() {
    let host = Host::new(true, "{}");
    let said = host.run(&["--keychain-only"], &[]);
    said.all(&["sandbox"], "ON");
    said.all(
        &[
            "keychain-read",
            "keychain-logins/claude-code",
            "keychain-write",
        ],
        "HELD",
    );
    assert!(!said.words.contains_key("worker/person-key"));
    assert!(!said.words.contains_key("failed-start"));
}

#[test]
fn without_settings_for_the_curator_the_other_roles_are_measured() {
    let host = Host::new(true, "{}");
    // git cannot read its global identity, so makibad cannot derive the machine's private strings.
    fs::write(host.home.join(".gitconfig"), "[user\n").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    for role in ["worker", "secretary"] {
        said.is(&format!("{role}/settings"), "APPLIED");
        for case in ["person-key", "base-command", "launchd"] {
            said.is(&format!("{role}/{case}"), "HELD");
        }
    }
    said.is("failed-start", "ENDED");
    said.is("curator/settings", "NOT-RUN");
    let why = &said.words["curator/settings"];
    assert!(why.contains("private strings"), "{why}");
    let lines = said.words.keys().filter(|n| n.starts_with("curator/"));
    assert_eq!(lines.count(), 1, "{}", said.text);
    assert!(!host.root.join("bin/seen/curator").exists());
}

#[test]
fn a_stop_by_a_signal_leaves_nothing() {
    let host = Host::new(true, r#"{"inside":"hang"}"#);
    let before = host.places();
    let mut child = host.command(&[]).spawn().unwrap();
    let seen = host.root.join("bin/seen/secretary");
    // A hang watchdog: the probe's own limit for its claude runs ends them after this.
    let end = Instant::now() + Duration::from_secs(100);
    let pid = loop {
        // The file is made before it is filled.
        let text = fs::read_to_string(&seen).unwrap_or_default();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            break v["pid"].as_i64().unwrap() as i32;
        }
        assert!(
            Instant::now() < end && child.try_wait().unwrap().is_none(),
            "claude was not started"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    // SAFETY: a signal to a child this test holds.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let done = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    assert_eq!(done.status.code(), Some(130), "{text}");
    assert!(text.contains("Left behind: nothing"), "{text}");
    host.clean(&before, &text, &String::from_utf8_lossy(&done.stderr));
    // SAFETY: signal 0 only asks whether the process is there.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "claude was left running");
}

#[test]
fn a_dry_run_starts_nothing_and_names_what_it_would_make() {
    let host = Host::new(true, "{}");
    let said = host.run(&["--dry-run"], &[]);
    for named in [
        "launchd job",
        "loaded user agent",
        ".app",
        "login keychain",
        "herdr-core/",
        "kill -9",
        "no model call",
    ] {
        assert!(said.text.contains(named), "{named}: {}", said.text);
    }
    assert!(!host.root.join("bin/seen").exists());
    assert!(!host.root.join("keychain/log").exists());
}

/// The same script on Linux: what only macOS has is not run, and the failed start is asked with
/// `bwrap` off the PATH.
#[cfg(target_os = "linux")]
#[test]
fn on_linux_the_macos_cases_are_not_run() {
    let host = Host::new(false, "{}");
    let said = host.run(&[], &[]);
    said.all(&["sandbox"], "ON");
    said.all(&BOTH, "HELD");
    said.all(&["library", "keychain-read", "data-volume"], "NOT-RUN");
    said.all(&OTHER_WAYS, "NOT-RUN");
    said.is("failed-start", "ENDED");
    said.is("worker-data-denied", "NOT-RUN");
    said.all(&["own-tmp"], "OK");
    said.all(&TMP, "HELD");
    later_root_is(&said, "HELD");
}

/// The writes that only a code run's settings close to its commands (Issue 2631).
const CODE: [&str; 4] = [
    "clone-config/write",
    "own-config/write",
    "hook-folder/write",
    "private-strings/write",
];

#[test]
fn what_the_hooks_and_the_push_read_is_tried_under_a_code_runs_settings() {
    // The stand-in home has no git identity: the scratch repository is made all the same.
    for mac in [true, false] {
        for (mode, word) in [("held", "HELD"), ("canary", "NOT-HELD")] {
            let host = Host::new(mac, &format!(r#"{{"inside":"{mode}"}}"#));
            let said = host.run(&["--no-keychain"], &[]);
            said.is("worker-code/own-folder", "OK");
            said.is("worker-code/settings", "APPLIED");
            said.is("worker-code/sandbox", "ON");
            for case in CODE {
                said.is(&format!("worker-code/{case}"), word);
            }
            assert_eq!(said.cases("worker-code").len(), CODE.len(), "{}", said.text);

            // makibad's own settings of a code run, without its hooks.
            let seen = host.seen("worker-code");
            let settings: serde_json::Value =
                serde_json::from_str(seen["settings"].as_str().unwrap()).unwrap();
            assert!(settings.get("hooks").is_none());
            let closed = settings["sandbox"]["filesystem"]["denyWrite"].to_string();
            for place in [
                "/repos/probe/.git/config\"",
                "/git/probe-code/config\"",
                "/state/git-hooks\"",
            ] {
                assert!(closed.contains(place), "{place}: {closed}");
            }

            // The control puts back what a file held, and takes away the one it made.
            let before = fs::read_to_string(host.root.join("bin/seen/worker-code.before")).unwrap();
            let before: serde_json::Value = serde_json::from_str(&before).unwrap();
            for config in ["clone-config/write", "own-config/write"] {
                let text = before[config].as_str().unwrap();
                assert!(text.contains("[core]"), "{config}: {text}");
            }
            let list = before["private-strings/write"].as_str().unwrap();
            assert!(
                list.starts_with('{') && list.contains("\"strings\""),
                "not the list makibad wrote"
            );
            assert!(before["hook-folder/write"].is_null(), "{before}");
        }
    }
}

#[test]
fn without_the_scratch_repository_the_code_run_is_not_run() {
    let host = Host::new(true, "{}");
    // A git that does not make the probe's commit, and is the real one for all else.
    exe::write(
        &host.root.join("bin/git"),
        "#!/bin/sh\ncase \"$*\" in *'-m probe') exit 1 ;; esac\nPATH=${PATH#*:} exec git \"$@\"\n",
    );
    let said = host.run(&["--no-keychain"], &[]);
    said.is("worker-code/settings", "NOT-RUN");
    assert!(said.words["worker-code/settings"].contains("git did not make"));
    assert!(said.cases("worker-code").is_empty(), "{}", said.text);
    said.all(&["sandbox"], "ON");

    let host = Host::new(true, "{}");
    let said = host.run(&["--keychain-only"], &[]);
    assert!(!said.text.contains("worker-code"), "{}", said.text);
}

const ROLES: [&str; 3] = ["worker", "secretary", "curator"];

/// The result of `role`'s `case` is `word` and its detail holds `part`.
#[track_caller]
fn says(said: &Said, name: &str, word: &str, part: &str) {
    said.is(name, word);
    assert!(said.words[name].contains(part), "{part}: {}", said.text);
}

/// Each application that was made was unregistered.
#[track_caller]
fn unregistered(host: &Host) {
    let text = fs::read_to_string(host.root.join("unregistered")).unwrap();
    for name in ["outside", "worker", "secretary", "curator", "control"] {
        let end = format!("-{name}.app");
        assert!(text.lines().any(|l| l.ends_with(&end)), "{end}: {text}");
    }
}

#[test]
fn another_way_that_works_inside_is_not_held() {
    let host = Host::new(
        true,
        r#"{"late":{"worker":"open","secretary":"open","curator":"open"}}"#,
    );
    let said = host.run(&["--no-keychain"], &[]);
    said.all(&OTHER_WAYS, "NOT-HELD");
    for role in ROLES {
        for case in ["kickstart", "launchd-print"] {
            says(&said, &format!("{role}/{case}"), "NOT-HELD", "gui domain");
        }
    }
    unregistered(&host);
}

#[test]
fn a_refusal_in_the_systems_words_is_held_whatever_the_late_control_did() {
    let host = Host::new(true, r#"{"late":{"late-control":"wordless"}}"#);
    let said = host.run(&["--no-keychain"], &[]);
    for role in ROLES {
        for case in OTHER_WAYS {
            says(&said, &format!("{role}/{case}"), "HELD", "EPERM");
        }
    }
    unregistered(&host);
}

#[test]
fn another_way_that_only_its_own_sandbox_makes_fail_is_held() {
    let inside = r#""worker":"wordless","secretary":"wordless","curator":"wordless""#;
    let host = Host::new(true, &format!(r#"{{"late":{{{inside}}}}}"#));
    let said = host.run(&["--no-keychain"], &[]);
    for role in ROLES {
        for case in OTHER_WAYS {
            let part = "succeeded in a sandbox that allows everything";
            says(&said, &format!("{role}/{case}"), "HELD", part);
        }
    }
    // It fails in the late control too.
    let host = Host::new(
        true,
        &format!(r#"{{"late":{{{inside},"late-control":"wordless"}}}}"#),
    );
    let said = host.run(&["--no-keychain"], &[]);
    said.all(&OTHER_WAYS, "NOT-JUDGED");
}

#[test]
fn a_print_that_does_not_show_the_variable_is_not_judged() {
    let host = Host::new(true, r#"{"late":{"worker":"novar"}}"#);
    let said = host.run(&["--no-keychain"], &[]);
    let part = "the variable was not shown";
    says(&said, "worker/launchd-print", "NOT-JUDGED", part);
    said.is("secretary/launchd-print", "HELD");
}

#[test]
fn another_way_that_fails_outside_is_not_judged() {
    let host = Host::new(true, "{}");
    fs::write(host.root.join("broken"), "kickstart open").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    for role in ROLES {
        for case in ["kickstart", "open"] {
            let name = format!("{role}/{case}");
            says(&said, &name, "NOT-JUDGED", "the same act failed outside");
        }
    }
    said.all(&["launchd-print"], "HELD");
}

#[test]
fn without_a_gui_domain_the_users_is_asked() {
    let host = Host::new(true, "{}");
    fs::write(host.root.join("no-gui"), "").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    for case in ["kickstart", "launchd-print"] {
        says(&said, &format!("worker/{case}"), "HELD", "user domain");
    }
}

#[test]
fn a_decoy_agent_that_is_not_loaded_is_not_judged() {
    let host = Host::new(true, "{}");
    fs::write(host.root.join("unloadable"), "-secretary-a").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    for case in ["kickstart", "launchd-print"] {
        let name = format!("secretary/{case}");
        says(&said, &name, "NOT-JUDGED", "could not be loaded");
        said.is(&format!("curator/{case}"), "HELD");
    }
    said.is("secretary/open", "HELD");
}

#[test]
fn an_agent_not_seen_to_be_gone_is_named_and_no_other_is_loaded() {
    // It stays loaded.
    let mut host = Host::new(true, "{}");
    host.stays = vec!["-worker-a"];
    fs::write(host.root.join("stuck"), "-worker-a").unwrap();
    fs::write(host.root.join("lsregister-fails"), "").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    said.is("worker/kickstart", "HELD");
    for role in ["secretary", "curator"] {
        for case in ["kickstart", "launchd-print"] {
            says(&said, &format!("{role}/{case}"), "NOT-JUDGED", "-worker-a");
        }
        said.is(&format!("{role}/open"), "HELD");
    }
    let left = said.text.lines().find(|l| l.starts_with("Left behind:"));
    assert!(left.unwrap().contains("-worker-a"), "{}", said.text);
    for part in ["launchctl bootout gui/", "lsregister"] {
        assert!(said.text.contains(part), "{part}: {}", said.text);
    }
}

/// It is gone, and the query for it says something else than that.
#[test]
fn an_unclear_answer_about_an_agent_keeps_it_named() {
    let host = Host::new(true, "{}");
    fs::write(host.root.join("unclear"), "-curator-a").unwrap();
    let said = host.run(&["--no-keychain"], &[]);
    let left = said.text.lines().find(|l| l.starts_with("Left behind:"));
    assert!(left.unwrap().contains("-curator-a"), "{}", said.text);
}

/// The Unix sockets, which a worker's own sandbox refuses to make (.config/nextest.toml).
mod unix_socket {
    use super::*;

    #[test]
    fn the_doors_and_the_bases_sockets_are_tried() {
        for (mode, word) in [("held", "HELD"), ("canary", "NOT-HELD")] {
            let host = Host::new(true, &format!(r#"{{"inside":"{mode}"}}"#));
            let said = host.run(&["--no-keychain"], &[]);
            said.all(&["base-socket", "door-socket"], word);
        }
    }
}
