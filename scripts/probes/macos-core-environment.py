#!/usr/bin/env python3
"""How a base core that launchd started shows its environment, and what `makiba up` makes of it
(Issue 2737).

A person runs it on a Mac, over SSH or in Terminal, and hands back the text it prints:

  python3 macos-core-environment.py --unmended ~/.local/bin/makiba [--mended <path of the built makiba>]

It needs the base's `hc` and python3 (3.9). Everything it starts gets an environment made here from
nothing: no SSH_* variable (so the base takes its launchd way, also over SSH), and a home, a runtime,
a configuration and a state folder of its own under one new folder of /tmp, with a session name of its
own. It checks each of these before each start and stops when one is not its own. It never names the
session `makiba`, and reads none of its folders or keys. `gh` and `claude` are stand-ins made here, and
`up` runs with --no-secretary: no agent starts, no sign-in is used, GitHub is not reached. It prints
names of variables and verdicts, never a value.

  part 1, the base alone
    reader       SHOWN: `ps` shows the environment of a core started directly. Otherwise a HIDDEN
                 below proves nothing
    way          LAUNCHD: the core's parent is 1 and its command names the launchd job. DIRECT or OTHER:
                 the case of the Issue was not made, and the run proves nothing
    own          HIDDEN: the core's process does not show what it was given (the Issue). SHOWN
    holders      how many at the first start, before any terminal
    exec         what a program run by `machine.exec` has: CARRIED, LACKS, NO-ANSWER
    holder       what the process of the current holder shows: CARRIED, LACKS, NONE; child: whether
                 its parent is the core
    terminal     what a program in a new terminal has: CARRIED, LACKS, NO-ANSWER
    bare-exec    the same `machine.exec` on a launchd core that was given nothing of it. LACKS is wanted:
                 CARRIED would mean that the question cannot tell the two apart
  part 2, `makiba up --no-secretary` as a whole, for each makiba given
    first        no core runs before it. STARTED, REFUSED (the environment), OTHER
    again        the same `up` once more, after a makiba down that leaves the base
    held         a launchd core without makiba's environment that holds a terminal. REFUSED is wanted
    empty        the same with no terminal. REPLACED (stopped once, then started) is wanted

The last line says what the run decides. Exit 0: every wanted line was seen; 1: one was not; 2: the run
proves nothing.
"""
import argparse
import base64
import json
import os
import platform
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

MARK = "MAKIBA_PROBE_MARK"
REFUSED = "does not carry the environment `makiba up` gives the core"
STOPPED = "held no terminal when read; `up` stopped it"
UNCHECKED = "was not checked"
WAIT = 20

seen = {}


def say(name, verdict, detail=""):
    seen[name] = verdict
    print(f"RESULT {name}: {verdict}{'  ' + detail if detail else ''}", flush=True)


class Stop(Exception):
    """The run cannot go on: nothing more is started."""


class Place:
    """One throwaway session: its folders under `root`, its environment, its cores."""

    def __init__(self, root, name, hc):
        self.root, self.hc = root, hc
        self.dir = os.path.join(root, name)
        self.session = f"mkce{os.getpid()}{name}"
        self.home, self.run = os.path.join(self.dir, "home"), os.path.join(self.dir, "run")
        self.config, self.state = os.path.join(self.dir, "config"), os.path.join(self.dir, "state")
        self.bin = os.path.join(self.dir, "bin")
        for d in (self.home, self.run, self.config, self.state, self.bin):
            os.makedirs(d, mode=0o700)
        os.makedirs(os.path.join(self.config, "herdr-core"))
        with open(os.path.join(self.config, "herdr-core", "config.toml"), "w") as f:
            f.write("notes = false\n")
        self.socket = os.path.join(self.run, "herdr-core", self.session + ".sock")
        self.pids = set()

    def env(self, **more):
        """An environment from nothing: no SSH_*, CLAUDE*, HC_* or MAKIBA_* of the caller."""
        env = {k: os.environ[k] for k in ("USER", "LOGNAME", "LANG", "TMPDIR") if k in os.environ}
        env.update(
            PATH=self.bin + os.pathsep + os.environ.get("PATH", "/usr/bin:/bin"),
            SHELL="/bin/sh", TERM="xterm-256color", HOME=self.home, XDG_RUNTIME_DIR=self.run,
            XDG_CONFIG_HOME=self.config, XDG_STATE_HOME=self.state,
        )
        env.update(more)
        return env

    def check(self, env, session):
        """Before every start: all of it is this run's own, or nothing is started."""
        for name in ("HOME", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_STATE_HOME"):
            path = os.path.realpath(env.get(name) or "/")
            if not path.startswith(self.dir + os.sep) or not os.path.isdir(path):
                raise Stop(f"{name} is not a folder of this run")
        if session != self.session or not re.fullmatch(r"mkce[0-9]+[a-z0-9]+", session):
            raise Stop("the session is not this run's own")
        for name in env:
            if name.startswith(("SSH_", "CLAUDE")) and name != "SSH_CONNECTION":
                raise Stop(f"{name} is set")
        if env.get("SSH_CONNECTION", "local") != "local" or env.get("HC_SOCKET"):
            raise Stop("SSH_CONNECTION or HC_SOCKET is not this run's own")

    def start(self, **more):
        env = self.env(HC_SESSION=self.session, **more)
        self.check(env, env["HC_SESSION"])
        done = subprocess.run([self.hc, "server", "start"], env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
        if done.returncode != 0:
            raise Stop(f"the base did not start (exit {done.returncode})")
        until = time.monotonic() + WAIT
        while True:
            try:
                return self.core()
            except OSError:
                if time.monotonic() >= until:
                    raise Stop("the base's socket did not answer")
                time.sleep(0.1)

    def rpc(self, method, params=None, timeout=15):
        """One request at this run's own socket; the result, or RuntimeError with the error's kind."""
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(timeout)
            s.connect(self.socket)
            s.sendall(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                                  "params": params or {}}).encode() + b"\n")
            line = s.makefile("rb").readline()
        if not line:
            raise RuntimeError("closed with no answer")
        reply = json.loads(line)
        if "error" in reply:
            data = reply["error"].get("data") or {}
            raise RuntimeError(f"error {data.get('kind') or reply['error'].get('code')}")
        return reply["result"]

    def core(self):
        pid = self.rpc("server.status")["pid"]
        self.pids.add(pid)
        return pid

    def stop(self):
        """Stop the core at this run's own socket, and wait until it is gone."""
        try:
            self.core()
            self.rpc("server.stop")
        except (OSError, RuntimeError):
            pass
        until = time.monotonic() + WAIT
        while any(alive(p) for p in self.pids) and time.monotonic() < until:
            time.sleep(0.2)
        left = [p for p in self.pids if alive(p)]
        if left:
            print(f"LEFT RUNNING: pid {' '.join(map(str, left))} of the session {self.session}")
        self.pids.clear()


def ps(pid, *what):
    done = subprocess.run(["ps", *what, "-p", str(pid)], capture_output=True, text=True, errors="replace")
    return done.stdout.strip()


def alive(pid):
    state = ps(pid, "-o", "stat=")
    return bool(state) and not state.startswith("Z")


def shows(pid, mark):
    """Whether `ps` shows the mark, with its value, in the environment of `pid`."""
    return f"{MARK}={mark}" in ps(pid, "eww", "-o", "command=").split()


def way(pid):
    parent, command = ps(pid, "-o", "ppid="), ps(pid, "-o", "command=")
    if "--hc-launchd" in command:
        return "LAUNCHD" if parent.strip() == "1" else "OTHER"
    return "DIRECT"


def by_exec(place, mark):
    """What a program that the core runs with no terminal has of the mark."""
    script = f'printf "%s." "${{{MARK}-}}"'
    try:
        r = place.rpc("machine.exec", {"argv": ["/bin/sh", "-c", script], "cwd": "/", "timeout": 5})
    except (OSError, RuntimeError, ValueError) as e:
        return "NO-ANSWER", str(e) if isinstance(e, RuntimeError) else type(e).__name__
    if r.get("code") != 0 or r.get("timed_out") or r.get("truncated"):
        return "NO-ANSWER", "the program did not end well"
    out = base64.b64decode(r["stdout"]).decode(errors="replace")
    if not out.endswith("."):
        return "NO-ANSWER", "no end mark"
    return ("CARRIED" if out[:-1] == mark else "LACKS"), ""


def in_terminal(place, mark):
    """What a program in a new terminal has of the mark: it writes that to a file of this run."""
    out = os.path.join(place.dir, "terminal.txt")
    script = f'printf "%s." "${{{MARK}-}}" > "$1.new" && mv "$1.new" "$1"; sleep 60'
    try:
        t = place.rpc("terminal.run", {"argv": ["/bin/sh", "-c", script, "sh", out], "cwd": "/",
                                       "name": "probe", "no_parent": True, "no_notify": True})
    except (OSError, RuntimeError) as e:
        return "NO-ANSWER", str(e) if isinstance(e, RuntimeError) else type(e).__name__
    until = time.monotonic() + WAIT
    while not os.path.exists(out) and time.monotonic() < until:
        time.sleep(0.1)
    if not os.path.exists(out):
        return "NO-ANSWER", "the terminal's program wrote nothing"
    with open(out) as f:
        text = f.read()
    holders = [h for h in place.rpc("server.status")["holders"] if h.get("current")]
    if holders:
        pid = holders[0]["pid"]
        core = place.core()
        child = "YES" if ps(pid, "-o", "ppid=").strip() == str(core) else "NO"
        say("holder", "CARRIED" if shows(pid, mark) else "LACKS", f"child of the core: {child}")
    else:
        say("holder", "NONE")
    for method in ("terminal.kill", "terminal.rm"):
        try:
            place.rpc(method, {"terminal": t["address"]})
        except (OSError, RuntimeError):
            pass
    return ("CARRIED" if text[:-1] == mark else "LACKS"), ""


def base_alone(root, hc):
    mark = secrets.token_hex(12)
    place = Place(root, "a", hc)
    try:
        pid = place.start(SSH_CONNECTION="local", **{MARK: mark})
        say("reader", "SHOWN" if shows(pid, mark) else "NOT-SHOWN", f"this core started {way(pid)}")
    finally:
        place.stop()
    place = Place(root, "b", hc)
    try:
        pid = place.start(**{MARK: mark})
        say("way", way(pid))
        say("own", "SHOWN" if shows(pid, mark) else "HIDDEN")
        say("holders", str(len(place.rpc("server.status")["holders"])), "at the first start")
        say("exec", *by_exec(place, mark))
        say("terminal", *in_terminal(place, mark))
    finally:
        place.stop()
    place = Place(root, "c", hc)
    try:
        pid = place.start()
        say("bare-exec", *by_exec(place, mark), )
        say("bare-way", way(pid))
    finally:
        place.stop()


def script(path, text):
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, 0o755)


def ready_for_up(place):
    script(os.path.join(place.bin, "claude"),
           '#!/bin/sh\n[ "$1" = --version ] && { echo "2.1.354 (Claude Code)"; exit 0; }\nexit 1\n')
    script(os.path.join(place.bin, "gh"),
           '#!/bin/sh\n[ "$1" = --version ] && { echo "gh version 2.90.0 (2026-01-01)"; exit 0; }\n'
           '[ "$1 $2" = "auth status" ] && exit 0\nexit 1\n')
    with open(os.path.join(place.home, ".gitconfig"), "w") as f:
        f.write("[user]\n\tname = probe\n\temail = probe@example.invalid\n")


def makiba(place, program, *args):
    env = place.env(MAKIBA_BASE_SESSION=place.session, HC_BIN=place.hc, MAKIBA_PORT="0")
    place.check(env, env["MAKIBA_BASE_SESSION"])
    try:
        done = subprocess.run([program, *args], env=env, stdin=subprocess.DEVNULL, capture_output=True,
                              text=True, errors="replace", timeout=180)
    except subprocess.TimeoutExpired:
        return None, ""
    return done.returncode, done.stdout + done.stderr


def verdict(code, text):
    stopped = f"stopped {text.count(STOPPED)} core(s) first"
    if UNCHECKED in text:
        stopped += "; it said that the environment was not checked"
    if REFUSED in text:
        return "REFUSED", stopped
    if code == 0 and "makibad: started" in text:
        return ("REPLACED" if STOPPED in text else "STARTED"), stopped
    # Why, by the kind of the error alone: its text can name folders and values.
    kind = re.search(r"^makiba: ([a-z_]+):", text, re.M)
    return "OTHER", f"exit {code}, kind {kind.group(1) if kind else 'none'}"


def up_as_a_whole(root, hc, label, program):
    letter = label[0]

    def one(name, case):
        place = Place(root, letter + name, hc)
        ready_for_up(place)
        try:
            case(place)
        finally:
            code, _ = makiba(place, program, "down", "--secretary", "--stop-base")
            if code != 0:
                print(f"makiba down of the session {place.session} ended with {code}")
            place.stop()

    def started(place):
        code, text = makiba(place, program, "up", "--no-secretary")
        say(f"{label}-first", *verdict(code, text))
        try:
            say(f"{label}-way", way(place.core()))
        except (OSError, RuntimeError):
            say(f"{label}-way", "NONE")
        if seen[f"{label}-first"] == "STARTED":
            makiba(place, program, "down")
            say(f"{label}-again", *verdict(*makiba(place, program, "up", "--no-secretary")))

    def held(place):
        pid = place.start()
        place.rpc("terminal.run", {"argv": ["/bin/sh", "-c", "sleep 300"], "cwd": "/", "name": "probe",
                                   "no_parent": True, "no_notify": True})
        say(f"{label}-held", *verdict(*makiba(place, program, "up", "--no-secretary")))
        say(f"{label}-held-kept", "YES" if alive(pid) else "NO")

    def empty(place):
        place.start()
        say(f"{label}-empty", *verdict(*makiba(place, program, "up", "--no-secretary")))

    one("f", started)
    one("h", held)
    one("e", empty)


WANTED_BASE = {"exec": "CARRIED", "terminal": "CARRIED", "bare-exec": "LACKS"}
WANTED_MENDED = {"mended-first": "STARTED", "mended-way": "LAUNCHD", "mended-again": "STARTED",
                 "mended-held": "REFUSED", "mended-held-kept": "YES", "mended-empty": "REPLACED"}


def decide(asked_mended, asked_unmended):
    """The last line and the exit code, from what was seen."""
    for name, want in (("reader", "SHOWN"), ("way", "LAUNCHD"), ("own", "HIDDEN"), ("bare-way", "LAUNCHD")):
        if seen.get(name) != want:
            return 2, f"it proves nothing: {name} is {seen.get(name, 'not reached')}, not {want}"
    wrong = [f"{n} is {seen.get(n, 'not reached')}, not {w}" for n, w in WANTED_BASE.items() if seen.get(n) != w]
    if wrong:
        return 1, "makiba cannot rest on machine.exec: " + "; ".join(wrong)
    if asked_unmended and seen.get("unmended-first") != "REFUSED":
        return 2, ("the unmended makiba did not refuse here, so a mended one that starts proves nothing: "
                   f"unmended-first is {seen.get('unmended-first', 'not reached')}")
    if not asked_mended:
        return 0, "machine.exec tells a core that carries the environment from one that does not"
    if not asked_unmended:
        return 2, "it proves nothing of the mend: --unmended was not given as the control"
    wrong = [f"{n} is {seen.get(n, 'not reached')}, not {w}" for n, w in WANTED_MENDED.items() if seen.get(n) != w]
    if wrong:
        return 1, "the mended makiba is not right yet: " + "; ".join(wrong)
    return 0, "the mended makiba starts where the unmended one refuses, and still refuses a core that lacks it"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--unmended", help="the makiba without the mend (0.8.0), the control")
    p.add_argument("--mended", help="the makiba with the mend")
    p.add_argument("--hc", default="hc", help="the base's program (default: hc on PATH)")
    args = p.parse_args()
    hc = shutil.which(args.hc)
    programs = {n: os.path.abspath(os.path.expanduser(v))
                for n, v in (("unmended", args.unmended), ("mended", args.mended)) if v}
    missing = [n for n, v in programs.items() if not os.access(v, os.X_OK)] + ([] if hc else ["hc"])
    if missing:
        print("DECIDES: nothing was started: not found: " + ", ".join(missing))
        return 2
    print(f"system: {platform.system()} {platform.mac_ver()[0]} {platform.machine()}")
    root = os.path.realpath(tempfile.mkdtemp(prefix="mkce-", dir="/tmp"))
    code, text = 2, "it stopped before its end"
    try:
        base_alone(root, os.path.abspath(hc))
        for label, program in programs.items():
            up_as_a_whole(root, os.path.abspath(hc), label, program)
        code, text = decide("mended" in programs, "unmended" in programs)
    except Stop as e:
        text = f"it proves nothing: {e}"
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as e:
        # The kind alone: the text of such an error can hold a path or an argument.
        text = f"it proves nothing: it ended early by {type(e).__name__}"
    finally:
        shutil.rmtree(root, ignore_errors=True)
        print(f"cleaned: {'no, a folder mkce-* is left in /tmp' if os.path.exists(root) else 'yes'}")
    print(f"DECIDES: {text}")
    return code


if __name__ == "__main__":
    sys.exit(main())
