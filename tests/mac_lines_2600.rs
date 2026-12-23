//! Issue 2600: every line and step of `lines::SANDBOXED` says whether it holds on macOS, from
//! one table in src/lines.rs. `makiba doctor` names each gap with its lines, in both languages, and
//! docs/threat-model.md gives the same states. What an Intel Mac showed is said of no other
//! processor.
// source-scan: yes

use makiba::doctor::{mac_cpu, mac_sandbox};
use makiba::lines::{self, MAC_RUN, MacGap, OnMac, SANDBOXED, mac_gaps, on_mac, state_by};
use makiba::words::Words;
use std::path::Path;

const INTEL: Option<&str> = Some("x86_64");
const HEADING: &str = "### The sandbox on macOS";

/// Each line, its state on the Mac that was measured, and the gaps that name it.
const EXPECTED: [(&str, OnMac, &[&str]); 17] = {
    use OnMac::Weaker;
    // A command started a job that launchd held, outside the sandbox (Issue 2712).
    const OUTSIDE: &[&str] = &["loaded_job", "application"];
    const AND_LOGIN: &[&str] = &["loaded_job", "application", "gh_keychain"];
    [
        ("L-K1", Weaker, AND_LOGIN),
        ("L-K2", Weaker, AND_LOGIN),
        ("L-K3", Weaker, OUTSIDE),
        ("L-K4", Weaker, OUTSIDE),
        ("L-K5", Weaker, OUTSIDE),
        ("L-K6", Weaker, OUTSIDE),
        // `failIfUnavailable` did not end the agent there; its command did not run.
        (
            "L-K7",
            Weaker,
            &["failed_start", "loaded_job", "application"],
        ),
        ("L-K12", Weaker, OUTSIDE),
        ("L-K14", Weaker, OUTSIDE),
        ("L-K15", Weaker, OUTSIDE),
        ("L-N1", Weaker, OUTSIDE),
        ("L-N2", Weaker, OUTSIDE),
        ("L-N8", Weaker, OUTSIDE),
        ("L-N9", Weaker, OUTSIDE),
        ("S-11", Weaker, AND_LOGIN),
        ("S-17", Weaker, OUTSIDE),
        ("S-24", Weaker, OUTSIDE),
    ]
};

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn naming(id: lines::Id, gaps: &[MacGap]) -> Vec<&'static str> {
    gaps.iter()
        .filter(|g| g.lines.contains(&id))
        .map(|g| g.key)
        .collect()
}

#[test]
fn each_listed_line_has_a_state_and_no_other_has_one() {
    let ids: Vec<String> = SANDBOXED.iter().map(|id| id.to_string()).collect();
    assert_eq!(ids, EXPECTED.map(|(id, _, _)| id.to_string()));
    for &id in lines::ALL {
        let held_by_it = SANDBOXED.contains(&id);
        for cpu in [INTEL, Some("arm64"), None] {
            assert_eq!(on_mac(id, cpu).is_some(), held_by_it, "{id} {cpu:?}");
        }
    }
}

#[test]
fn on_the_measured_processor_each_line_has_its_state_and_its_gaps() {
    for (&id, (_, state, gaps)) in SANDBOXED.iter().zip(EXPECTED) {
        assert_eq!(on_mac(id, INTEL), Some(state), "{id}");
        assert_eq!(naming(id, mac_gaps(INTEL)), gaps, "{id}");
    }
}

#[test]
fn a_line_is_held_only_when_no_gap_names_it_and_weaker_goes_first() {
    let gaps = [
        MacGap {
            key: "open",
            state: OnMac::NotMeasured,
            lines: &[lines::L_K1, lines::L_K4],
        },
        MacGap {
            key: "weak",
            state: OnMac::Weaker,
            lines: &[lines::L_K1],
        },
    ];
    assert_eq!(state_by(lines::L_K1, &gaps), OnMac::Weaker);
    assert_eq!(state_by(lines::L_K4, &gaps), OnMac::NotMeasured);
    assert_eq!(state_by(lines::L_N2, &gaps), OnMac::Held);
}

#[test]
fn nothing_measured_on_intel_is_said_of_another_processor() {
    for cpu in [Some("arm64"), Some("aarch64"), Some(""), None] {
        let gaps = mac_gaps(cpu);
        assert_eq!(gaps.len(), 1, "{cpu:?}");
        for &id in SANDBOXED {
            assert_eq!(on_mac(id, cpu), Some(OnMac::NotMeasured), "{id} {cpu:?}");
            assert_eq!(naming(id, gaps), ["other_cpu"], "{id} {cpu:?}");
        }
    }
}

#[test]
fn only_an_answer_that_names_intel_is_the_measured_processor() {
    assert_eq!(MAC_RUN.cpu, "x86_64");
    // The last run on that Mac, which asked `launchctl kickstart`, `launchctl print` and `open`
    // (Issue 2712).
    assert_eq!(MAC_RUN.makiba, "eac77e53");
    let intel = "Intel(R) Core(TM) i9-9880H CPU @ 2.30GHz";
    assert_eq!(mac_cpu(Some(intel)), INTEL);
    for other in [
        None,
        Some(""),
        Some("Apple M1"),
        // Under Rosetta, by documentation.
        Some("VirtualApple @ 2.50GHz"),
        Some("sysctl: unknown oid 'machdep.cpu.brand_string'"),
        Some("not Intel"),
    ] {
        assert_eq!(mac_cpu(other), None, "{other:?}");
    }
}

/// Issue 2712: the run was refused `launchctl submit` and `launchctl print`, and not `launchctl
/// kickstart`; its one `open` failed for another reason. No gap speaks of a refused call as open.
#[test]
fn a_gap_speaks_only_of_the_call_that_left_it_open() {
    let state = |key: &str| {
        let gap = mac_gaps(INTEL).iter().find(|g| g.key == key);
        gap.map(|g| g.state)
    };
    assert_eq!(state("launchd"), None);
    assert_eq!(state("loaded_job"), Some(OnMac::Weaker));
    assert_eq!(state("application"), Some(OnMac::NotMeasured));
    for lang in ["en", "ja"] {
        let words = Words::doctor(lang);
        let job = words.get("mac_gap_loaded_job");
        assert!(job.contains("launchctl kickstart"), "{lang}: {job}");
        let application = words.get("mac_gap_application");
        assert!(application.contains("open"), "{lang}: {application}");
        assert!(!application.contains("kickstart"), "{lang}: {application}");
        for gap in mac_gaps(INTEL) {
            let said = words.get(&format!("mac_gap_{}", gap.key));
            assert!(!said.contains("launchctl print"), "{lang}: {said}");
        }
    }
}

#[test]
fn doctor_names_each_gap_with_its_lines_in_both_languages() {
    for lang in ["en", "ja"] {
        let words = Words::doctor(lang);
        // Read from the file itself: a missing row would be said in English or as its key.
        let table = read(&format!("roles/locale/doctor/{lang}.tsv"));
        let row = |key: &str| -> String {
            table
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}\t")))
                .unwrap_or_else(|| panic!("{lang}: no row {key}"))
                .to_string()
        };
        // No words of a gap that has left stay behind.
        let mut worded: Vec<&str> = table
            .lines()
            .filter_map(|l| l.strip_prefix("mac_gap_")?.split('\t').next())
            .collect();
        let mut keys: Vec<&str> = [INTEL, None]
            .iter()
            .flat_map(|&cpu| mac_gaps(cpu))
            .map(|g| g.key)
            .collect();
        worded.sort_unstable();
        keys.sort_unstable();
        assert_eq!(worded, keys, "{lang}");
        for cpu in [INTEL, None] {
            let said = mac_sandbox(&words, cpu);
            let gaps = mac_gaps(cpu);
            assert_eq!(said.len(), gaps.len() + 1, "{said:?}");
            for version in [MAC_RUN.macos, MAC_RUN.claude, MAC_RUN.makiba, "Intel"] {
                assert!(said[0].contains(version), "{said:?}");
            }
            for (line, gap) in said[1..].iter().zip(gaps) {
                let head = match gap.state {
                    OnMac::Weaker => row("mac_weaker"),
                    _ => row("mac_not_measured"),
                };
                let ids: Vec<String> = gap.lines.iter().map(|id| id.to_string()).collect();
                let want = head
                    .replace("{what}", &row(&format!("mac_gap_{}", gap.key)))
                    .replace("{lines}", &ids.join(", "));
                assert_eq!(*line, want, "{lang}");
            }
            assert!(!said.concat().contains(['{', '}']), "{said:?}");
        }
        // On another processor no result of the Intel run is given.
        let other = mac_sandbox(&words, None).concat();
        for gap in mac_gaps(INTEL) {
            let what = row(&format!("mac_gap_{}", gap.key));
            assert!(!other.contains(&what), "{other}");
        }
    }
}

#[test]
fn the_threat_model_gives_the_same_states_and_gaps() {
    let doc = read("docs/threat-model.md");
    let (_, section) = doc.split_once(HEADING).expect(HEADING);
    let section = section.split("\n## ").next().unwrap();
    for said in [MAC_RUN.macos, MAC_RUN.claude, MAC_RUN.makiba, "Intel"] {
        assert!(section.contains(said), "{HEADING}: {said}");
    }
    let rows: Vec<Vec<&str>> = section
        .lines()
        .filter(|l| ["| L-", "| S-"].iter().any(|p| l.starts_with(p)))
        .map(|l| l.trim_matches('|').split('|').map(str::trim).collect())
        .collect();
    let want: Vec<Vec<String>> = SANDBOXED
        .iter()
        .map(|&id| {
            let state = match on_mac(id, INTEL).unwrap() {
                OnMac::Held => "held",
                OnMac::Weaker => "weaker",
                OnMac::NotMeasured => "not measured",
            };
            let gaps: Vec<String> = naming(id, mac_gaps(INTEL))
                .iter()
                .map(|k| format!("`{k}`"))
                .collect();
            vec![id.to_string(), state.to_string(), gaps.join(", ")]
        })
        .collect();
    assert_eq!(rows, want);
    // Each gap is explained with its state, and no gap that has left still is.
    let explained: Vec<(&str, OnMac)> = section
        .lines()
        .filter_map(|l| l.strip_prefix("- `")?.split_once("` ("))
        .filter_map(|(key, rest)| match rest.split_once("): ")?.0 {
            "weaker" => Some((key, OnMac::Weaker)),
            "not measured" => Some((key, OnMac::NotMeasured)),
            _ => None,
        })
        .collect();
    let gaps: Vec<(&str, OnMac)> = mac_gaps(INTEL).iter().map(|g| (g.key, g.state)).collect();
    assert_eq!(explained, gaps, "{HEADING}");
}
