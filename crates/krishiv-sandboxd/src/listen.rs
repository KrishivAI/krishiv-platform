// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Where the agent listens, and who may connect: a Unix socket for the users the kernel names, or a TCP port for the
//! callers whose certificate says so.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::os::fd::{AsFd, OwnedFd};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use krishiv_sandbox_protocol::Endpoint;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};

use crate::tls::Tls;

/// How long a TCP connection is quiet before the kernel asks whether the other side is still there.
const QUIET: Duration = Duration::from_secs(30);
/// How long after that it asks again, and how often.
const ASK_AGAIN: Duration = Duration::from_secs(10);
const ASKS: u32 = 3;

/// The channels a caller may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Access {
    pub(crate) control: bool,
    pub(crate) data: bool,
    /// Whether the data channel wants the control credential too: the certificate is the manager's, which opens the
    /// channels of every sandbox.
    pub(crate) proves: bool,
}

pub(crate) enum Listener {
    Unix {
        listener: UnixListener,
        peers: Vec<u32>,
    },
    Tls {
        listener: TcpListener,
        tls: Arc<Tls>,
        local_callers: bool,
    },
}

impl Listener {
    /// The error says what is wrong and never holds the key.
    pub(crate) async fn bind(endpoint: Endpoint) -> Result<Self, String> {
        match endpoint {
            Endpoint::Unix { path, peers } => {
                let listener = UnixListener::bind(path).map_err(|e| format!("the socket: {e}"))?;
                Ok(Self::Unix { listener, peers })
            }
            Endpoint::Tls {
                address,
                toward,
                certificate,
                key,
                client_ca,
                control,
                data,
                local_callers,
            } => {
                let tls = Tls::new(&certificate, key.expose(), &client_ca, control, data)?;
                let address = match toward {
                    Some(neighbour) => own_address(neighbour, address.port())
                        .map_err(|e| format!("the agent's own address: {e}"))?,
                    None => address,
                };
                let listener = TcpListener::bind(address)
                    .await
                    .map_err(|e| format!("the address {address}: {e}"))?;
                Ok(Self::Tls {
                    listener,
                    tls: Arc::new(tls),
                    local_callers,
                })
            }
        }
    }

    /// The next caller; `None` for one who is not let in. Being dropped loses no caller.
    pub(crate) async fn accept(&self) -> io::Result<Option<Caller>> {
        match self {
            Self::Unix { listener, peers } => {
                let (stream, _) = listener.accept().await?;
                let known = sockopt::socket_peercred(&stream)
                    .is_ok_and(|p| peers.contains(&p.uid.as_raw()));
                Ok(known.then_some(Caller::Unix(stream)))
            }
            Self::Tls {
                listener,
                tls,
                local_callers,
            } => {
                let (stream, peer) = listener.accept().await?;
                // Before it takes a place among those that are opening: user code could hold them all.
                let outside = *local_callers
                    || stream
                        .local_addr()
                        .is_ok_and(|own| !is_local(peer.ip(), own.ip()));
                Ok(outside.then(|| Caller::Tls(stream, Arc::clone(tls))))
            }
        }
    }
}

/// Someone who connected. Over TCP they have not shown who they are yet.
pub(crate) enum Caller {
    Unix(UnixStream),
    Tls(TcpStream, Arc<Tls>),
}

impl Caller {
    /// The connection, once the caller has shown who they are; `None` when they may use no channel. It can wait for the
    /// caller for ever, so the one who calls this sets the limit.
    pub(crate) async fn open(self) -> Option<Connection> {
        match self {
            Self::Unix(stream) => {
                let socket = stream.as_fd().try_clone_to_owned().ok()?;
                let (read, write) = stream.into_split();
                Some(Connection {
                    read: Incoming {
                        inner: Box::new(read),
                        socket,
                    },
                    write: Box::new(write),
                    access: Access {
                        control: true,
                        data: true,
                        proves: false,
                    },
                    lingers: false,
                })
            }
            Self::Tls(stream, tls) => {
                keep_alive(&stream).ok()?;
                let socket = stream.as_fd().try_clone_to_owned().ok()?;
                let (stream, access) = tls.accept(stream).await?;
                let (read, write) = tokio::io::split(stream);
                Some(Connection {
                    read: Incoming {
                        inner: Box::new(read),
                        socket,
                    },
                    write: Box::new(write),
                    access,
                    lingers: true,
                })
            }
        }
    }
}

/// The address this machine would reach `neighbour` from. Nothing is sent: the kernel only looks up the way.
fn own_address(neighbour: IpAddr, port: u16) -> io::Result<SocketAddr> {
    let any: IpAddr = match neighbour {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0))?;
    socket.connect((neighbour, port))?;
    let own = socket.local_addr()?.ip();
    if own.is_unspecified() || is_local(neighbour, own) {
        return Err(io::Error::other("the neighbour is this machine itself"));
    }
    Ok((own, port).into())
}

/// Whether a connection comes from the sandbox itself, by the address it came from and the one it came to. A sandbox with
/// a second address of its own could still use that one: a backend gives it one only.
fn is_local(peer: IpAddr, own: IpAddr) -> bool {
    // A socket for both families shows IPv4 addresses as IPv6 ones.
    let (peer, own) = (peer.to_canonical(), own.to_canonical());
    peer.is_loopback() || peer == own
}

/// Without this, a caller whose machine is gone would keep its command running until the deadline.
///
/// The kernel does not ask while bytes are on their way to the caller. One who goes in the middle of an output is noticed
/// when the kernel gives up sending them, after about 15 minutes. `TCP_USER_TIMEOUT` would shorten that, but it also ends
/// the connection of a caller who is there and has only stopped reading for that long.
fn keep_alive(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    sockopt::set_socket_keepalive(stream, true)?;
    sockopt::set_tcp_keepidle(stream, QUIET)?;
    sockopt::set_tcp_keepintvl(stream, ASK_AGAIN)?;
    sockopt::set_tcp_keepcnt(stream, ASKS)?;
    Ok(())
}

pub(crate) struct Connection {
    pub(crate) read: Incoming,
    pub(crate) write: Box<dyn AsyncWrite + Send + Unpin>,
    pub(crate) access: Access,
    /// Whether what the caller still sends must be read before the end. TCP drops answers that are still on their way
    /// when a socket is closed with bytes unread; a Unix socket does not.
    pub(crate) lingers: bool,
}

/// What a caller sends, and the socket it comes over.
pub(crate) struct Incoming {
    inner: Box<dyn AsyncRead + Send + Unpin>,
    socket: OwnedFd,
}

impl Incoming {
    /// Whether the other side closed, also when bytes it sent before are still to be read.
    pub(crate) fn is_closed(&self) -> bool {
        let mut fds = [PollFd::new(&self.socket, PollFlags::RDHUP)];
        // The kernel reports the other three unasked.
        let gone = PollFlags::RDHUP | PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL;
        match poll(&mut fds, Some(&Timespec::default())) {
            Ok(_) => fds.iter().any(|fd| fd.revents().intersects(gone)),
            // A signal came in between: the next look tells.
            Err(e) => e != rustix::io::Errno::INTR,
        }
    }
}

impl AsyncRead for Incoming {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::*;

    #[test]
    fn it_knows_its_own_addresses() {
        let local = |peer: &str, own: &str| is_local(peer.parse().unwrap(), own.parse().unwrap());
        assert!(local("127.0.0.1", "127.0.0.1"));
        assert!(local("127.8.0.1", "10.0.0.2"));
        assert!(local("::1", "::1"));
        assert!(local("::ffff:127.0.0.1", "::ffff:10.0.0.2"));
        assert!(local("10.0.0.2", "10.0.0.2"));
        assert!(local("::ffff:10.0.0.2", "10.0.0.2"));
        assert!(!local("10.0.0.1", "10.0.0.2"));
        assert!(!local("::ffff:10.0.0.1", "::ffff:10.0.0.2"));
        assert!(!local("fd00::1", "fd00::2"));
    }

    #[test]
    fn the_machine_itself_is_no_neighbour() {
        assert!(own_address("127.0.0.1".parse().unwrap(), 7443).is_err());
    }
}
