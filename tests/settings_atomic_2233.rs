//! Issue 2233: a launch's settings file is rewritten by several steps while other readers (a test,
//! the agent's own start) read it; a reader must see a whole old or whole new file, never an empty
//! or half-written one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn a_reader_never_sees_a_settings_file_cut_short_while_it_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("task.json");
    std::fs::write(&file, "{\"env\":{}}\n").unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let bad = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let reader = {
        let (file, stop, bad, reads) = (
            file.clone(),
            Arc::clone(&stop),
            Arc::clone(&bad),
            Arc::clone(&reads),
        );
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                reads.fetch_add(1, Ordering::SeqCst);
                if serde_json::from_str::<serde_json::Value>(&text).is_err() {
                    bad.fetch_add(1, Ordering::SeqCst);
                }
            }
        })
    };

    let big = "x".repeat(20_000);
    for i in 0..400 {
        makiba::agents::set_env(&file, &format!("V{}", i % 5), &big).unwrap();
    }
    stop.store(true, Ordering::SeqCst);
    reader.join().unwrap();

    assert!(reads.load(Ordering::SeqCst) > 0, "the reader never ran");
    assert_eq!(
        bad.load(Ordering::SeqCst),
        0,
        "a read saw an empty or partial settings file"
    );
}
