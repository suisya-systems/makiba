"""Only build_skills_path on macOS gets a longer limit (Issue 2584).

`a_second_checkout_builds_with_its_own_skills_after_the_first_is_deleted` builds makiba twice. On the
macOS runner it took 157 to 268 s in eight runs and was once ended at 300 s (the `slow-timeout` of
`.config/nextest.toml`: 60 s, five periods). On Linux it takes about 45 s. The settings give that one
binary on macOS at least twice the longest macOS run (536 s); every other test, and this one on
Linux, keeps 300 s. Nothing is retried.

The runs measured are those of a CI runner (macos-15); Intel was not measured.
"""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = tomllib.loads((ROOT / ".config" / "nextest.toml").read_text(encoding="utf-8"))
LONGEST_MACOS_SECONDS = 268
BINARY = "build_skills_path"
# The profiles that run on the macOS job (`ci`) and on Linux (`default`).
PROFILES = ["default", "ci"]


def seconds(slow_timeout):
    period = int(re.fullmatch(r"(\d+)s", slow_timeout["period"]).group(1))
    return period * slow_timeout["terminate-after"]


def limit_of(profile, binary, system):
    """The limit nextest ends a test at: the last override that matches binary and system, else the
    profile's own (the default profile's for a profile that sets none)."""
    limit = CONFIG["profile"][profile].get("slow-timeout") or CONFIG["profile"]["default"]["slow-timeout"]
    for override in CONFIG["profile"][profile].get("overrides", []):
        if "slow-timeout" not in override:
            continue
        if f"binary({binary})" not in override["filter"].replace(" ", "") and override["filter"] != "all()":
            continue
        platform = override.get("platform")
        if platform is not None:
            expression = platform if isinstance(platform, str) else platform.get("target", "")
            if f'target_os="{system}"' not in expression.replace(" ", ""):
                continue
        limit = override["slow-timeout"]
    return seconds(limit)


def test_build_skills_path_on_macos_has_room_over_the_longest_measured_run():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "macos") >= 2 * LONGEST_MACOS_SECONDS, profile


def test_build_skills_path_on_linux_and_every_other_test_keep_300_seconds():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "linux") == 300, profile
        for binary in ["door", "real_base_wire", "line_read_after_close_2554"]:
            for system in ["linux", "macos"]:
                assert limit_of(profile, binary, system) == 300, (profile, binary, system)


def test_nothing_is_retried():
    for profile in PROFILES:
        assert CONFIG["profile"][profile].get("retries", 0) == 0
        for override in CONFIG["profile"][profile].get("overrides", []):
            assert override.get("retries", 0) == 0


def test_the_test_is_not_left_out_of_the_macos_job():
    assert BINARY not in (ROOT / "docs" / "macos-left-out.txt").read_text(encoding="utf-8")
