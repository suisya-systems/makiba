//! What the other end sent before it closed is read to the end, and a stream that stays silent ends
//! at its deadline (Issue 2554): `transport::read_line_by`, which reads the base's events.
//!
//! macOS refuses the read timeout with EINVAL once the other end has closed (from reading, not
//! measured here). `StandIn` refuses it on every system.

use makiba::transport::{TimedRead, read_line_by};
use std::cell::Cell;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(300);

/// A stream that refuses the first `refusals` read timeouts. It gives `sent` in pieces of a few
/// bytes, then its end, or (`open`) nothing. A read that could wait for ever, one with no timeout
/// set and not nonblocking, panics.
struct StandIn {
    refusals: Cell<u32>,
    sent: &'static [u8],
    open: bool,
    timeout: Cell<Option<Duration>>,
    nonblocking: Cell<bool>,
}

fn stand_in(refusals: u32, sent: &'static [u8], open: bool) -> StandIn {
    StandIn {
        refusals: Cell::new(refusals),
        sent,
        open,
        timeout: Cell::new(None),
        nonblocking: Cell::new(false),
    }
}

impl Read for StandIn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bound = if self.nonblocking.get() {
            Duration::ZERO
        } else {
            self.timeout.get().expect("a read that could wait for ever")
        };
        if self.sent.is_empty() && self.open {
            std::thread::sleep(bound);
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = self.sent.len().min(buf.len()).min(5);
        buf[..n].copy_from_slice(&self.sent[..n]);
        self.sent = &self.sent[n..];
        Ok(n)
    }
}

impl TimedRead for StandIn {
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        if self.refusals.get() > 0 {
            self.refusals.set(self.refusals.get() - 1);
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        self.timeout.set(d);
        Ok(())
    }
    fn set_write_timeout(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.nonblocking.set(on);
        Ok(())
    }
}

/// Every line until the stream is over, and how long that took.
fn lines<S: TimedRead>(stream: S, wait: Duration) -> (Vec<String>, Duration) {
    let (mut reader, mut buf) = (BufReader::new(stream), Vec::new());
    let started = Instant::now();
    let until = started + wait;
    let read = std::iter::from_fn(|| read_line_by(&mut reader, &mut buf, until))
        .map(|l| String::from_utf8(l).unwrap())
        .collect();
    (read, started.elapsed())
}

#[test]
fn a_stream_that_refuses_the_timeout_loses_no_line() {
    let closed = stand_in(u32::MAX, b"first line\nsecond line\n\nlast\ncut off", false);
    assert_eq!(
        lines(closed, LONG).0,
        ["first line\n", "second line\n", "\n", "last\n"]
    );
}

/// No timeout was ever set on it, so waiting for it could last for ever.
#[test]
fn a_silent_stream_that_refuses_the_timeout_is_not_waited_for() {
    let (read, took) = lines(stand_in(u32::MAX, b"first line\n", true), LONG);
    assert_eq!(read, ["first line\n"]);
    assert!(took < LONG, "{took:?}");
}

#[test]
fn a_stream_that_takes_the_timeout_after_a_refusal_is_waited_for_again() {
    let (read, took) = lines(stand_in(1, b"first line\n", true), SHORT);
    assert_eq!(read, ["first line\n"]);
    assert!(took >= SHORT && took < LONG, "{took:?}");
}

#[test]
fn a_real_socket_is_read_to_the_end_after_the_other_end_closed() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs.write_all(b"first line\nlast\n").unwrap();
    drop(theirs);
    assert_eq!(lines(ours, LONG).0, ["first line\n", "last\n"]);
}

#[test]
fn a_real_socket_that_stays_silent_ends_at_its_deadline() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs.write_all(b"first line\n").unwrap();
    let (read, took) = lines(ours, SHORT);
    assert_eq!(read, ["first line\n"]);
    assert!(took >= SHORT && took < LONG, "{took:?}");
    drop(theirs);
}
