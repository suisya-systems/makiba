"""The pinned nextest installs on macOS too (Issue 2539).

Stand-in `uname`, `curl` and digest programs stand for the machine and the network: a Darwin arm64
machine fetches the universal macOS archive and takes its digest with `shasum -a 256` (no
`sha256sum` on its PATH), a wrong digest installs nothing, and Linux still fetches its own archive.
Nothing here ran on a Mac; the digests are the pins in the script, not a measurement of the release.
"""

import os
import shutil
import subprocess
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "install-nextest.sh"
TOOLS = ("bash", "cut", "tar", "mktemp", "rm", "mkdir", "cp", "chmod", "mv", "cat", "sleep", "cmp", "dirname", "gzip")


def pins():
    found = dict(
        line.split("=", 1)
        for line in SCRIPT.read_text(encoding="utf-8").splitlines()
        if line.startswith(("SHA256=", "SHA256_MACOS="))
    )
    return found["SHA256"], found["SHA256_MACOS"]


FAKE_CURL = """#!/bin/sh
out=
url=
while [ $# -gt 0 ]; do
  if [ "$1" = -o ]; then out=$2; shift; else url=$1; fi
  shift
done
echo "$url" >> "$STUB_DIR/urls"
cp "$STUB_DIR/archive" "$out"
"""

# Reports $REPORT for the archive, whatever the way it was asked for.
FAKE_DIGEST = """#!/bin/sh
echo "$REPORT  $*" >> "$STUB_DIR/digest-calls"
for last; do :; done
echo "$REPORT  $last"
"""


def run_installer(tmp_path, uname_s, uname_m, digest_tool, report):
    stub = tmp_path / "stub"
    stub.mkdir()
    exe = tmp_path / "cargo-nextest"
    exe.write_text('#!/bin/sh\necho "cargo-nextest 0.9.152"\n', encoding="utf-8")
    exe.chmod(0o755)
    with tarfile.open(stub / "archive", "w:gz") as tar:
        tar.add(exe, arcname="cargo-nextest")
    for tool in TOOLS:
        (stub / tool).symlink_to(shutil.which(tool))
    uname = stub / "uname"
    uname.write_text(
        f'#!/bin/sh\nif [ "$1" = -s ]; then echo {uname_s}; else echo {uname_m}; fi\n', encoding="utf-8"
    )
    for name, body in (("curl", FAKE_CURL), (digest_tool, FAKE_DIGEST)):
        (stub / name).write_text(body, encoding="utf-8")
    for name in ("uname", "curl", digest_tool):
        (stub / name).chmod(0o755)
    env = dict(
        os.environ, PATH=str(stub), STUB_DIR=str(stub), REPORT=report, NEXTEST_RETRY_DELAY="0"
    )
    prefix = tmp_path / "prefix"
    proc = subprocess.run(
        [str(stub / "bash"), str(SCRIPT), str(prefix)], env=env, capture_output=True, text=True
    )
    urls = (stub / "urls").read_text().split() if (stub / "urls").exists() else []
    return proc, urls, prefix / "bin" / "cargo-nextest", stub


def test_a_darwin_arm64_machine_fetches_the_macos_archive_and_uses_shasum(tmp_path):
    _, mac = pins()
    proc, urls, installed, stub = run_installer(tmp_path, "Darwin", "arm64", "shasum", mac)
    assert proc.returncode == 0, proc.stderr
    assert len(urls) == 1 and urls[0].endswith("/cargo-nextest-0.9.152-universal-apple-darwin.tar.gz")
    assert "-a 256" in (stub / "digest-calls").read_text()
    assert installed.is_file()


def test_a_wrong_digest_on_macos_installs_nothing(tmp_path):
    proc, urls, installed, _ = run_installer(tmp_path, "Darwin", "arm64", "shasum", "0" * 64)
    assert proc.returncode == 1
    assert "nothing installed" in proc.stderr
    assert not installed.exists()


def test_linux_still_fetches_its_own_archive(tmp_path):
    linux, _ = pins()
    proc, urls, installed, _ = run_installer(tmp_path, "Linux", "x86_64", "sha256sum", linux)
    assert proc.returncode == 0, proc.stderr
    assert urls[0].endswith("/cargo-nextest-0.9.152-x86_64-unknown-linux-gnu.tar.gz")
    assert installed.is_file()


def test_another_machine_is_refused_before_any_fetch(tmp_path):
    proc, urls, installed, _ = run_installer(tmp_path, "Linux", "aarch64", "sha256sum", "0" * 64)
    assert proc.returncode == 1
    assert urls == []
    assert not installed.exists()
