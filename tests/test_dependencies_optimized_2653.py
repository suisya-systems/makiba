"""The tests run on optimized dependencies, with every check of a dev build left on (Issue 2653).

`[profile.dev.package."*"]` of Cargo.toml builds the dependencies (SQLite, the regex engine, JSON,
SHA-256), and only them, at opt-level 1; the test profile inherits it. The tests then need about
38 % less CPU time than at opt-level 0 (39 test programs drawn at random, at 89ef4929). Debug
assertions and overflow checks stay on in the dependencies and in makiba, so a test checks what it
checked before.
"""

import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROFILES = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8")).get("profile", {})
# What a dev build has on by default and a test may rely on.
CHECKS = ("debug-assertions", "overflow-checks")


def settings(profile):
    """The settings of `profile` for makiba, for the build scripts, and of each package override."""
    own = PROFILES.get(profile, {})
    return [own, own.get("build-override", {}), *own.get("package", {}).values()]


def test_the_tests_dependencies_are_optimized():
    assert PROFILES.get("dev", {}).get("package", {}).get("*", {}).get("opt-level") == 1
    # A package setting of the test profile would win over the inherited one.
    assert "package" not in PROFILES.get("test", {})


def test_makiba_itself_is_built_as_before():
    for profile in ("dev", "test"):
        own = PROFILES.get(profile, {})
        assert "opt-level" not in own, profile
        assert "makiba" not in own.get("package", {}), profile


def test_no_check_of_a_dev_build_is_turned_off():
    for profile in ("dev", "test"):
        for group in settings(profile):
            for check in CHECKS:
                assert group.get(check, True) is True, (profile, check)
