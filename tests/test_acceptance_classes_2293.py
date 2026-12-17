"""Acceptance test for Issue 2293, the checker side.

scripts/acceptance-check.sh --classify classes every path of the one table
tests/fixtures/test_classes.tsv as the table says, by the checker's limited contract: for a row under
tests/ or a setup row its class is the table's; for every other row it prints plain, since the
checker classes nothing outside tests/ but test setup by name. Its run and native columns are the
table's for every row. tests/test_classes_2293.rs holds the merge gate to the same table."""

import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "acceptance-check.sh"
TABLE = ROOT / "tests" / "fixtures" / "test_classes.tsv"
HEADER = ["path", "class", "test", "run", "native"]


def rows() -> list[list[str]]:
    """The table's rows, with every check of its form."""
    lines = [
        l for l in TABLE.read_text().splitlines() if l.strip() and not l.startswith("#")
    ]
    assert lines and lines[0].split("\t") == HEADER, lines[:1]
    out, seen = [], set()
    for line in lines[1:]:
        cols = line.split("\t")
        assert len(cols) == 5, f"five columns: {line!r}"
        path, cls, test, run, native = cols
        assert cls in ("test", "helper", "setup", "plain"), line
        assert test in ("yes", "no") and native in ("yes", "no"), line
        assert run in ("cargo", "pytest", "no"), line
        assert path not in seen, f"{path} twice"
        seen.add(path)
        out.append(cols)
    assert len(out) >= 30, f"the table holds {len(out)} rows"
    return out


def test_the_checker_classes_every_row_of_the_table_as_it_says(tmp_path):
    table = rows()
    stdin = b"".join(r[0].encode() + b"\0" for r in table)
    # Run outside any repository: the mode reads no git.
    proc = subprocess.run(
        ["bash", str(SCRIPT), "--classify"],
        input=stdin,
        cwd=tmp_path,
        env={**os.environ, "GIT_CEILING_DIRECTORIES": str(tmp_path)},
        capture_output=True,
        check=False,
    )
    assert proc.returncode == 0, (proc.returncode, proc.stderr.decode(errors="replace"))
    got = [l.split("\t") for l in proc.stdout.decode().splitlines()]
    assert [g[0] for g in got] == [r[0] for r in table], "one line per path, in order"
    wrong = []
    for (path, cls, _test, run, native), g in zip(table, got):
        assert len(g) == 4, g
        want_cls = cls if path.startswith("tests/") or cls == "setup" else "plain"
        for what, want, have in (
            ("class", want_cls, g[1]),
            ("run", run, g[2]),
            ("native", native, g[3]),
        ):
            if want != have:
                wrong.append(f"{path}: {what}: table {want}, checker {have}")
    assert not wrong, "rows the checker classes otherwise:\n" + "\n".join(wrong)
