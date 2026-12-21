#!/usr/bin/env bash
# Installs one pinned cargo-nextest release into PREFIX/bin (the real-base job: ~/.cargo/bin, #485).
#   bash scripts/install-nextest.sh PREFIX
# VERSION and SHA256 below are the pin: the release archive for x86_64-unknown-linux-gnu is fetched
# from the project's GitHub release, and nothing is installed unless its SHA-256 equals SHA256.
# To move the pin, change both lines together, from the release's own .sha256 file.
# Exit 0 installed; 1 refused or failed, nothing installed; 2 usage.
set -eu
VERSION=0.9.152
# One pin per machine: x86_64 Linux, and macOS (the universal archive serves Intel and Apple silicon;
# its digest is the one GitHub gives for that release file, not measured on a Mac here).
SHA256=d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a
SHA256_MACOS=2fadf57df4243e691f088ee3bff4f4ab9af16da0c95a1db84b5cb1685e098a76
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) TARGET=x86_64-unknown-linux-gnu ;;
  Darwin-arm64|Darwin-x86_64) TARGET=universal-apple-darwin; SHA256=$SHA256_MACOS ;;
  *)
    echo "install-nextest: the pin is for x86_64 Linux and macOS, not $(uname -s)-$(uname -m); nothing installed" >&2
    exit 1 ;;
esac

[ $# -eq 1 ] || { echo "usage: install-nextest.sh PREFIX" >&2; exit 2; }
bin=$1/bin
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
else sha() { shasum -a 256 "$1" | cut -d' ' -f1; }; fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
url="https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$VERSION/cargo-nextest-$VERSION-$TARGET.tar.gz"
# curl's own --retry skips a connection reset (exit 35), so the fetch is tried up to 4 times here
# (Issue 2238). Only the fetch is retried: the SHA-256 check below runs on whatever the last fetch left.
attempt=1
until curl -fsSL --retry 3 "$url" -o "$work/archive"; do
  [ "$attempt" -lt 4 ] || { echo "install-nextest: cannot fetch $url" >&2; exit 1; }
  attempt=$((attempt + 1))
  sleep "${NEXTEST_RETRY_DELAY:-2}"
done
got=$(sha "$work/archive")
if [ "$got" != "$SHA256" ]; then
  echo "install-nextest: SHA-256 of $url is $got, the pin says $SHA256; nothing installed" >&2
  exit 1
fi
# The archive holds cargo-nextest at its root.
mkdir "$work/x"
tar -xzf "$work/archive" -C "$work/x" cargo-nextest 2>/dev/null && [ -f "$work/x/cargo-nextest" ] && [ ! -L "$work/x/cargo-nextest" ] \
  || { echo "install-nextest: $url has no cargo-nextest executable; nothing installed" >&2; exit 1; }
mkdir -p "$bin" || { echo "install-nextest: cannot create $bin; nothing installed" >&2; exit 1; }
tmp=$(mktemp "$bin/.cargo-nextest.XXXXXX") || { echo "install-nextest: cannot write in $bin; nothing installed" >&2; exit 1; }
{ cp "$work/x/cargo-nextest" "$tmp" && chmod 755 "$tmp" && mv -f "$tmp" "$bin/cargo-nextest"; } \
  || { rm -f "$tmp"; echo "install-nextest: cannot place $bin/cargo-nextest; nothing installed" >&2; exit 1; }
echo "install-nextest: cargo-nextest $VERSION ($TARGET) installed at $bin/cargo-nextest"
"$bin/cargo-nextest" nextest --version
