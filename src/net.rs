// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Whether a host can be reached at all, asked once before anything is asked
of its remotes: a host behind a VPN that is down answers nothing, and
twenty fetches each waiting to find that out is twenty waits too many.
*/

use std::{
    fmt::{self, Display, Formatter},
    io::ErrorKind,
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

static PROBE_THREAD: &str = "gitter-probe";

/// Where a remote is reached: a name or an address, and a port.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

/// Why a host cannot be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreachable {
    /// The name is not known: no DNS that knows it, or no network.
    NoAddress,
    /// Nothing answered in time.
    TimedOut,
    /// It answered, and not with a connection: refused, no route.
    Failed(String),
}

impl Display for Endpoint {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

impl Display for Unreachable {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAddress => f.write_str("no address for the name"),
            Self::TimedOut => f.write_str("no answer"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/**
Whether a TCP connection to `endpoint` can be made within `timeout`. The
name is looked up on a thread that is left behind if the resolver does
not answer in time, as it may not when the network is gone.
*/
pub fn reach(endpoint: &Endpoint, timeout: Duration) -> Result<(), Unreachable> {
    let deadline: Instant = Instant::now() + timeout;
    let (send, found) = mpsc::channel();
    let name: (String, u16) = (endpoint.host.clone(), endpoint.port);
    let lookup = move || _ = send.send(name.to_socket_addrs().map(|addrs| addrs.collect::<Vec<SocketAddr>>()));
    if thread::Builder::new().name(PROBE_THREAD.into()).spawn(lookup).is_err() {
        return Err(Unreachable::Failed("no thread to look the name up on".to_string()));
    }
    let addrs: Vec<SocketAddr> = match found.recv_timeout(timeout) {
        Ok(Ok(addrs)) if !addrs.is_empty() => addrs,
        Ok(_) => return Err(Unreachable::NoAddress),
        Err(_) => return Err(Unreachable::TimedOut),
    };

    let mut last = Unreachable::TimedOut;
    for addr in addrs {
        let left: Duration = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, left) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::TimedOut => last = Unreachable::TimedOut,
            Err(e) => last = Unreachable::Failed(e.kind().to_string()),
        }
    }
    Err(last)
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const WAIT: Duration = Duration::from_secs(5);
    /// A port nothing listens on: a privileged one whose service nobody runs.
    const CLOSED_PORT: u16 = 1;

    fn local(port: u16) -> Endpoint {
        Endpoint { host: "127.0.0.1".to_string(), port }
    }

    #[test]
    fn a_listener_is_reached_and_a_closed_port_is_not() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port: u16 = listener.local_addr().unwrap().port();
        assert_eq!(reach(&local(port), WAIT), Ok(()));
        assert_eq!(local(port).to_string(), format!("127.0.0.1:{port}"));
        assert_eq!(reach(&local(CLOSED_PORT), WAIT), Err(Unreachable::Failed("connection refused".to_string())));
    }

    #[test]
    fn a_name_nobody_knows() {
        // .invalid is reserved for names that do not exist
        let nowhere = Endpoint { host: "gitter-test.invalid".to_string(), port: 22 };
        assert_eq!(reach(&nowhere, WAIT), Err(Unreachable::NoAddress));
    }
}
