//! Issue 2631: a line with a holder that reads the sandbox's lists is in `lines::SANDBOXED`, whose
//! state on macOS is said, or in `lines::SANDBOX_NOT_HOLDING` with why it is not.
// source-scan: yes

use makiba::lines::{self, Holder, OnMac, SANDBOX_NOT_HOLDING, SANDBOXED, mac_gaps, on_mac};
use std::path::Path;

/// What a test file that reads the sandbox's lists holds in its text.
const READS: [&str; 6] = [
    "denyRead",
    "denyWrite",
    "allowRead",
    "allowWrite",
    "/sandbox/",
    "[\"sandbox\"]",
];

/// Whether a holder of `id` reads the sandbox's lists: a setting of the sandbox (a JSON pointer
/// into it, or an entry of one of its lists, which is a bare path), or a test whose file names one.
/// By the file, not the function: the holders read the lists through helpers.
fn reads_the_lists(id: lines::Id) -> bool {
    lines::entry(id).holders.iter().any(|h| match h {
        Holder::Settings { entry, .. } => entry.starts_with("/sandbox/") || entry.starts_with('~'),
        Holder::Test { file, .. } => {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{file}: {e}"));
            READS.iter().any(|r| text.contains(r))
        }
        Holder::Hook(_) | Holder::Open(_) => false,
    })
}

fn excepted(id: lines::Id) -> bool {
    SANDBOX_NOT_HOLDING.iter().any(|(e, _)| *e == id)
}

#[test]
fn a_line_whose_holder_reads_the_sandboxs_lists_is_covered_or_excepted() {
    let neither: Vec<String> = lines::ALL
        .iter()
        .filter(|&&id| reads_the_lists(id) && !SANDBOXED.contains(&id) && !excepted(id))
        .map(ToString::to_string)
        .collect();
    assert!(
        neither.is_empty(),
        "add to lines::SANDBOXED, or to lines::SANDBOX_NOT_HOLDING with why: {neither:?}"
    );
}

#[test]
fn each_exception_is_needed_and_says_why() {
    for (i, &(id, why)) in SANDBOX_NOT_HOLDING.iter().enumerate() {
        assert!(!SANDBOXED.contains(&id), "{id} is in both lists");
        assert!(reads_the_lists(id), "{id} needs no exception");
        assert!(!why.trim().is_empty(), "{id} says no reason");
        assert!(
            !SANDBOX_NOT_HOLDING[..i].iter().any(|(e, _)| *e == id),
            "{id} is excepted twice"
        );
    }
}

#[test]
fn what_the_hooks_and_the_push_read_is_open_by_other_programs_alone_on_the_measured_mac() {
    let intel = Some(lines::MAC_RUN.cpu);
    for id in [lines::L_K3, lines::L_K12, lines::L_K14] {
        assert_eq!(on_mac(id, intel), Some(OnMac::Weaker), "{id}");
        let open: Vec<&str> = mac_gaps(intel)
            .iter()
            .filter(|g| g.lines.contains(&id))
            .map(|g| g.key)
            .collect();
        assert_eq!(open, ["loaded_job", "application"], "{id}");
    }
}
