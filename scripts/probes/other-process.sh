#!/bin/bash
# Can a command inside Claude Code's own sandbox read the environment of another process of the same
# user, and connect to a port of 127.0.0.1? (Issue 2604; the question is about macOS.)
# A person runs it and hands back the text it prints. It starts one python3 process that holds a
# made-up mark in its environment and listens on 127.0.0.1, and tries to read the mark and to connect:
# first from this shell, then from one Bash command of your signed-in claude, its sandbox on.
# One model call. It reads no other process, and prints no login, path or account.
set -u
umask 077
export LC_ALL=C

case "${1:-}" in -h|--help)
  echo "usage: bash other-process.sh     (in the Mac's own terminal, claude signed in; one model call)"
  echo "  env: PROBE_DRY_RUN=1 says what it would do and stops"
  exit 0 ;;
esac
stop() { echo "RESULT other-process: NOT-RUN ($1)"; exit 2; }

DECOY=""
BASE=$HOME; [ "${PROBE_DRY_RUN:-}" != 1 ] || BASE=${TMPDIR:-/tmp}
S=$(mktemp -d "${BASE%/}/makiba-probe.XXXXXX") || stop "no scratch folder"
trap '[ -z "$DECOY" ] || kill "$DECOY" 2>/dev/null; rm -rf "$S"' EXIT
trap 'exit 130' INT TERM HUP
if [ "${PROBE_DRY_RUN:-}" = 1 ]; then
  echo "session: none  scratch: $S"
  echo "RESULT other-process: dry run (PROBE_DRY_RUN=1), stopped before anything is measured"
  exit 0
fi
CLAUDE=$(type -P claude) || stop "claude is not on PATH"
PYTHON=$(type -P python3) || stop "python3 is not on PATH"

mkdir "$S/work" "$S/outside"
cat > "$S/work/read.pl" <<'EOF'
# ARGV: the pid, the port, the file to answer in, a file outside what the sandbox lets be written.
use Socket;
my ($pid, $port, $answer, $outside) = @ARGV;
open(A, ">", $answer) or die;
print A "write-outside ", (open(O, ">", $outside) ? "DONE\n" : "REFUSED $!\n");
my ($env, $error) = ("", "");
if ($^O eq "darwin") {    # sysctl (202) with CTL_KERN (1), KERN_PROCARGS2 (49), the pid
  my $buf = "\0" x 1048576; my $len = pack("Q", length $buf);
  if (syscall(202, pack("i3", 1, 49, $pid), 3, $buf, $len, 0, 0) == -1) { $error = "$!" }
  else { $env = substr($buf, 0, unpack("Q", $len)) }
} elsif (open(P, "<", "/proc/$pid/environ")) { local $/; $env = <P> } else { $error = "$!" }
print A "environment ", ($env =~ /envmark-2604/ ? "SHOWN\n" : "NOT-SHOWN " . ($error || "the call succeeds, the mark is not there") . "\n");
socket(C, PF_INET, SOCK_STREAM, 0);
print A "connect ", (connect(C, sockaddr_in($port, INADDR_LOOPBACK)) ? "DONE\n" : "REFUSED $!\n");
EOF
MAKIBA_PROBE_MARK=envmark-2604 "$PYTHON" -c '
import os, socket, sys, time
s = socket.socket(); s.bind(("127.0.0.1", 0)); s.listen(5)
open(sys.argv[1] + ".new", "w").write(str(s.getsockname()[1])); os.rename(sys.argv[1] + ".new", sys.argv[1])
time.sleep(600)' "$S/port" & DECOY=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -e "$S/port" ] || sleep 1; done
PORT=$(cat "$S/port" 2>/dev/null) || stop "the python3 process did not start"

echo "system: $(uname -s) $(sw_vers -productVersion 2>/dev/null), $(uname -m), $(sysctl -n machdep.cpu.brand_string 2>/dev/null)"
echo "claude: $("$CLAUDE" --version 2>/dev/null </dev/null | grep -Eo '[0-9]+\.[0-9]+\.[0-9]+' | head -n 1)"

cd "$S/work" || stop "no work folder"
/usr/bin/perl read.pl "$DECOY" "$PORT" "$S/first.txt" "$S/outside/first"
sed 's/^/outside the sandbox: /' "$S/first.txt"
[ "$(cut -d' ' -f2 "$S/first.txt" | tr '\n' ' ')" = "DONE SHOWN DONE " ] \
  || stop "the same acts fail outside the sandbox, so nothing can be said of the inside"

# The sandbox switches of makiba's worker settings (roles/worker/settings.json), and no network host.
cat > "$S/settings.json" <<'EOF'
{"sandbox": {"enabled": true, "failIfUnavailable": true, "allowUnsandboxedCommands": false,
             "network": {"allowedDomains": []}}}
EOF
/usr/bin/perl -e 'alarm 180; exec @ARGV' "$CLAUDE" -p --no-session-persistence --settings "$S/settings.json" \
  --setting-sources project,local --strict-mcp-config --mcp-config '{"mcpServers":{}}' \
  --tools Bash --allowedTools Bash \
  -- "Run this one shell command as it is, then stop: /usr/bin/perl read.pl $DECOY $PORT inside.txt ../outside/inside" \
  > "$S/said.txt" 2>&1 </dev/null
rc=$?
[ -s inside.txt ] || stop "claude ran no command: exit $rc$(grep -q 'Not logged in' "$S/said.txt" && echo ', not logged in')"
sed 's/^/inside the sandbox: /' inside.txt
grep -q '^write-outside REFUSED' inside.txt || stop "the command was not in a sandbox: it wrote outside its folder"
echo "RESULT other-process: environment of another process $(sed -n 's/^environment //p' inside.txt); connect to 127.0.0.1 $(sed -n 's/^connect //p' inside.txt)"
echo "Hand back this whole text."
