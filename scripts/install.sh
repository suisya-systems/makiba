#!/bin/sh
# Installs makiba: one binary, from the manifest of a release.
#   sh install.sh [--version X.Y.Z] [--prefix DIR] [--with-base]
# Default: the latest release, into $HOME/.local/bin/makiba. Needs sh, curl or wget, tar, uname, mktemp
# and sha256sum or shasum; no Rust, Python or jq. MAKIBA_RELEASES_URL replaces the releases URL
# (https://github.com/suisya-systems/makiba/releases); under it the manifest is latest/download/manifest.json
# or download/vX.Y.Z/manifest.json.
# Nothing is placed unless the archive's sha256 equals the manifest's and the binary in it prints the
# manifest's version. --with-base also installs, into the same DIR, the herdr-core release that this makiba
# pins, with the installer the checked binary carries (scripts/install-base.sh; it needs bash, curl and
# python3): no version is given, and neither program is placed when a check of either fails. Exit codes:
#   0 installed          2 usage                   3 this host (OS, CPU or a missing tool)
#   4 a fetch failed     5 the manifest is unusable  6 the archive's sha256 differs from the manifest's
#   7 the archive is unusable (no makiba, it does not run, or it prints another version)
#   8 DIR/bin cannot be written
#   9 --with-base: this makiba carries no base installer, or that installer failed; makiba is not installed
#   10 --with-base: both installed, but HC_BIN or PATH finds another herdr-core or hc first
set -eu
RELEASES=${MAKIBA_RELEASES_URL:-https://github.com/suisya-systems/makiba/releases}
work=
tmp=
cleanup() { [ -z "$work" ] || rm -rf "$work"; [ -z "$tmp" ] || rm -f "$tmp"; }
trap cleanup EXIT
trap 'exit 130' INT TERM
die() { code=$1; shift; echo "install.sh: $*; nothing installed" >&2; exit "$code"; }

want=
prefix=
base=no
while [ $# -gt 0 ]; do
  case $1 in
    --version) [ $# -ge 2 ] || die 2 "--version needs a value"; want=$2; shift 2 ;;
    --prefix) [ $# -ge 2 ] || die 2 "--prefix needs a value"; prefix=$2; shift 2 ;;
    --with-base) base=yes; shift ;;
    *) die 2 "unknown argument $1 (usage: install.sh [--version X.Y.Z] [--prefix DIR] [--with-base])" ;;
  esac
done
if [ -n "$want" ]; then
  printf '%s\n' "$want" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || die 2 "$want is not a version (X.Y.Z)"
fi
if [ -z "$prefix" ]; then
  [ -n "${HOME:-}" ] || die 2 "no --prefix and no HOME"
  prefix=$HOME/.local
fi

if command -v curl >/dev/null 2>&1; then dl=curl
elif command -v wget >/dev/null 2>&1; then dl=wget
else die 3 "neither curl nor wget is installed"; fi
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
else die 3 "neither sha256sum nor shasum is installed"; fi
command -v tar >/dev/null 2>&1 || die 3 "tar is not installed"
fetch() { # url dest
  if [ "$dl" = curl ]; then curl -fsSL -o "$2" "$1"; else wget -q -O "$2" "$1"; fi
}

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=linux-x86_64 ;;
  Linux-aarch64 | Linux-arm64) target=linux-aarch64 ;;
  Darwin-arm64 | Darwin-aarch64) target=macos-aarch64 ;;
  Darwin-x86_64) target=macos-x86_64 ;;
  *) die 3 "no release for $(uname -s) $(uname -m)" ;;
esac

work=$(mktemp -d "${TMPDIR:-/tmp}/makiba-install.XXXXXX") || die 3 "cannot make a temporary folder"
if [ -n "$want" ]; then murl=$RELEASES/download/v$want/manifest.json; else murl=$RELEASES/latest/download/manifest.json; fi
fetch "$murl" "$work/manifest.json" || die 4 "cannot fetch $murl"

flat=$(tr -d '\r\n' < "$work/manifest.json")
mver=$(printf '%s' "$flat" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
printf '%s\n' "$mver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || die 5 "$murl has no usable version"
[ -z "$want" ] || [ "$mver" = "$want" ] || die 5 "$murl is for $mver, not $want"
obj=$(printf '%s' "$flat" | sed -n 's/.*"'"$target"'"[[:space:]]*:[[:space:]]*{\([^}]*\)}.*/\1/p')
[ -n "$obj" ] || die 5 "the manifest of $mver has no entry for $target"
url=$(printf '%s' "$obj" | sed -n 's/.*"url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
exp=$(printf '%s' "$obj" | sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | tr 'A-F' 'a-f')
[ -n "$url" ] || die 5 "the manifest entry for $target has no url"
[ "${url##*/}" = "makiba-$mver-$target.tar.gz" ] \
  || die 5 "the manifest entry for $target names $url, not makiba-$mver-$target.tar.gz"
printf '%s\n' "$exp" | grep -Eq '^[0-9a-f]{64}$' || die 5 "the manifest entry for $target has no sha256 of 64 hex digits"

fetch "$url" "$work/archive" || die 4 "cannot fetch $url"
got=$(sha "$work/archive")
[ "$got" = "$exp" ] || die 6 "sha256 of $url is $got, the manifest says $exp"

mkdir "$work/x"
tar -xzf "$work/archive" -C "$work/x" makiba 2>/dev/null || die 7 "$url holds no makiba"
[ -f "$work/x/makiba" ] && [ ! -L "$work/x/makiba" ] || die 7 "$url holds no regular file makiba"
chmod 755 "$work/x/makiba"
out=$("$work/x/makiba" --version 2>/dev/null) || die 7 "the makiba in $url does not run on this host"
[ "$out" = "makiba $mver" ] || die 7 "the makiba in $url prints '$out', the manifest says $mver"

if [ "$base" = yes ]; then
  "$work/x/makiba" base installer > "$work/install-base.sh" 2>/dev/null \
    && [ "$(head -n 1 "$work/install-base.sh")" = '#!/usr/bin/env bash' ] \
    || die 9 "makiba $mver does not carry the base's installer, so --with-base cannot be used with it"
fi

bindir=$prefix/bin
mkdir -p "$bindir" 2>/dev/null || die 8 "cannot create $bindir"
[ ! -d "$bindir/makiba" ] || die 8 "$bindir/makiba is a directory"
replaced=no
[ ! -e "$bindir/makiba" ] || replaced=yes
tmp=$(mktemp "$bindir/.makiba.XXXXXX" 2>/dev/null) || die 8 "cannot write in $bindir"
cp "$work/x/makiba" "$tmp" && chmod 755 "$tmp" || die 8 "cannot place $bindir/makiba"
# The base goes first: its installer places nothing unless its own checks pass, and after it only
# makiba's rename is left. Its exit 3 is "installed, but another one is found first".
other=no
if [ "$base" = yes ]; then
  got=0
  bash "$work/install-base.sh" "$prefix" || got=$?
  case $got in
    0) ;;
    3) other=yes ;;
    *) echo "install.sh: the base's installer failed; makiba was not installed" >&2; exit 9 ;;
  esac
fi
mv -f "$tmp" "$bindir/makiba" || {
  [ "$base" = yes ] || die 8 "cannot place $bindir/makiba"
  echo "install.sh: cannot place $bindir/makiba; the base is installed, makiba is not" >&2
  exit 8
}
tmp=

echo "$out"
echo "install.sh: makiba $mver ($target) installed at $bindir/makiba"
[ "$replaced" = no ] || echo "install.sh: an installed makiba was replaced; a running one keeps the old file until 'makiba down' and 'makiba up'"
case ":$PATH:" in *":$bindir:"*) ;; *) echo "install.sh: $bindir is not in PATH" ;; esac
[ "$other" = no ] || { echo "install.sh: makiba and the base are installed, but another herdr-core or hc comes first, as said above" >&2; exit 10; }
# The last line names the next command, as it runs when typed: by its full path unless PATH finds this
# file first. printf, since some shells' echo reads a backslash in the path.
if [ "$(command -v makiba 2>/dev/null)" = "$bindir/makiba" ]; then
  run=makiba
else
  case $bindir in /*) run=$bindir/makiba ;; *) run=$(CDPATH= cd -- "$bindir" && pwd)/makiba ;; esac
  case $run in *[!A-Za-z0-9_./-]*) run="'$(printf '%s' "$run" | sed "s/'/'\\\\''/g")'" ;; esac
fi
printf '%s\n' "install.sh: next, in your own login shell, run: $run up"
