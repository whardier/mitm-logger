//! `MemTransport`: an in-memory implementation of the `ProxyTransport` Port.
//!
//! Listeners are keyed by `SocketAddr`. `connect` creates an in-memory duplex stream and
//! hands one end to the listener bound at the target address. It opens no socket.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mitm_ports::{ProxyTransport, TransportListener};
use tokio::io::{DuplexStream, duplex};
use tokio::sync::mpsc;

/// Buffer size of each direction of a duplex stream.
const DUPLEX_BUFFER_BYTES: usize = 64 * 1024;
/// First port handed out for a bind to port 0 and for client peer addresses.
const FIRST_EPHEMERAL_PORT: u16 = 49152;

type Incoming = (DuplexStream, SocketAddr);

#[derive(Debug)]
struct State {
    listeners: HashMap<SocketAddr, mpsc::UnboundedSender<Incoming>>,
    next_port: u16,
}

impl State {
    fn take_port(&mut self) -> u16 {
        let port = self.next_port;
        self.next_port = if port == u16::MAX {
            FIRST_EPHEMERAL_PORT
        } else {
            port + 1
        };
        port
    }
}

/// In-memory network. Clones share one address space.
#[derive(Debug, Clone)]
pub struct MemTransport {
    state: Arc<Mutex<State>>,
}

impl Default for MemTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MemTransport {
    pub fn new() -> Self {
        MemTransport {
            state: Arc::new(Mutex::new(State {
                listeners: HashMap::new(),
                next_port: FIRST_EPHEMERAL_PORT,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bind_now(&self, mut addr: SocketAddr) -> io::Result<MemListener> {
        let mut state = self.lock();
        if addr.port() == 0 {
            addr.set_port(state.take_port());
        }
        if state
            .listeners
            .get(&addr)
            .is_some_and(|sender| !sender.is_closed())
        {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("address {addr} is already bound"),
            ));
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        state.listeners.insert(addr, sender);
        Ok(MemListener {
            addr,
            receiver,
            transport: self.clone(),
        })
    }

    fn connect_now(&self, host: &str, port: u16) -> io::Result<DuplexStream> {
        let ip: IpAddr = host.parse().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("MemTransport connects to IP addresses only, got {host:?}"),
            )
        })?;
        let target = SocketAddr::new(ip, port);
        let mut state = self.lock();
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), state.take_port());
        let refused = || {
            io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("nothing is listening at {target}"),
            )
        };
        let sender = state.listeners.get(&target).ok_or_else(refused)?;
        let (client, server) = duplex(DUPLEX_BUFFER_BYTES);
        sender.send((server, peer)).map_err(|_| refused())?;
        Ok(client)
    }
}

/// A listener bound in a `MemTransport`. Dropping it frees the address.
#[derive(Debug)]
pub struct MemListener {
    addr: SocketAddr,
    receiver: mpsc::UnboundedReceiver<Incoming>,
    transport: MemTransport,
}

impl Drop for MemListener {
    fn drop(&mut self) {
        // Closing makes our sender report closed, which tells it apart from a newer
        // listener that may have been bound at the same address since.
        self.receiver.close();
        let mut state = self.transport.lock();
        if state
            .listeners
            .get(&self.addr)
            .is_some_and(|sender| sender.is_closed())
        {
            state.listeners.remove(&self.addr);
        }
    }
}

impl TransportListener for MemListener {
    type Stream = DuplexStream;

    async fn accept(&mut self) -> io::Result<(DuplexStream, SocketAddr)> {
        self.receiver
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "listener channel closed"))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }
}

impl ProxyTransport for MemTransport {
    type Stream = DuplexStream;
    type Listener = MemListener;

    async fn bind(&self, addr: SocketAddr) -> io::Result<MemListener> {
        self.bind_now(addr)
    }

    async fn connect(&self, host: &str, port: u16) -> io::Result<DuplexStream> {
        self.connect_now(host, port)
    }
}
