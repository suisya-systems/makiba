//! What this system says when a read timeout is set on a Unix socket whose other end wrote and then
//! closed (Issue 2554). It asks the system and no code of makiba's. Expected: macOS refuses it (from
//! reading, until this ran there), Linux does not, and on both what was sent is still there to read.
//! `transport::read_line_by` rests on this.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[test]
fn a_read_timeout_after_the_other_end_closed() {
    let wait = Some(Duration::from_secs(20));
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    ours.set_read_timeout(wait).unwrap();
    theirs.write_all(b"sent before the close").unwrap();
    ours.set_read_timeout(wait).unwrap(); // bytes that wait are no reason to refuse
    drop(theirs);
    let refused = ours.set_read_timeout(wait).err();
    println!("after the other end closed, the read timeout: {refused:?}");
    let errno = refused.and_then(|e| e.raw_os_error());
    if cfg!(target_os = "macos") {
        assert_eq!(errno, Some(libc::EINVAL));
    } else {
        assert_eq!(errno, None);
    }
    // Not a socket option: taken on both.
    ours.set_nonblocking(true).unwrap();
    let mut read = String::new();
    ours.read_to_string(&mut read).unwrap();
    ours.set_nonblocking(false).unwrap();
    assert_eq!(read, "sent before the close");
}
