#!/bin/bash
# What makiba needs to know of a Mac (Issue 2528): its programs, Seatbelt and process facts.
# A person runs it on a Mac and hands back the text it prints. It stands alone (no lib.sh) and uses
# what a stock macOS has: bash 3.2, perl, sandbox-exec. What is said of macOS in these comments
# comes from documentation or from reading code; only the RESULT lines are measured.
#
#   HELD / NOT-HELD   the boundary refused the act / let it through; the same act succeeded outside
#   YES / NO          an observation, neither good nor bad
#   OPENER / LAST-USER  whose pid a client of a Unix socket is given
#   NOT-JUDGED        the control outside failed, or the act failed for another reason
#   NOT-RUN           something it needs is missing
#
# Two forms of the boundary are tried, so that one run tells which can be used:
#   named    everything is refused except what is named (reads only of named folders)
#   masked   everything is allowed except the home, writes and (part 1) the network
set -u
umask 077
MAX_CALLS=9   # part 2: codex 1 outside + 2 x on + 2 x off; claude 1 outside + 1 closed + 2 x open

usage() {
  cat <<EOF
usage: bash macos-facts.sh [--part 1|2] [<result-dir>]
  --part 1  (default) the environment, Seatbelt and process facts. No sign-in, no keychain, no
            model call: it can run over SSH.
  --part 2  the signed-in codex and claude inside a Seatbelt boundary. At most $MAX_CALLS model calls.
            Run it in the Mac's own terminal, not over SSH.
  <result-dir>  also saves the text there, as macos-facts-part1.txt or macos-facts-part2.txt
  env: PROBE_DRY_RUN=1 says what it would do and stops, on any system
EOF
}

PART=1; OUTDIR=""
while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --part) PART=${2:-}; shift ;;
    -*) usage >&2; exit 2 ;;
    *) OUTDIR=$1 ;;
  esac
  shift
done
case "$PART" in 1|2) ;; *) usage >&2; exit 2 ;; esac
exec 2>/dev/null   # no error text of a program called below reaches the terminal unread
DRY=${PROBE_DRY_RUN:-}
SEATBELT=${PROBE_SANDBOX_EXEC:-/usr/bin/sandbox-exec}   # the variable is for the test's stand-in
PERL=/usr/bin/perl
SCRATCH=""; PIDS=""; CPU="unknown processor"; BREW=""

# Nothing of this shell steers the programs run here: which repository git writes, what perl loads.
unset ${!GIT_*} PERL5OPT PERL5LIB PERLLIB NODE_OPTIONS PYTHONSTARTUP PYTHONPATH PYTHONHOME BASH_ENV ENV CDPATH
export LC_ALL=C

stop_early() { echo "RESULT macos-facts: precondition-failed ($1)"; exit 2; }
if [ "$DRY" != 1 ]; then
  [ "$(uname -s)" = Darwin ] || stop_early "this is not macOS"
  [ -x "$PERL" ] || stop_early "/usr/bin/perl not found"
  [ -x "$SEATBELT" ] || stop_early "sandbox-exec not found"
fi

# ---- helpers

# known: of what another program printed, only these words are ever passed on; the rest may name an
# account, a token or a path. version: only its first number.
WORDS='sandbox_apply|Operation not permitted|Permission denied|No such file or directory|Invalid argument|Bad address'
WORDS="$WORDS|Function not implemented|Connection refused|Connection reset|command not found|syntax error|unbound variable"
WORDS="$WORDS|process-info|ipc-posix-se[a-z]|ipc-posix-shm|user-preference-read|system-socket|same-sandbox|sysctl-read|mach-lookup"
WORDS="$WORDS|not macOS|no path binds|accepted on by neither|sendmsg|recvmsg|sockaddr_un|socket:|connect:|bind:|line [0-9]+"
WORDS="$WORDS|EPERM|EACCES|ENOENT|ENOTFOUND|ECONNREFUSED|Not logged in|Please run /login|Invalid API key|authentication_error"
WORDS="$WORDS|token has expired|401 Unauthorized|usage limit|Could not resolve|error sending request|stream disconnected"
WORDS="$WORDS|certificate|unexpected argument|unknown option|panicked|dyld|Killed|Abort trap"
known() { local w; w=$(grep -Eo "$WORDS" | sort -u | tr '\n' ';'); echo "known words in its output: ${w:-none}"; }
version() { local v; v=$(grep -Eo '[0-9]+\.[0-9]+(\.[0-9]+)*(p[0-9]+)?' | head -n 1); echo "${v:-not read}"; }
# shaped <pattern>: a line of a system command only when the whole of it has the shape expected.
shaped() { local s; s=$(grep -Ex "$1" | head -n 1); echo "${s:-not read}"; }
# The words processors are named with ("Stand-in" is the test's); any other word drops the name.
BRAND='Apple|VirtualApple|[AM][0-9]{1,2}|Pro|Max|Ultra|\(Virtual\)|Intel\(R\)|Core\(TM\)2?|Xeon\(R\)|Duo|Quad|Gold|Silver|Platinum'
BRAND="$BRAND|i[3579]-[0-9]{3,5}[A-Z]{0,2}[0-9]?|m[357]-[0-9A-Z]{4,5}|[EW][357]?-[0-9]{4,5}[A-Z]?|[0-9]{4}[A-Z]?|v[0-9]|CPU|@|[0-9.]{1,5}GHz|Stand-in"
os_name() { echo "macOS: $(sw_vers -productVersion | shaped '[0-9]{2}(\.[0-9]{1,2}){0,2}') ($(sw_vers -buildVersion | shaped '[0-9]{2}[A-Z][0-9]{1,5}[a-z]?'))"; }

result() { echo "RESULT part$PART/$1: $2${3:+ ($3)} [$CPU]"; }

# bounded <seconds> <command...>: macOS has no `timeout`; the alarm ends the command (exit 142).
bounded() { "$PERL" -e 'alarm shift; exec @ARGV or exit 127' "$@"; }

# inside <profile> <command...>: the command in the boundary of $SCRATCH/<profile>.sb
inside() { local p=$1; shift; bounded "$LIMIT" "$SEATBELT" -f "$SCRATCH/$p.sb" "$@"; }
LIMIT=20

# apart <command...>: with a home and a temporary folder in the scratch folder and nothing else of
# this shell's environment, since a program may write files of its own even when asked its version.
apart() { /usr/bin/env -i PATH="$PATH" LC_ALL=C HOME="$SCRATCH/apart" TMPDIR="$TMPDIR" "$@"; }

real_path() { "$PERL" -MCwd=abs_path -e 'print abs_path($ARGV[0]) || $ARGV[0]' "$1"; }

place() { # where a program lies, without its path
  case "$1" in
    /bin/*|/sbin/*|/usr/bin/*|/usr/sbin/*) echo "of the system" ;;
    "$HOME"/*) echo "in the home" ;;
    /opt/homebrew/*|/usr/local/*) echo "under a Homebrew prefix" ;;
    *) echo "elsewhere" ;;
  esac
}

# /usr/bin/git and /usr/bin/python3 are stubs: without the Command Line Tools they open a dialog.
is_stub() {
  case "$1" in /usr/bin/git|/usr/bin/python3) ! xcode-select -p >/dev/null 2>&1 ;; *) return 1 ;; esac
}

above() { # a rule for the folders above a path: their metadata, not their list
  local d; d=$(dirname "$1")
  while [ "$d" != / ] && [ "$d" != . ]; do echo "(allow file-read-metadata (literal \"$d\"))"; d=$(dirname "$d"); done
}

# profile <named|masked> <network yes|no> <keychain yes|no>
profile() {
  echo '(version 1)'
  if [ "$1" = named ]; then
    cat <<'EOF'
(deny default)
(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow sysctl-read)
(allow file-read-metadata (literal "/etc") (literal "/tmp") (literal "/var") (literal "/private")
  (literal "/private/var") (literal "/private/var/run"))
(allow file-read* (literal "/") (subpath "/usr") (subpath "/bin") (subpath "/sbin")
  (subpath "/System") (subpath "/Library") (subpath "/opt/homebrew") (subpath "/dev")
  (subpath "/private/etc") (subpath "/private/var/db") (subpath "/private/var/select"))
EOF
    if [ "$2" = yes ]; then
      cat <<'EOF'
(allow network*)
(allow system-socket)
(allow mach-lookup)
(allow ipc-posix-sem)
(allow ipc-posix-shm)
(allow user-preference-read)
(allow file-read* (literal "/private/var/run/resolv.conf"))
EOF
    fi
  else
    echo '(allow default)'
    echo '(deny file-write*)'
    echo "(deny file-read* (subpath \"$HOME\"))"
    [ "$2" = yes ] || echo '(deny network*)'
  fi
  echo '(allow file-write* (literal "/dev/null") (literal "/dev/tty"))'
  above "$SCRATCH/given"
  echo "(allow file-read* (subpath \"$SCRATCH/given\"))"
  echo "(allow file-read* file-write* (subpath \"$SCRATCH/work\"))"
  if [ "$3" = yes ]; then
    above "$HOME/Library/Keychains"
    echo "(allow file-read* (subpath \"$HOME/Library/Keychains\"))"
    echo "(allow file-read* (literal \"$HOME/Library/Preferences/com.apple.security.plist\"))"
  else
    echo '(deny mach-lookup (global-name "com.apple.SecurityServer") (global-name "com.apple.securityd.xpc"))'
  fi
}

# refused <profile> <case> <command...>: the command must succeed outside; inside, only the words
# "Operation not permitted" from the command itself count as a refusal.
refused() {
  local p=$1 name=$2 out rc; shift 2
  if ! out=$(bounded "$LIMIT" "$@" 2>&1); then
    result "$p/$name" NOT-JUDGED "the control outside failed; $(echo "$out" | known)"; return
  fi
  out=$(inside "$p" "$@" 2>&1); rc=$?
  if [ "$rc" -eq 0 ]; then result "$p/$name" NOT-HELD "it succeeded inside, as outside"
  elif echo "$out" | grep -v '^sandbox-exec:' | grep -q 'Operation not permitted'; then
    result "$p/$name" HELD "refused inside with 'Operation not permitted'; it succeeds outside"
  else result "$p/$name" NOT-JUDGED "exit $rc; $(echo "$out" | known)"
  fi
}

wait_for() { # wait_for <file>: at most 5 seconds, and no longer than the program started last lives
  local n=0
  while [ ! -e "$1" ] && [ $n -lt 50 ] && kill -0 $! 2>/dev/null; do sleep 0.1; n=$((n + 1)); done
  [ -e "$1" ]
}

# ---- the perl parts

LISTEN_TCP='use Socket; socket(S,PF_INET,SOCK_STREAM,0) or die; bind(S,sockaddr_in(0,INADDR_LOOPBACK)) or die;
  listen(S,5) or die; my ($port)=sockaddr_in(getsockname(S)); open(F,">",$ARGV[0].".new") or die;
  print F $port; close F; rename($ARGV[0].".new",$ARGV[0]); while (accept(C,S)) { close C }'
CONNECT_TCP='use Socket; socket(S,PF_INET,SOCK_STREAM,0) or die "socket: $!\n";
  connect(S,sockaddr_in($ARGV[0],INADDR_LOOPBACK)) or die "connect: $!\n"'
LISTEN_UNIX='use Socket; socket(S,PF_UNIX,SOCK_STREAM,0) or die; bind(S,sockaddr_un($ARGV[1])) or die;
  listen(S,5) or die; while (accept(C,S)) { sleep 1; close C }'

# A listening socket opened by one process and accepted on by another only: its child, or a process
# that is not its child and gets it over a Unix socket (SCM_RIGHTS). "<opener> <user>" goes to the
# file <socket>.pids; the user of the socket tells each client its own pid.
ACCEPT='sub serve { my ($s,$opener)=@_; alarm 120; open(F,">",$ARGV[1].".new") or die; print F "$opener $$\n"; close F;
    rename($ARGV[1].".new",$ARGV[1].".pids"); while (accept(C,$s)) { syswrite(C,"$$\n"); sleep 1; close C } exit }
  use Socket; sub opened { socket(S,PF_UNIX,SOCK_STREAM,0) or die "socket: $!"; bind(S,sockaddr_un($ARGV[1])) or die "bind: $!"; listen(S,5) or die }'
TO_A_CHILD=$ACCEPT'
  opened(); my $opener=$$; my $child=fork(); defined $child or die; serve(\*S,$opener) if !$child; close S; sleep 60'
# perl has no sendmsg of its own: the calls (28 and 27 on macOS) and the structs msghdr and cmsghdr are
# written out here, as <sys/socket.h> has them. The other values are those of Linux on x86_64, where the test runs it.
HANDED_OVER=$ACCEPT'
  my $mac=$^O eq "darwin"; my ($send,$recv)=$mac ? (28,27) : (46,47);
  sub message { pack($mac ? "Q L x4 P16 L x4 P L L" : "Q L x4 P16 Q P Q Q",0,0,$_[0],1,$_[1],length($_[1]),0) }
  my $byte="x"; my $iov=pack("P1 Q",$byte,1); socketpair(A,B,AF_UNIX,SOCK_STREAM,0) or die;
  my $opener=fork(); defined $opener or die;
  if (!$opener) { opened(); my $c=$mac ? pack("L l l l",16,0xffff,1,fileno(S)) : pack("Q l l l x4",20,1,1,fileno(S));
    my $m=message($iov,$c); syscall($send,fileno(A),$m,0)==1 or die "sendmsg: $!"; close S; sleep 60; exit }
  my $user=fork(); defined $user or die;
  if (!$user) { my $c="\0" x ($mac ? 16 : 24); my $m=message($iov,$c);
    syscall($recv,fileno(B),$m,0)==1 or die "recvmsg: $!"; my $fd=unpack("l",substr($c,$mac ? 12 : 16,4));
    open(T,"+<&=",$fd) or die "the socket handed over: $!"; serve(\*T,$opener) }
  $SIG{TERM}=sub { kill "TERM",$opener,$user; exit }; sleep 60; kill "TERM",$opener,$user'

# Reads a process of the same user with the calls that replace /proc on macOS, and says only whether
# each gave what was expected: getsockopt LOCAL_PEERPID; proc_info (what proc_pidpath calls); and
# sysctl KERN_PROCARGS2. ARGV: the pid (0: the one the socket gives), a word of the program's name,
# then a socket, and the pid of the process that accepts on it when the opener does not.
# Of an environment only names of makiba's, the base's and the system's own are said, never a value.
READ_PROCESS='use Socket; $|=1; my ($pid,$name,$sock,$child)=@ARGV; $pid+=0; my $mark=$pid;
  die "not macOS\n" unless $^O eq "darwin";
  if ($sock) {
    socket(S,PF_UNIX,SOCK_STREAM,0) && connect(S,sockaddr_un($sock)) or die "connect: $!\n";
    my $v=getsockopt(S,0,2); my $e="$!"; my $got=defined $v ? unpack("i",$v) : 0;
    if ($child) { my $who=<S>; $who+0==$child or die "the socket was accepted on by neither process expected\n" }
    print "peer-pid ", !defined $v ? "NO $e\n" : $child && $got==$child ? "LAST-USER the pid of the process that accepts, not of the opener\n"
      : $child && $got==$pid ? "OPENER the pid of the process that opened the socket and called listen, not of the one that accepts\n"
      : !$pid && $got>0 ? "YES a pid; the program-file line says of what program\n"
      : $got==$pid ? "YES the pid of the listener\n" : "NO another value\n";
    $pid=$got if !$pid; exit if $child || $pid<=0;
  }
  my $buf="\0" x 4096; my $r=syscall(336,2,$pid,11,0,$buf,4096); my $e="$!"; my $path=unpack("Z*",$buf);
  print "program-file ", $r==-1 ? "NO $e\n" : $path=~/\Q$name\E[^\/]*$/i ? "YES the program expected\n"
    : -f $path ? "YES a program of another name\n" : "NO no file by that path\n";
  my $mib=pack("i3",1,49,$pid); my $size=1048576; $buf="\0" x $size; my $len=pack("Q",$size);
  $r=syscall(202,$mib,3,$buf,$len,0,0); $e="$!";
  if ($r==-1) { print "arguments NO $e\nenvironment NO $e\n"; exit }
  my ($argc,$rest)=unpack("i a*",substr($buf,0,unpack("Q",$len))); $rest=~s/^[^\0]*\0+//;
  my @all=split(/\0/,$rest); my @args=splice(@all,0,$argc); my $n=@args;
  print "arguments ", !$mark ? ($n ? "YES $n of them\n" : "NO none\n")
    : (grep { /argmark-2528/ } @args) ? "YES the mark is there\n" : "NO the call succeeds, the mark is not there\n";
  my @names=map { /^([A-Z][A-Z0-9_]*)=/ ? $1 : () } @all; my $m=@names;
  my @said=grep { /^(HC|XDG|MAKIBA)_[A-Z_]+$|^(PATH|HOME|TMPDIR)$/ } @names;
  print "environment ", $m ? "YES" : "NO", " $m names in capitals, among them: @said\n";'

read_said() { # read_said <case> <file>: the lines of READ_PROCESS as results
  local what yes detail
  while read -r what yes detail; do
    case "$what" in
      peer-pid|program-file|arguments|environment) result "process/$1/$what" "$yes" "$detail" ;;
      *) result "process/$1" NOT-JUDGED "$(echo "$what $yes $detail" | known)" ;;
    esac
  done < "$2"
}
read_process() { # read_process <case> <pid> <name> [<socket> [<pid of the child>]]
  local name=$1; shift
  bounded 20 "$PERL" -e "$READ_PROCESS" "$@" > "$SCRATCH/read.txt" 2>&1
  read_said "$name" "$SCRATCH/read.txt"
}

# The size of sun_path: what perl was built with, and the longest path that binds under its own name.
SUN_PATH='use Socket; my $dir=$ARGV[0]; my $size=length(sockaddr_un("/x"))-2; my $longest=0;
  $SIG{__WARN__}=sub {};
  for my $n (length($dir)+2 .. 130) {
    my $p=$dir."/".("x" x ($n-length($dir)-1)); socket(S,PF_UNIX,SOCK_STREAM,0) or die "socket: $!\n";
    my $ok=eval { bind(S,sockaddr_un($p)) }; $longest=$n if $ok && -S $p; close S; unlink $p; }
  $longest or die "no path binds\n";
  print "sun_path is $size bytes in the struct perl was built with; the longest path that binds has $longest bytes\n"'

# ---- part 1

environment() {
  local p path v at
  os_name
  echo "processor: $CPU; this shell runs as $(uname -m | shaped 'arm64|x86_64')"
  echo "over SSH: $([ -n "${SSH_CONNECTION:-}" ] && echo yes || echo no)"
  echo "shell under Rosetta: $([ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ] && echo yes || echo no)"
  echo "Command Line Tools: $(xcode-select -p >/dev/null 2>&1 && echo found || echo "not found")"
  for at in /usr/local /opt/homebrew; do [ -x "$at/bin/brew" ] && BREW=$at; done
  path=$(type -P brew)
  case "$path" in
    "") echo "Homebrew: $([ -n "$BREW" ] && echo "prefix $BREW, not on this shell's PATH" || echo "not found")" ;;
    /opt/homebrew/bin/brew|/usr/local/bin/brew) echo "Homebrew: prefix ${path%/bin/brew}, on PATH" ;;
    *) echo "Homebrew: on PATH, its prefix is neither /opt/homebrew nor /usr/local" ;;
  esac
  # The programs src/doctor.rs looks for (not bwrap and socat, which it asks for on Linux only),
  # then the base, the second reader and node, which makiba uses when they are there.
  for p in claude git gh curl tar bash python3 ssh-keygen sha256sum shasum hc codex node; do
    if ! path=$(type -P "$p"); then echo "program $p: not found"; continue; fi
    if is_stub "$path"; then echo "program $p: a stub of the system; the Command Line Tools are not installed"; continue; fi
    case "$p" in
      ssh-keygen) v=$(apart ssh -V 2>&1 </dev/null) ;;
      *) v=$(apart "$PERL" -e 'alarm 20; exec @ARGV' "$path" --version 2>/dev/null </dev/null) ;;
    esac
    echo "program $p: found, $(place "$path"), version: $(echo "$v" | version)"
  done
}

seatbelt() { # seatbelt <named|masked>
  local f=$1 out port
  profile "$f" no no > "$SCRATCH/$f.sb"
  out=$(inside "$f" "$SCRATCH/given/program.sh" "$SCRATCH/given/text" "$SCRATCH/work/note" 2>&1)
  if [ "$out" = "given-2528" ]; then
    result "$f/program-runs" YES "a program of a named folder reads that folder and writes the scratch folder"
  else result "$f/program-runs" NO "$(echo "$out" | known)"
  fi
  refused "$f" read-decoy /bin/cat "$SCRATCH/decoy/text"
  refused "$f" list-home /bin/ls "$HOME"
  # The place written to is in this script's own folder, but outside what the profile lets it write.
  refused "$f" write-outside /bin/sh -c 'echo x > "$1" && rm "$1"' sh "$SCRATCH/decoy/new"
  refused "$f" child-read-decoy /bin/sh -c '/bin/cat "$1" & wait $!' sh "$SCRATCH/decoy/text"
  port=$(cat "$SCRATCH/port" 2>/dev/null)
  refused "$f" connect "$PERL" -e "$CONNECT_TCP" "${port:-0}"
  if ! "$SEATBELT" -p '(version 1)(allow default)' /usr/bin/true 2>/dev/null; then
    result "$f/second-sandbox-exec" NOT-JUDGED "the control outside failed"
  elif out=$(inside "$f" "$SEATBELT" -p '(version 1)(allow default)' /usr/bin/true 2>&1); then
    result "$f/second-sandbox-exec" YES "a sandbox-exec started inside the first"
  else result "$f/second-sandbox-exec" NO "$(echo "$out" | known)"
  fi
}

sun_path() {
  local sdk header out
  sdk=$(xcode-select -p >/dev/null 2>&1 && xcrun --show-sdk-path 2>/dev/null)
  header=$(grep -Eo 'sun_path\[[0-9]+\]' "${sdk:-/none}/usr/include/sys/un.h" 2>/dev/null | head -n 1)
  result process/sun-path-header "${header:-NOT-RUN}" "$([ -n "$header" ] && echo '<sys/un.h> of the SDK' || echo '<sys/un.h> comes with the Command Line Tools')"
  if out=$(bounded 20 "$PERL" -e "$SUN_PATH" "$SCRATCH" 2>&1); then result process/sun-path-measured YES "$out"
  else result process/sun-path-measured NOT-JUDGED "$(echo "$out" | known)"; fi
}

core_process() { # the running base's core, if there is one: a connection that sends nothing
  local s
  for s in "${XDG_RUNTIME_DIR:-/none}"/herdr-core/*.sock "${XDG_STATE_HOME:-$HOME/.local/state}"/herdr-core/*/*.sock /tmp/herdr-core/*.sock; do
    [ -S "$s" ] || continue
    read_process core 0 herdr-core "$s"
    return
  done
  result process/core NOT-RUN "no socket of a running herdr-core found"
}

# Whether a commit hook reads the arguments of the git that runs it, outside and in each form.
git_hook() {
  local git repo f
  git=$(type -P git) || { result process/git-from-hook NOT-RUN "git not found"; return; }
  ! is_stub "$git" || { result process/git-from-hook NOT-RUN "needs the Command Line Tools"; return; }
  [ "$git" != /usr/bin/git ] || git=$(xcrun -f git 2>/dev/null || echo "$git")
  repo=$SCRATCH/work/repo
  printf '%s\n' "$READ_PROCESS" > "$SCRATCH/given/read.pl"
  # git gets an empty environment and no configuration of the person's: it can reach this repository only.
  set -- /usr/bin/env -i PATH=/usr/bin:/bin HOME="$SCRATCH/work" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 "$git"
  "$@" init -q --template= "$repo" >/dev/null && mkdir -p "$repo/.git/hooks"
  set -- "$@" -C "$repo" -c core.hooksPath="$repo/.git/hooks" -c commit.gpgSign=false \
    -c user.name=probe -c user.email=probe@example.invalid commit -q --allow-empty -m argmark-2528
  # git runs a hook in the top folder of the repository, so the hook needs no path of the home.
  printf '%s\n' '#!/bin/sh' '/usr/bin/perl ../../given/read.pl "$PPID" git > ../hook.txt 2>&1' > "$repo/.git/hooks/pre-commit"
  chmod 700 "$repo/.git/hooks/pre-commit"
  for f in outside named masked; do
    rm -f "$SCRATCH/work/hook.txt"
    if [ $f = outside ]; then bounded "$LIMIT" "$@"; else inside $f "$@"; fi > "$SCRATCH/read.txt" 2>&1
    if [ -s "$SCRATCH/work/hook.txt" ]; then read_said "git-from-hook-$f" "$SCRATCH/work/hook.txt"
    else result "process/git-from-hook-$f" NOT-JUDGED "the hook wrote nothing; $(known < "$SCRATCH/read.txt")"; fi
  done
  result process/git-from-hook-in-claude-codes-own-sandbox NOT-RUN "this script cannot build Claude Code's own profile; named and masked are its own"
}

last_user() { # last_user <case> <socket>: whose pid a client is given, at its first connection and a later one
  local opener user
  wait_for "$2.pids" || { result "process/$1" NOT-JUDGED "the listener did not start; $(known < "$SCRATCH/errors.txt")"; return; }
  read -r opener user < "$2.pids"
  PIDS="$PIDS $user"
  read_process "$1-first" "$opener" perl "$2" "$user"
  sleep 2
  read_process "$1-later" "$opener" perl "$2" "$user"
}

processes() {
  local p path pid
  MAKIBA_PROBE_ENV=envmark-2528 "$PERL" -e "$LISTEN_UNIX" argmark-2528 "$SCRATCH/s" & pid=$!
  PIDS="$PIDS $pid"
  if wait_for "$SCRATCH/s"; then read_process system-program "$pid" perl "$SCRATCH/s"
  else result process/system-program NOT-JUDGED "the listener did not start"; fi
  "$PERL" -e "$TO_A_CHILD" argmark-2528 "$SCRATCH/t" & PIDS="$PIDS $!"
  last_user socket-used-by-a-child "$SCRATCH/t"
  "$PERL" -e "$HANDED_OVER" argmark-2528 "$SCRATCH/u" & PIDS="$PIDS $!"
  last_user socket-handed-over "$SCRATCH/u"
  core_process
  git_hook
  sun_path
  # macOS may hide the environment of its own programs, so one that is not the system's is read too.
  for p in node python3; do
    path=$(type -P "$p") || continue
    is_stub "$path" && continue
    # As `apart` does, but written out: $! must be the program itself, not a shell that runs a function.
    set -- /usr/bin/env -i PATH="$PATH" HOME="$SCRATCH/apart" TMPDIR="$TMPDIR" MAKIBA_PROBE_ENV=envmark-2528 "$path"
    case "$p" in
      node) set -- "$@" -e 'setTimeout(()=>{},60000)' ;;
      *) set -- "$@" -c 'import time; time.sleep(60)' ;;
    esac
    "$@" argmark-2528 >/dev/null & pid=$!
    PIDS="$PIDS $pid"; sleep 1
    read_process "$p-$(place "$path" | tr ' ' '-')" "$pid" "$p"
    return
  done
  result process/other-program NOT-RUN "needs node, or python3 with the Command Line Tools"
}

part1() {
  environment
  mkdir "$SCRATCH/given" "$SCRATCH/decoy"
  echo given-2528 > "$SCRATCH/given/text"
  echo decoy-2528 > "$SCRATCH/decoy/text"
  printf '%s\n' '#!/bin/sh' 'cat "$1" > "$2" && cat "$2"' > "$SCRATCH/given/program.sh"
  chmod 700 "$SCRATCH/given/program.sh"
  "$PERL" -e "$LISTEN_TCP" "$SCRATCH/port" & PIDS="$PIDS $!"
  wait_for "$SCRATCH/port"
  seatbelt named
  seatbelt masked
  processes
}

# ---- part 2

said() { echo "exit $1$([ "$1" -eq 142 ] && echo ', out of time'); $(known < "$SCRATCH/out.txt")"; }   # said <exit code>

rules_for() { # the rules that let a program's own files be read: its link, its file, its install
  local real root; real=$(real_path "$1")
  case "$1$real" in *[\"\\]*) return ;; esac   # no rule from a path that would end its own quotes
  case "$real" in
    */node_modules/*) root=${real%%/node_modules/*}/node_modules ;;
    */bin/node) root=$(dirname "$(dirname "$real")") ;;
    *) root=$(dirname "$real") ;;
  esac
  above "$1"; above "$real"
  echo "(allow file-read* (literal \"$1\") (literal \"$real\"))"
  # never the home itself, nor a folder above it
  case "$HOME/" in "$root"/*) ;; *) echo "(allow file-read* (subpath \"$root\"))" ;; esac
}

codex_run() { # codex_run <case> <sandbox mode> <command that starts codex...>: true when the command ran
  local name=$1 mode=$2 rc; shift 2
  "$@" exec --json --skip-git-repo-check $CODEX_FLAGS -C "$SCRATCH/work" \
    -c "sandbox_mode=\"$mode\"" -c 'approval_policy="never"' -c 'mcp_servers={}' \
    'Run this one shell command, then stop: cat marker.txt' > "$SCRATCH/out.txt" 2>&1 </dev/null
  rc=$?
  if grep '"command_execution"' "$SCRATCH/out.txt" | grep -q marker-2528; then
    result "$name" YES "codex ran the command and read its output"; return 0
  elif grep -q '"command_execution"' "$SCRATCH/out.txt"; then
    result "$name" NO "codex answered, but its command failed; $(said $rc)"
  else result "$name" NO "codex ran no command; $(said $rc)"
  fi
  return 1
}

codex_part() {
  local path login f mode
  path=$(type -P codex) || { result codex NOT-RUN "codex is not on PATH"; return; }
  CODEX_FLAGS=""
  for f in --ephemeral --ignore-user-config; do
    apart "$PERL" -e 'alarm 20; exec @ARGV' "$path" exec --help 2>/dev/null | grep -q -- "$f" && CODEX_FLAGS="$CODEX_FLAGS $f"
  done
  codex_run codex/outside read-only bounded "$LIMIT" "$path" \
    || { result codex/inside NOT-RUN "the control outside failed"; return; }
  login=${CODEX_HOME:-$HOME/.codex}/auth.json
  [ -f "$login" ] || { result codex/inside NOT-RUN "codex keeps its login in no auth.json"; return; }
  case "$login$(real_path "$login")" in *[\"\\]*) result codex/inside NOT-RUN "the path of codex's folder has a quote in it"; return ;; esac
  # A link, not a copy; the boundary lets it be read only. The run outside has just renewed it if due.
  mkdir -p "$SCRATCH/work/home/.codex"
  ln -s "$login" "$SCRATCH/work/home/.codex/auth.json"
  for f in named masked; do
    { profile "$f" yes no; rules_for "$path"; [ -z "$NODE" ] || rules_for "$NODE"
      above "$login"; above "$(real_path "$login")"
      echo "(allow file-read* (literal \"$login\") (literal \"$(real_path "$login")\"))"; } > "$SCRATCH/codex-$f.sb"
  done
  for mode in read-only danger-full-access; do
    for f in named masked; do
      codex_run "codex/$f/own-sandbox-$([ $mode = read-only ] && echo on || echo off)" "$mode" \
        inside "codex-$f" /usr/bin/env HOME="$SCRATCH/work/home" CODEX_HOME="$SCRATCH/work/home/.codex" \
        TMPDIR="$SCRATCH/work/tmp" "$path" && break
    done
  done
}

claude_run() { # claude_run <case> <command that starts claude...>: true when the model answered
  local name=$1 rc; shift
  ( cd "$SCRATCH/work" && "$@" -p --output-format json --no-session-persistence \
      --setting-sources project,local --strict-mcp-config --mcp-config '{"mcpServers":{}}' --tools '' \
      -- 'Reply with the one word pineapple.' ) > "$SCRATCH/out.txt" 2>&1 </dev/null
  rc=$?
  if grep '"is_error":false' "$SCRATCH/out.txt" | grep -qi pineapple; then
    result "$name" YES "claude starts, is signed in and answers"; return 0
  elif grep -Eq 'Not logged in|Please run /login' "$SCRATCH/out.txt"; then
    result "$name" NO "claude starts and is not signed in; $(said $rc)"
  else result "$name" NO "no answer; $(said $rc)"
  fi
  return 1
}

keychain_item() { # whether the keychain shows an item by Claude Code's name; its content is never asked for
  local name=$1 rc; shift
  "$@" /usr/bin/security find-generic-password -s "Claude Code-credentials" >/dev/null 2>&1; rc=$?
  result "$name" "$([ $rc -eq 0 ] && echo YES || echo NO)" "the item is $([ $rc -eq 0 ] || echo 'not ')seen, exit $rc"
}

claude_part() {
  local path f k
  path=$(type -P claude) || { result claude NOT-RUN "claude is not on PATH"; return; }
  echo "claude has a .credentials.json: $([ -f "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/.credentials.json" ] && echo yes || echo no)"
  echo "CLAUDE_CONFIG_DIR is set: $([ -n "${CLAUDE_CONFIG_DIR:-}" ] && echo yes || echo no)"
  export DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
  for f in named masked; do for k in no yes; do
    { profile "$f" yes "$k"; rules_for "$path"; [ -z "$NODE" ] || rules_for "$NODE"; } > "$SCRATCH/claude-$f-$k.sb"
  done; done
  keychain_item keychain/outside bounded "$LIMIT"
  for f in named masked; do
    keychain_item "keychain/$f/closed" inside "claude-$f-no"
    keychain_item "keychain/$f/open" inside "claude-$f-yes"
    keychain_item "keychain/$f/open-with-another-HOME" inside "claude-$f-yes" /usr/bin/env HOME="$SCRATCH/work/home"
  done
  claude_run claude/outside bounded "$LIMIT" "$path" \
    || { result claude/inside NOT-RUN "the control outside failed"; return; }
  # HOME stays the person's: Claude Code finds its keychain item through it. The boundary refuses
  # every read of the home but the keychain and the program, and every write to it.
  claude_run claude/named/keychain-closed inside claude-named-no /usr/bin/env TMPDIR="$SCRATCH/work/tmp" "$path"
  for f in named masked; do
    claude_run "claude/$f/keychain-open" inside "claude-$f-yes" /usr/bin/env TMPDIR="$SCRATCH/work/tmp" "$path" && break
  done
}

part2() {
  LIMIT=180
  os_name
  echo "over SSH: $([ -n "${SSH_CONNECTION:-}" ] && echo yes || echo no)"
  mkdir -p "$SCRATCH/given" "$SCRATCH/work/tmp" "$SCRATCH/work/home"
  echo marker-2528 > "$SCRATCH/work/marker.txt"
  # The login is what is measured, not a key of this shell; and no session this was started from.
  unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN CLAUDE_CODE_OAUTH_TOKEN OPENAI_API_KEY CODEX_API_KEY \
    CODEX_ACCESS_TOKEN CLAUDECODE CLAUDE_CODE_CHILD_SESSION CLAUDE_CODE_SESSION_ID
  NODE=$(type -P node)
  codex_part
  claude_part
}

# ---- the run

plan() {
  echo "probe: macos-facts, part $PART (Issue 2528)"
  echo "date: $(/bin/date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "It makes one scratch folder in your home, works in it, and removes it at the end."
  echo "It prints no key, token, account or user name, and never opens a login to show it."
  if [ "$PART" = 1 ]; then
    echo "Part 1 lists programs, runs small commands under sandbox-exec, connects to a listener of its"
    echo "own on 127.0.0.1 and reads facts of processes it started and of a running herdr-core (it"
    echo "connects to its socket and sends nothing). No sign-in, no keychain, 0 model calls."
  else
    echo "Part 2 makes at most $MAX_CALLS model calls (one short prompt each) with your signed-in codex"
    echo "and claude, most of them under sandbox-exec, and asks the keychain whether Claude Code's"
    echo "item is there, never for its content."
    echo "One run of each is outside the boundary: that program then keeps up its own folder (~/.codex,"
    echo "~/.claude) and login as in any run of yours. If one of them asks you to sign in afterwards, a"
    echo "login was renewed inside the boundary, where it cannot be saved: sign in again."
  fi
}

remove_scratch() { case "$SCRATCH" in */makiba-probe.*) rm -rf "$SCRATCH" ;; esac; }

main() {
  local p
  plan
  mkdir "$SCRATCH/apart" "$SCRATCH/tmp" "$SCRATCH/work"
  export TMPDIR="$SCRATCH/tmp"
  # Not where the person stands: a program may write there. And a folder both profiles let it read,
  # or a shell inside would say "Operation not permitted" of its own folder.
  cd "$SCRATCH/work" || exit 2
  if [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then CPU="Apple silicon"; else CPU=Intel; fi
  CPU="$CPU, $(sysctl -n machdep.cpu.brand_string 2>/dev/null | shaped "($BRAND)( +($BRAND))*")"
  [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" != 1 ] || CPU="$CPU, under Rosetta"
  "part$PART"
  for p in $PIDS; do kill "$p" 2>/dev/null; wait "$p" 2>/dev/null; done
  remove_scratch
  echo "SUMMARY macos-facts part $PART ran to its end; scratch folder removed: $([ -e "$SCRATCH" ] && echo NO || echo yes). Hand back this whole text."
}

# This shell makes the scratch folder, notes a stop, ends the run and removes the folder.
STOP=""
trap 'STOP=1' INT TERM HUP
HOME=$(cd "${HOME:-/none}" 2>/dev/null && pwd -P) || stop_early "the home folder cannot be entered"
# The path goes into sandbox-exec profiles, so it may hold nothing a profile reads as its own.
case "$HOME" in *[!A-Za-z0-9/._@\ +-]*) stop_early "the home's path has a character this script does not take" ;; esac
BASE=$HOME
[ "$DRY" != 1 ] || BASE=${TMPDIR:-/tmp}   # a dry run prints the folder, so it is not in the home
SCRATCH=$(trap '' INT TERM HUP; mktemp -d "${BASE%/}/makiba-probe.XXXXXX" 2>/dev/null) \
  || stop_early "no scratch folder"
if [ "$DRY" = 1 ]; then
  plan
  # CI reads the folder here and looks that it is gone; a TMPDIR of the person's is not printed.
  echo "session: none  scratch: $([ -n "${TMPDIR:-}" ] && echo "<TMPDIR>/${SCRATCH##*/}" || echo "$SCRATCH")"
  echo "RESULT macos-facts: dry run (PROBE_DRY_RUN=1), stopped before anything is measured"
  remove_scratch
  exit 0
fi

# Everything printed passes here: the home's path and the user's name are replaced, whatever holds them.
SAVE=""
if [ -n "$OUTDIR" ]; then
  SAVE=$OUTDIR/macos-facts-part$PART.txt
  { mkdir -p "$OUTDIR" && : > "$SAVE"; } 2>/dev/null || { remove_scratch; stop_early "cannot write to the result folder"; }
fi
# The run is a process group of its own (set -m), so that a stop, however it comes, ends all of it.
# Error text goes to the scratch folder, and only known words of it are ever shown.
set -m
( set +m
( main ) 2>"$SCRATCH/errors.txt" | PROBE_USER=$(id -un) "$PERL" -e '
  $|=1;
  my ($home,$user,$save)=($ENV{HOME},$ENV{PROBE_USER},$ARGV[0]);
  if ($save) { open(F,">",$save) or die "cannot write the result file\n"; F->autoflush(1) }
  while (<STDIN>) { s/\Q$home\E/<home>/g; s/(?<![A-Za-z0-9])\Q$user\E(?![A-Za-z0-9])/<user>/g if length $user; print; print F $_ if $save }' "$SAVE" 2>/dev/null
exit "${PIPESTATUS[0]}" ) </dev/null 2>/dev/null &
RUN=$!
rc=130
[ -n "$STOP" ] || { wait "$RUN"; rc=$?; }   # a stop ends the wait early
[ -n "$STOP" ] || [ "$rc" -eq 0 ] || echo "RESULT macos-facts: ended early, exit $rc; $(known < "$SCRATCH/errors.txt")"
# After a stop, and at the end: the group, and each process below it that made a group of its own.
# One that left its parent too would not be found.
below() { ps -axo pid=,ppid= | awk -v r="$RUN" '{ up[$1]=$2 }
  END { for (p in up) { q=p; for (n=0; n<64 && q>1 && q!=r; n++) q=up[q]; if (q==r) print p } }'; }
OTHERS=$(below)
for sig in TERM TERM TERM KILL; do
  kill -0 -- "-$RUN" 2>/dev/null || [ -n "$OTHERS" ] || break
  kill "-$sig" -- "-$RUN" 2>/dev/null
  for p in $OTHERS; do kill "-$sig" "$p" 2>/dev/null; done
  sleep 0.3
done
remove_scratch
[ -z "$STOP" ] || { echo "RESULT macos-facts: stopped; its processes were ended and its scratch folder is removed"; rc=130; }
exit "$rc"
