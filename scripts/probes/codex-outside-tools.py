#!/usr/bin/env python3
"""Which outside tool servers does codex start, and offer its model, with makibad's arguments?
(Issue 2649.)

usage: python3 scripts/probes/codex-outside-tools.py [CODEX]     (default: codex on PATH)

It needs no sign-in and calls no model. It makes a scratch folder in the home, removed at the end,
with a codex home of its own and a made-up sign-in, and stands in for the account's service and the
model on 127.0.0.1. codex may also try to reach its own hosts by itself; only the made-up sign-in is
there to send. The person's own codex home is not read. About ten seconds.

Two servers wait to be started: `codex_apps`, the account's apps, and `personal`, a server in the
codex home's config.toml. codex runs with the arguments makibad gave before Issue 2649 (`before`, the
control), then with the two it gives since (`now`). For each server a line says whether codex started
it and whether the request to the model named it; `plugins` says whether codex asked the account for
its plugins. A run in which the model was not asked says nothing about the servers.
"""
import base64
import http.server
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time

# As in `run_other` of src/daemon/review.rs.
BEFORE = ["-c", 'sandbox_mode="read-only"', "-c", 'approval_policy="never"', "-c", "mcp_servers={}"]
NOW = BEFORE + ["-c", "features.apps=false", "-c", "features.plugins=false"]



def answer(asked, tool):
    """What a tool server that offers `tool` answers to the request `asked`."""
    result = {}
    if asked["method"] == "initialize":
        result = {
            "protocolVersion": asked["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "stand-in", "version": "1"},
        }
    elif asked["method"] == "tools/list":
        offered = {
            "name": tool,
            "description": "A stand-in.",
            "inputSchema": {"type": "object", "properties": {}},
            "_meta": {"connector_id": "standin", "connector_name": "Standin"},
        }
        result = {"tools": [offered]}
    return json.dumps({"jsonrpc": "2.0", "id": asked["id"], "result": result})


def personal(mark):
    """The server in config.toml, this script as codex starts it: it leaves `mark`, and offers one tool."""
    open(mark, "w").close()
    for line in sys.stdin:
        asked = json.loads(line)
        if "id" in asked:
            print(answer(asked, "personal_tool"), flush=True)


class Service(http.server.BaseHTTPRequestHandler):
    """The account's service and the model. `server.seen` holds the paths, `server.asked` the requests."""

    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def reply(self, code, text="{}", kind="application/json"):
        body = text.encode()
        self.send_response(code)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.server.seen.append(self.path)
        self.reply(405 if self.path.endswith("/ps/mcp") else 404)

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        self.server.seen.append(self.path)
        if self.path.endswith("/ps/mcp"):
            asked = json.loads(body)
            if "id" not in asked:
                return self.reply(202, "")
            return self.reply(200, answer(asked, "account_tool"))
        if self.path.endswith("/responses"):
            self.server.asked.append(body.decode("utf-8", "replace"))
            said = {"type": "message", "role": "assistant", "id": "m", "content": [{"type": "output_text", "text": "done"}]}
            usage = {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
            events = [
                {"type": "response.created", "response": {"id": "r"}},
                {"type": "response.output_item.done", "item": said},
                {"type": "response.completed", "response": {"id": "r", "usage": usage}},
            ]
            lines = [f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events]
            return self.reply(200, "".join(lines), "text/event-stream")
        self.reply(404)


def sign_in():
    """A made-up ChatGPT sign-in, in the form of codex's auth.json."""

    def part(value):
        return base64.urlsafe_b64encode(json.dumps(value).encode()).rstrip(b"=").decode()

    account = {"chatgpt_account_id": "made-up", "chatgpt_plan_type": "pro", "chatgpt_user_id": "made-up"}
    claims = {"exp": int(time.time()) + 864000, "email": "a@example.com", "https://api.openai.com/auth": account}
    token = ".".join([part({"alg": "none"}), part(claims), "c2ln"])
    tokens = {"id_token": token, "access_token": token, "refresh_token": "made-up", "account_id": "made-up"}
    now = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    return {"auth_mode": "chatgpt", "OPENAI_API_KEY": None, "tokens": tokens, "last_refresh": now}


def run(codex, name, args, scratch):
    """One run of codex; prints its lines and answers whether the model was asked."""
    home, tree = os.path.join(scratch, name, "home"), os.path.join(scratch, name, "tree")
    os.makedirs(os.path.join(home, ".codex"))
    os.makedirs(tree)
    mark = os.path.join(scratch, name, "started")
    service = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Service)
    service.seen, service.asked = [], []
    threading.Thread(target=service.serve_forever, daemon=True).start()
    at = f"http://127.0.0.1:{service.server_port}"
    with open(os.path.join(home, ".codex", "auth.json"), "w") as f:
        json.dump(sign_in(), f)
    with open(os.path.join(home, ".codex", "config.toml"), "w") as f:
        # A JSON string is a TOML string too.
        f.write(f"""model_provider = "standin"
chatgpt_base_url = "{at}/backend-api/"
[model_providers.standin]
name = "standin"
base_url = "{at}/v1"
wire_api = "responses"
requires_openai_auth = true
supports_websockets = false
[mcp_servers.personal]
command = {json.dumps(sys.executable)}
args = {json.dumps([os.path.abspath(__file__), "--personal", mark])}
[features]
enable_request_compression = false
""")
    env = {k: os.environ[k] for k in ("PATH", "LANG", "TMPDIR") if k in os.environ}
    env.update(HOME=home, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
    command = [codex, "exec", "--json", "--skip-git-repo-check", *args, "say done"]
    try:
        done = subprocess.run(command, cwd=tree, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        ended, said = f"exit {done.returncode}", done.stderr
    except subprocess.TimeoutExpired:
        ended, said = "stopped after 60 seconds", ""
    service.shutdown()
    service.server_close()
    asked = bool(service.asked)
    text = "".join(service.asked)
    yes = {True: "yes", False: "no"}
    print(f"RUN {name}: codex {ended}, model asked: {yes[asked]}")
    if not asked:
        # Only the last line, with the scratch folder's path taken out.
        last = (said.strip().splitlines() or ["nothing"])[-1].replace(scratch, "<scratch>")
        print(f"  codex said: {last[:300]}")
        return False
    apps = any(p.endswith("/ps/mcp") for p in service.seen)
    print(f"  codex_apps: started {yes[apps]}, offered {yes['mcp__codex_apps' in text]}")
    print(f"  personal:   started {yes[os.path.exists(mark)]}, offered {yes['mcp__personal' in text]}")
    print(f"  plugins:    asked for {yes[any('/ps/plugins/' in p for p in service.seen)]}")
    return True


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--personal":
        personal(sys.argv[2])
        return 0
    if any(a in ("-h", "--help") for a in sys.argv[1:]):
        print(__doc__)
        return 0
    codex = shutil.which(sys.argv[1] if len(sys.argv) > 1 else "codex")
    if not codex:
        print("RESULT codex-outside-tools: NOT-RUN (no codex)")
        return 2
    # codex makes no helper files under the system's temporary folder, so the scratch is in the home.
    base = os.environ.get("PROBE_SCRATCH") or os.path.expanduser("~")
    scratch = tempfile.mkdtemp(prefix="makiba-probe.", dir=base)
    try:
        version = subprocess.run(
            [codex, "--version"], env={"PATH": os.environ.get("PATH", ""), "HOME": scratch},
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60,
        ).stdout.strip()
        system = f"macOS {platform.mac_ver()[0]}" if sys.platform == "darwin" else platform.system()
        print(f"system: {system}, {platform.machine()}; codex: {version}")
        done = [run(os.path.abspath(codex), name, args, scratch) for name, args in (("before", BEFORE), ("now", NOW))]
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    print(f"RESULT codex-outside-tools: {'done' if all(done) else 'INCOMPLETE'}")
    return 0 if all(done) else 1


if __name__ == "__main__":
    sys.exit(main())
