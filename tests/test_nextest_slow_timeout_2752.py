"""The sandbox probe's test file on macOS gets the longer limit (Issue 2752).

`what_the_hooks_and_the_push_read_is_tried_under_a_code_runs_settings` runs the whole probe four
times. On the macOS CI runner it passed once after 292.8 s and was ended at the limit of 300 s in
another run; in the one run seen since the macOS job was split (Issue 2728) it took 174.5 s. On
macOS its binary gets at least twice the longest passing run; Linux keeps 300 s.
"""

from test_nextest_slow_timeout_2584 import PROFILES, limit_of

BINARY = "agent_sandbox_reach_2532"
LONGEST_PASSED_MACOS_SECONDS = 292.8


def test_the_probe_binary_on_macos_has_room_over_the_longest_passing_run():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "macos") >= 2 * LONGEST_PASSED_MACOS_SECONDS, profile


def test_the_probe_binary_on_linux_keeps_300_seconds():
    for profile in PROFILES:
        assert limit_of(profile, BINARY, "linux") == 300, profile
