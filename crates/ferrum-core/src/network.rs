//! Networking API (Level 1, Phase 7): transport abstraction, a real UDP
//! transport on `std::net::UdpSocket`, connection handshake management
//! and packet-loss statistics.
//!
//! Layers (bottom-up):
//! - [`Transport`] — datagram send/receive with peer ids assigned by the
//!   transport itself (address bookkeeping stays in the transport).
//! - [`UdpTransport`] — non-blocking UDP with per-peer sequence numbers
//!   (loss estimation from sequence gaps) and stats.
//! - [`ConnectionManager`] — role handshake (Hello/Welcome) assigning
//!   logical connection ids, typed data packets, Bye/disconnect events.
//!   RPC/replication/prediction are game/extension concerns built on
//!   these primitives (see spec §13), not baked into Core.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};

/// Transport-level peer identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkEvent {
    Connected(ConnectionId),
    Disconnected(ConnectionId),
    Packet {
        from: ConnectionId,
        payload: Vec<u8>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetworkStats {
    pub sent_packets: u64,
    pub sent_bytes: u64,
    pub received_packets: u64,
    pub received_bytes: u64,
    /// Estimated lost packets from per-peer sequence gaps.
    pub lost_estimate: u64,
    pub peers: usize,
}

/// Datagram transport abstraction (UDP-shaped: unreliable, unordered at
/// the transport level; ordering/loss policy lives in managers/games).
pub trait Transport: Send {
    /// Drain currently available events (non-blocking).
    fn poll(&mut self) -> Vec<NetworkEvent>;
    /// Send a datagram; `to: None` broadcasts to all known peers.
    fn send(&mut self, to: Option<ConnectionId>, payload: &[u8]);
    /// Register a remote address proactively (client side). Returns its id.
    fn connect(&mut self, addr: &str) -> Option<ConnectionId> {
        let _ = addr;
        None
    }
    fn local_addr(&self) -> Option<SocketAddr>;
    fn stats(&self) -> NetworkStats;
}

struct PeerIn {
    expected: u32,
    seen_any: bool,
}

/// Non-blocking UDP transport with per-peer sequence numbers.
pub struct UdpTransport {
    socket: UdpSocket,
    peers: HashMap<SocketAddr, ConnectionId>,
    next_id: u32,
    out_seq: HashMap<ConnectionId, u32>,
    in_state: HashMap<ConnectionId, PeerIn>,
    stats: NetworkStats,
}

impl UdpTransport {
    pub fn bind(addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            peers: HashMap::new(),
            next_id: 1,
            out_seq: HashMap::new(),
            in_state: HashMap::new(),
            stats: NetworkStats::default(),
        })
    }

    fn peer_id_for(&mut self, addr: SocketAddr) -> ConnectionId {
        if let Some(id) = self.peers.get(&addr) {
            return *id;
        }
        let id = ConnectionId(self.next_id);
        self.next_id += 1;
        self.peers.insert(addr, id);
        id
    }

    fn addr_for(&self, id: ConnectionId) -> Option<SocketAddr> {
        self.peers
            .iter()
            .find(|(_, pid)| **pid == id)
            .map(|(addr, _)| *addr)
    }
}

const SEQ_LEN: usize = 4;

impl Transport for UdpTransport {
    fn poll(&mut self) -> Vec<NetworkEvent> {
        let mut events = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, addr)) => {
                    let is_new = !self.peers.contains_key(&addr);
                    let id = self.peer_id_for(addr);
                    if is_new {
                        events.push(NetworkEvent::Connected(id));
                    }
                    if n < SEQ_LEN {
                        continue; // битый/без конверта пакет — пропускаем
                    }
                    let seq = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                    let state = self.in_state.entry(id).or_insert(PeerIn {
                        expected: 0,
                        seen_any: false,
                    });
                    if state.seen_any && seq < state.expected {
                        continue; // дубликат/устаревший пакет
                    }
                    if state.seen_any && seq > state.expected {
                        self.stats.lost_estimate += (seq - state.expected) as u64;
                    }
                    state.expected = seq + 1;
                    state.seen_any = true;
                    self.stats.received_packets += 1;
                    self.stats.received_bytes += n as u64;
                    events.push(NetworkEvent::Packet {
                        from: id,
                        payload: buf[SEQ_LEN..n].to_vec(),
                    });
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        self.stats.peers = self.peers.len();
        events
    }

    fn send(&mut self, to: Option<ConnectionId>, payload: &[u8]) {
        let targets: Vec<(ConnectionId, SocketAddr)> = match to {
            Some(id) => match self.addr_for(id) {
                Some(addr) => vec![(id, addr)],
                None => return,
            },
            None => self.peers.iter().map(|(addr, id)| (*id, *addr)).collect(),
        };
        for (id, addr) in targets {
            let seq = self.out_seq.entry(id).or_insert(0);
            let mut packet = Vec::with_capacity(SEQ_LEN + payload.len());
            packet.extend_from_slice(&seq.to_le_bytes());
            *seq = seq.wrapping_add(1);
            packet.extend_from_slice(payload);
            if self.socket.send_to(&packet, addr).is_ok() {
                self.stats.sent_packets += 1;
                self.stats.sent_bytes += packet.len() as u64;
            }
        }
    }

    fn connect(&mut self, addr: &str) -> Option<ConnectionId> {
        let resolved: SocketAddr = addr.parse().ok()?;
        Some(self.peer_id_for(resolved))
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        self.socket.local_addr().ok()
    }

    fn stats(&self) -> NetworkStats {
        let mut s = self.stats;
        s.peers = self.peers.len();
        s
    }
}

// ---------------------------------------------------------------------------
// Connection manager (handshake + logical ids + data packets)
// ---------------------------------------------------------------------------

const WIRE_HELLO: u8 = 1;
const WIRE_WELCOME: u8 = 2;
const WIRE_DATA: u8 = 3;
const WIRE_BYE: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

/// Handshake layer over any [`Transport`].
pub struct ConnectionManager<T: Transport> {
    transport: T,
    role: Role,
    /// transport id -> logical connection id (server peer as seen by client,
    /// or client id as assigned by server).
    logical: HashMap<ConnectionId, ConnectionId>,
    next_logical: u32,
    my_logical: Option<ConnectionId>,
}

impl<T: Transport> ConnectionManager<T> {
    pub fn new_client(transport: T) -> Self {
        Self {
            transport,
            role: Role::Client,
            logical: HashMap::new(),
            next_logical: 1,
            my_logical: None,
        }
    }

    pub fn new_server(transport: T) -> Self {
        Self {
            transport,
            role: Role::Server,
            logical: HashMap::new(),
            next_logical: 1,
            my_logical: None,
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn stats(&self) -> NetworkStats {
        self.transport.stats()
    }

    /// Client side: register the server address and send Hello.
    /// Returns the transport-level server id.
    pub fn connect(&mut self, addr: &str) -> Option<ConnectionId> {
        let server_tid = self.transport.connect(addr)?;
        self.transport.send(Some(server_tid), &[WIRE_HELLO]);
        Some(server_tid)
    }

    /// Send application data to a logical peer (None = broadcast logical peers).
    pub fn send_data(&mut self, to: Option<ConnectionId>, payload: &[u8]) {
        let mut wire = Vec::with_capacity(1 + payload.len());
        wire.push(WIRE_DATA);
        wire.extend_from_slice(payload);
        match to {
            Some(logical) => {
                if let Some(tid) = self.transport_for(logical) {
                    self.transport.send(Some(tid), &wire);
                }
            }
            None => self.transport.send(None, &wire),
        }
    }

    pub fn disconnect(&mut self, logical: ConnectionId) {
        if let Some(tid) = self.transport_for(logical) {
            self.transport.send(Some(tid), &[WIRE_BYE]);
        }
        self.logical.retain(|_, v| *v != logical);
    }

    fn transport_for(&self, logical: ConnectionId) -> Option<ConnectionId> {
        self.logical
            .iter()
            .find(|(_, v)| **v == logical)
            .map(|(k, _)| *k)
    }

    /// Poll the transport and translate wire messages into app events.
    pub fn poll(&mut self) -> Vec<NetworkEvent> {
        let mut out = Vec::new();
        for event in self.transport.poll() {
            match event {
                NetworkEvent::Connected(_) => {
                    // Транспортный peer-level Connected наружу не пробрасываем:
                    // логическое соединение рождается на Hello/Welcome.
                }
                NetworkEvent::Disconnected(tid) => {
                    if let Some(logical) = self.logical.remove(&tid) {
                        out.push(NetworkEvent::Disconnected(logical));
                    }
                }
                NetworkEvent::Packet { from: tid, payload } => {
                    let Some((&kind, body)) = payload.split_first() else {
                        continue;
                    };
                    match kind {
                        WIRE_HELLO if self.role == Role::Server => {
                            let logical = ConnectionId(self.next_logical);
                            self.next_logical += 1;
                            self.logical.insert(tid, logical);
                            let mut welcome = vec![WIRE_WELCOME];
                            welcome.extend_from_slice(&logical.0.to_le_bytes());
                            self.transport.send(Some(tid), &welcome);
                            out.push(NetworkEvent::Connected(logical));
                        }
                        WIRE_WELCOME if self.role == Role::Client => {
                            if body.len() >= 4 {
                                let logical = ConnectionId(u32::from_le_bytes(
                                    body[0..4].try_into().unwrap(),
                                ));
                                self.logical.insert(tid, logical);
                                self.my_logical = None;
                                out.push(NetworkEvent::Connected(logical));
                            }
                        }
                        WIRE_DATA => {
                            let logical = self.logical.get(&tid).copied().unwrap_or(tid);
                            out.push(NetworkEvent::Packet {
                                from: logical,
                                payload: body.to_vec(),
                            });
                        }
                        WIRE_BYE => {
                            if let Some(logical) = self.logical.remove(&tid) {
                                out.push(NetworkEvent::Disconnected(logical));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump_until<F: FnMut() -> bool>(mut cond: F) {
        for _ in 0..500 {
            if cond() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("condition not met within pump budget");
    }

    #[test]
    fn udp_loopback_transport_and_seq_tracking() {
        let mut server = UdpTransport::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap().to_string();
        let mut client = UdpTransport::bind("127.0.0.1:0").unwrap();
        let server_id = client
            .connect(&server_addr)
            .expect("connect registers peer");

        client.send(Some(server_id), b"hello");
        let mut got: Option<Vec<u8>> = None;
        pump_until(|| {
            for ev in server.poll() {
                if let NetworkEvent::Packet { payload, .. } = ev {
                    got = Some(payload);
                    return true;
                }
            }
            false
        });
        assert_eq!(got.as_deref(), Some(b"hello".as_slice()));
        let stats = server.stats();
        assert_eq!(stats.received_packets, 1);
        assert_eq!(stats.peers, 1);
    }

    #[test]
    fn handshake_assigns_logical_ids_and_routes_data() {
        let server_transport = UdpTransport::bind("127.0.0.1:0").unwrap();
        let server_addr = server_transport.local_addr().unwrap().to_string();
        let mut server = ConnectionManager::new_server(server_transport);
        let mut client = ConnectionManager::new_client(UdpTransport::bind("127.0.0.1:0").unwrap());

        client.connect(&server_addr);
        let mut client_connected: Option<ConnectionId> = None;
        let mut server_connected: Option<ConnectionId> = None;
        pump_until(|| {
            for ev in client.poll() {
                if let NetworkEvent::Connected(id) = ev {
                    client_connected = Some(id);
                }
            }
            for ev in server.poll() {
                if let NetworkEvent::Connected(id) = ev {
                    server_connected = Some(id);
                }
            }
            client_connected.is_some() && server_connected.is_some()
        });
        let server_logical_on_client = client_connected.unwrap();
        let client_logical_on_server = server_connected.unwrap();
        assert_eq!(client_logical_on_server.0, 1);

        client.send_data(Some(server_logical_on_client), b"move:42");
        let mut received: Option<Vec<u8>> = None;
        pump_until(|| {
            for ev in server.poll() {
                if let NetworkEvent::Packet { from, payload } = ev {
                    assert_eq!(from, client_logical_on_server);
                    received = Some(payload);
                    return true;
                }
            }
            false
        });
        assert_eq!(received.as_deref(), Some(b"move:42".as_slice()));

        // Ответ сервера клиенту долетает обратно.
        server.send_data(Some(client_logical_on_server), b"state:ok");
        let mut received2: Option<Vec<u8>> = None;
        pump_until(|| {
            for ev in client.poll() {
                if let NetworkEvent::Packet { payload, .. } = ev {
                    received2 = Some(payload);
                    return true;
                }
            }
            false
        });
        assert_eq!(received2.as_deref(), Some(b"state:ok".as_slice()));
        assert!(server.stats().sent_packets >= 2);
    }
}
