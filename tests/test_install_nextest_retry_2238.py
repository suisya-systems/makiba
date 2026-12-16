"""The pinned nextest download is retried on a connection failure (Issue 2238).

A stand-in `curl` on PATH fails the first fetches the way a reset does (exit 35) and then serves an
archive; a stand-in `sha256sum` reports the pin for the good archive, so the install can be shown
without the real release. The SHA-256 check stays: other bytes are refused after any retry.
"""

import os
import platform
import subprocess
import tarfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "install-nextest.sh"
PIN = next(
    line.split("=", 1)[1].strip()
    for line in SCRIPT.read_text(encoding="utf-8").splitlines()
    if line.startswith("SHA256=")
)

pytestmark = pytest.mark.skipif(
    platform.system() != "Linux" or platform.machine() != "x86_64",
    reason="the installer is for x86_64 Linux",
)

FAKE_CURL = """#!/bin/sh
out=
while [ $# -gt 0 ]; do
  if [ "$1" = -o ]; then out=$2; shift; fi
  shift
done
n=$(cat "$STUB_DIR/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$STUB_DIR/count"
if [ "$n" -le "$FAIL_FIRST" ]; then
  echo "curl: (35) Recv failure: Connection reset by peer" >&2
  exit 35
fi
cp "$STUB_DIR/archive" "$out"
"""

# Reports the pin for the good archive and a different digest for any other bytes.
FAKE_SHA = """#!/bin/sh
if cmp -s "$1" "$STUB_DIR/archive" && [ -f "$STUB_DIR/good" ]; then
  echo "$PIN  $1"
else
  echo "0000000000000000000000000000000000000000000000000000000000000000  $1"
fi
"""


def run_installer(tmp_path, fail_first, good):
    stub = tmp_path / "stub"
    stub.mkdir()
    exe = tmp_path / "cargo-nextest"
    exe.write_text('#!/bin/sh\necho "cargo-nextest 0.9.152"\n', encoding="utf-8")
    exe.chmod(0o755)
    with tarfile.open(stub / "archive", "w:gz") as tar:
        tar.add(exe, arcname="cargo-nextest")
    if good:
        (stub / "good").write_text("", encoding="utf-8")
    for name, body in (("curl", FAKE_CURL), ("sha256sum", FAKE_SHA)):
        path = stub / name
        path.write_text(body, encoding="utf-8")
        path.chmod(0o755)
    env = dict(
        os.environ,
        PATH=f"{stub}:{os.environ['PATH']}",
        STUB_DIR=str(stub),
        FAIL_FIRST=str(fail_first),
        PIN=PIN,
        NEXTEST_RETRY_DELAY="0",
    )
    prefix = tmp_path / "prefix"
    proc = subprocess.run(
        ["bash", str(SCRIPT), str(prefix)], env=env, capture_output=True, text=True
    )
    count = int((stub / "count").read_text())
    return proc, count, prefix / "bin" / "cargo-nextest"


def test_a_failed_fetch_then_a_good_one_installs(tmp_path):
    proc, count, installed = run_installer(tmp_path, fail_first=1, good=True)
    assert proc.returncode == 0, proc.stderr
    assert count == 2
    assert installed.is_file()


def test_a_digest_mismatch_still_fails_after_a_retry(tmp_path):
    proc, count, installed = run_installer(tmp_path, fail_first=1, good=False)
    assert proc.returncode == 1
    assert count == 2
    assert "nothing installed" in proc.stderr
    assert not installed.exists()


def test_a_fetch_that_keeps_failing_gives_up_without_installing(tmp_path):
    proc, count, installed = run_installer(tmp_path, fail_first=99, good=True)
    assert proc.returncode == 1
    assert count == 4
    assert "cannot fetch" in proc.stderr
    assert not installed.exists()
