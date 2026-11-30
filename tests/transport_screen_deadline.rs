//! Issue 983 (follow-up of 944): the listener's screen of a token probe keeps its one deadline. A
//! client that sends `m` and then one byte at a time, never a line end, is closed by the listener
//! within `DEADLINE` of its connection, however long it keeps dripping.

use makiba::transport::{self, DEADLINE};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The pause between two dripped bytes: far below the deadline, so no single read times out.
const DRIP: Duration = Duration::from_millis(100);
/// The slack over `DEADLINE` allowed for the close to be seen.
const SLACK: Duration = Duration::from_secs(1);
/// A hang watchdog for the drip, never the condition waited for.
const WATCHDOG: Duration = Duration::from_secs(30);

#[test]
fn a_dripping_probe_is_closed_within_the_deadline() {
    transport::allow_test_endpoints();
    let dir = tempfile::tempdir().unwrap();
    let listener = transport::listen(&dir.path().join("door.sock")).unwrap();
    let addr = listener.local_addr();
    std::thread::spawn(move || listener.serve(|_| {}));

    let mut s = TcpStream::connect(addr).unwrap();
    let start = Instant::now();
    let mut reader = s.try_clone().unwrap();
    let (closed_tx, closed_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 64];
        // The screen answers nothing to a line that is not the probe: the first end of the read,
        // EOF or a reset, is the listener's close.
        let _ = reader.read(&mut b);
        let _ = closed_tx.send(Instant::now());
    });

    s.write_all(b"m").unwrap();
    let closed_at = loop {
        if let Ok(at) = closed_rx.try_recv() {
            break at;
        }
        assert!(
            start.elapsed() < WATCHDOG,
            "watchdog: the listener never closed the drip"
        );
        std::thread::sleep(DRIP);
        // A write after the close may fail; the reader thread reports the close.
        let _ = s.write_all(b"a");
    };
    let held = closed_at - start;
    assert!(
        held <= DEADLINE + SLACK,
        "the screen held a dripping connection {held:?}, past its deadline {DEADLINE:?}"
    );
}
