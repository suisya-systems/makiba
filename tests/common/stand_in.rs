//! A stand-in core or door on the test transport (Issue 945, docs/design/test-transports.md B2).
//!
//! `listen(path)` turns the test transport on in this process, listens on loopback through
//! `makiba::transport::listen` and publishes the endpoint file at `path`, where a Unix socket would
//! be. Connections come out of `incoming()` in the shape of `UnixListener::incoming`, as
//! `TcpStream`s, so a stand-in's loop changes only the stream type. A command the test starts
//! carries `ENV` so that it reads the endpoint file too.
//!
//! When a `StandIn` is dropped its endpoint file is removed (only while it still names this
//! endpoint), so a stopped core is "nothing at the path", as a removed socket is, and a core bound
//! again at the same path is published anew. Its listening thread stays until the process ends;
//! nothing finds it once the file is gone.

use makiba::transport::{self, Published, Stream};
use std::io;
use std::net::TcpStream;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};

/// The variable and value that turn the test transport on in a command the test starts.
pub const ENV: (&str, &str) = (transport::ENV, "tcp");

/// A stand-in listening behind an endpoint file.
pub struct StandIn {
    rx: Receiver<TcpStream>,
    published: Published,
}

/// Listen at `path` on the test transport; panics with the transport's message when it cannot.
pub fn listen(path: &Path) -> StandIn {
    transport::allow_test_endpoints();
    let listener = transport::listen(path).unwrap_or_else(|e| {
        panic!(
            "a stand-in on the test transport at {}: {e}",
            path.display()
        )
    });
    let published = listener.published();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            if let Stream::Tcp(s) = s {
                let _ = tx.send(s);
            }
        })
    });
    StandIn { rx, published }
}

impl StandIn {
    /// Every connection, as `UnixListener::incoming` gives them; ends when the stand-in is dropped.
    pub fn incoming(&self) -> impl Iterator<Item = io::Result<TcpStream>> + '_ {
        self.rx.iter().map(Ok)
    }

    /// A connection waiting now, if any.
    pub fn try_accept(&self) -> Option<TcpStream> {
        self.rx.try_recv().ok()
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.published.remove();
    }
}
