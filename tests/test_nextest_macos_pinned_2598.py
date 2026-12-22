"""The cases of approval_mode_pinned_targets have enough time on macOS (Issue 2598).

A case builds a test target and runs it twice. On the macOS CI runner (macos-15) `r0::c00` passed in
239 s and in 294.8 s in two runs of the job and was ended at 300 s in another; `r4::c15` passed in
169 s and was ended at 300 s too. The settings give that binary on macOS at least twice the longest
pass seen; on Linux it keeps 300 s. The two cases are then not left out of the macOS job.

Intel was not measured. How long a case that was ended would have taken is not known.
"""

from test_nextest_slow_timeout_2584 import PROFILES, ROOT, limit_of

LONGEST_PASS_SECONDS = 294.8
BINARY = "approval_mode_pinned_targets"
CASES = ["r0::c00", "r4::c15"]


def test_the_cases_on_macos_have_room_over_the_longest_pass():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "macos") >= 2 * LONGEST_PASS_SECONDS, profile


def test_the_cases_keep_300_seconds_on_linux():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "linux") == 300, profile


def test_the_two_cases_are_not_left_out_of_the_macos_job():
    listed = (ROOT / "docs" / "macos-left-out.txt").read_text(encoding="utf-8").splitlines()
    for case in CASES:
        assert f"makiba::{BINARY} {case}" not in listed, case
