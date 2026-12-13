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
//! - [`RpcEndpoint`] — request/reply RPC with handler dispatch on top of
//!   the manager (call ids, error replies, passthrough packets).
//! - Replication: [`ReplicaState`] + [`diff_snapshots`] +
//!   [`encode_snapshot`]/[`decode_snapshot`] + [`apply_snapshot`] —
//!   server-authoritative entity/component byte snapshots over any
//!   transport; games fill component bytes through their serialization.
//! - Prediction: [`Predictor`] — client-side input ringbuffer with
//!   server reconciliation/replay.
//!
//! Game-specific reliability/interest management still belongs to games
//! and extensions on top of these primitives (see spec §13).

use std::collections::{HashMap, VecDeque};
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

/// Default cap on tracked peers: an untrusted network can spoof source
/// addresses, and every new address would otherwise be remembered forever.
pub const DEFAULT_MAX_PEERS: usize = 1024;

/// Default idle timeout: a peer that sent nothing for this long is
/// forgotten (otherwise dead peers accumulate until the peer cap).
pub const DEFAULT_PEER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Non-blocking UDP transport with per-peer sequence numbers.
pub struct UdpTransport {
    socket: UdpSocket,
    peers: HashMap<SocketAddr, ConnectionId>,
    next_id: u32,
    out_seq: HashMap<ConnectionId, u32>,
    in_state: HashMap<ConnectionId, PeerIn>,
    /// Last packet time per peer (idle timeout).
    last_seen: HashMap<ConnectionId, std::time::Instant>,
    peer_timeout: std::time::Duration,
    stats: NetworkStats,
    /// Reused receive buffer (a 64 KiB allocation per poll is wasteful).
    recv_buf: Vec<u8>,
    /// Peers tracked at most; further addresses are dropped.
    max_peers: usize,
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
            last_seen: HashMap::new(),
            peer_timeout: DEFAULT_PEER_TIMEOUT,
            stats: NetworkStats::default(),
            recv_buf: vec![0u8; 65536],
            max_peers: DEFAULT_MAX_PEERS,
        })
    }

    /// Override the peer cap (tests, small devices).
    pub fn with_max_peers(mut self, max_peers: usize) -> Self {
        self.max_peers = max_peers.max(1);
        self
    }

    /// Override the idle timeout; `Duration::ZERO` disables expiry.
    pub fn with_peer_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.peer_timeout = timeout;
        self
    }

    /// Forget peers that have been silent for longer than the timeout.
    fn expire_idle_peers(&mut self, events: &mut Vec<NetworkEvent>) {
        if self.peer_timeout.is_zero() {
            return;
        }
        let now = std::time::Instant::now();
        let expired: Vec<ConnectionId> = self
            .last_seen
            .iter()
            .filter(|(_, t)| now.duration_since(**t) > self.peer_timeout)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.last_seen.remove(&id);
            self.in_state.remove(&id);
            self.out_seq.remove(&id);
            self.peers.retain(|_, pid| *pid != id);
            events.push(NetworkEvent::Disconnected(id));
        }
    }

    fn peer_id_for(&mut self, addr: SocketAddr) -> Option<ConnectionId> {
        if let Some(id) = self.peers.get(&addr) {
            return Some(*id);
        }
        if self.peers.len() >= self.max_peers {
            return None;
        }
        let id = ConnectionId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.peers.insert(addr, id);
        Some(id)
    }

    fn addr_for(&self, id: ConnectionId) -> Option<SocketAddr> {
        self.peers
            .iter()
            .find(|(_, pid)| **pid == id)
            .map(|(addr, _)| *addr)
    }
}

const SEQ_LEN: usize = 4;

/// Sender sequence numbers wrap at u32, so "newer" means "ahead in the
/// wrapping sense", not numerically greater (RFC 1982 serial arithmetic).
fn seq_is_newer(seq: u32, reference: u32) -> bool {
    let diff = seq.wrapping_sub(reference);
    diff != 0 && diff < (1 << 31)
}

impl Transport for UdpTransport {
    fn poll(&mut self) -> Vec<NetworkEvent> {
        let mut events = Vec::new();
        let mut buf = std::mem::take(&mut self.recv_buf);
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, addr)) => {
                    let is_new = !self.peers.contains_key(&addr);
                    let Some(id) = self.peer_id_for(addr) else {
                        continue; // peer cap reached: untrusted address dropped
                    };
                    if is_new {
                        events.push(NetworkEvent::Connected(id));
                    }
                    // Any traffic (even malformed) keeps the peer alive.
                    self.last_seen.insert(id, std::time::Instant::now());
                    if n < SEQ_LEN {
                        continue; // битый/без конверта пакет — пропускаем
                    }
                    let seq = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                    let state = self.in_state.entry(id).or_insert(PeerIn {
                        expected: 0,
                        seen_any: false,
                    });
                    if state.seen_any && !seq_is_newer(seq, state.expected.wrapping_sub(1)) {
                        continue; // дубликат/устаревший пакет
                    }
                    if state.seen_any {
                        let gap = seq.wrapping_sub(state.expected);
                        // A forged far-ahead seq must not inflate the loss
                        // estimate by billions; count real gaps only.
                        if gap < 4096 {
                            self.stats.lost_estimate += gap as u64;
                        }
                    }
                    state.expected = seq.wrapping_add(1);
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
        self.recv_buf = buf;
        self.expire_idle_peers(&mut events);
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
        self.peer_id_for(resolved)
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

// ---------------------------------------------------------------------------
// RPC layer (request/reply over ConnectionManager data packets)
// ---------------------------------------------------------------------------

/// First payload byte of an RPC call frame (after the manager's own
/// WIRE_DATA byte has been stripped).
pub const WIRE_RPC_CALL: u8 = 0x10;
/// First payload byte of an RPC reply frame.
pub const WIRE_RPC_REPLY: u8 = 0x11;

fn rpc_frame_call(call_id: u32, rpc_id: u16, args: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(7 + args.len());
    out.push(WIRE_RPC_CALL);
    out.extend_from_slice(&call_id.to_le_bytes());
    out.extend_from_slice(&rpc_id.to_le_bytes());
    out.extend_from_slice(args);
    out
}

fn rpc_frame_reply(call_id: u32, ok: bool, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + data.len());
    out.push(WIRE_RPC_REPLY);
    out.extend_from_slice(&call_id.to_le_bytes());
    out.push(u8::from(ok));
    out.extend_from_slice(data);
    out
}

fn rpc_parse_call(payload: &[u8]) -> Option<(u32, u16, &[u8])> {
    if payload.len() < 7 || payload[0] != WIRE_RPC_CALL {
        return None;
    }
    let call_id = u32::from_le_bytes(payload[1..5].try_into().ok()?);
    let rpc_id = u16::from_le_bytes(payload[5..7].try_into().ok()?);
    Some((call_id, rpc_id, &payload[7..]))
}

fn rpc_parse_reply(payload: &[u8]) -> Option<(u32, bool, &[u8])> {
    if payload.len() < 6 || payload[0] != WIRE_RPC_REPLY {
        return None;
    }
    let call_id = u32::from_le_bytes(payload[1..5].try_into().ok()?);
    Some((call_id, payload[5] != 0, &payload[6..]))
}

/// Outcome of dispatching one incoming payload through an [`RpcDispatcher`].
#[derive(Debug)]
pub enum RpcDispatch {
    /// Not an RPC call frame — application packet, pass through.
    NotRpc,
    /// Handler ran (or errored); reply frame to send back to the sender.
    Replied(Vec<u8>),
    /// RPC call for an unregistered id; an error reply was produced.
    UnknownRpc { call_id: u32, rpc_id: u16 },
}

/// RPC handler: sender + raw args → raw reply bytes or an error string
/// (sent back as an error reply, never a panic).
pub type RpcHandler = Box<dyn FnMut(ConnectionId, &[u8]) -> Result<Vec<u8>, String> + Send>;

/// Registry of RPC handlers keyed by u16 rpc id.
#[derive(Default)]
pub struct RpcDispatcher {
    handlers: HashMap<u16, RpcHandler>,
}

impl RpcDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<F>(&mut self, rpc_id: u16, handler: F)
    where
        F: FnMut(ConnectionId, &[u8]) -> Result<Vec<u8>, String> + Send + 'static,
    {
        self.handlers.insert(rpc_id, Box::new(handler));
    }

    pub fn is_registered(&self, rpc_id: u16) -> bool {
        self.handlers.contains_key(&rpc_id)
    }

    pub fn dispatch(&mut self, from: ConnectionId, payload: &[u8]) -> RpcDispatch {
        let Some((call_id, rpc_id, args)) = rpc_parse_call(payload) else {
            return RpcDispatch::NotRpc;
        };
        match self.handlers.get_mut(&rpc_id) {
            Some(handler) => match handler(from, args) {
                Ok(data) => RpcDispatch::Replied(rpc_frame_reply(call_id, true, &data)),
                Err(message) => {
                    RpcDispatch::Replied(rpc_frame_reply(call_id, false, message.as_bytes()))
                }
            },
            None => RpcDispatch::UnknownRpc { call_id, rpc_id },
        }
    }
}

/// Events surfaced by [`RpcEndpoint::poll`].
#[derive(Debug, Clone, PartialEq)]
pub enum RpcEvent {
    Connected(ConnectionId),
    Disconnected(ConnectionId),
    /// Non-RPC application packet (passthrough).
    Packet {
        from: ConnectionId,
        payload: Vec<u8>,
    },
    /// Successful RPC reply for a call this endpoint issued.
    Response {
        call_id: u32,
        payload: Vec<u8>,
    },
    /// Error reply (handler error or no handler on the peer).
    CallError {
        call_id: u32,
        message: String,
    },
    /// Incoming RPC call with no registered handler (error reply sent).
    UnhandledCall {
        from: ConnectionId,
        rpc_id: u16,
    },
}

/// RPC endpoint wrapping a [`ConnectionManager`]: issue calls, register
/// handlers, and poll translated events. Non-RPC data packets pass
/// through untouched, so games can mix RPC with raw streams.
pub struct RpcEndpoint<T: Transport> {
    manager: ConnectionManager<T>,
    dispatcher: RpcDispatcher,
    next_call: u32,
    pending: HashMap<u32, ConnectionId>,
}

impl<T: Transport> RpcEndpoint<T> {
    pub fn new_client(transport: T) -> Self {
        Self {
            manager: ConnectionManager::new_client(transport),
            dispatcher: RpcDispatcher::new(),
            next_call: 1,
            pending: HashMap::new(),
        }
    }

    pub fn new_server(transport: T) -> Self {
        Self {
            manager: ConnectionManager::new_server(transport),
            dispatcher: RpcDispatcher::new(),
            next_call: 1,
            pending: HashMap::new(),
        }
    }

    pub fn manager(&self) -> &ConnectionManager<T> {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut ConnectionManager<T> {
        &mut self.manager
    }

    pub fn connect(&mut self, addr: &str) -> Option<ConnectionId> {
        self.manager.connect(addr)
    }

    pub fn register_handler<F>(&mut self, rpc_id: u16, handler: F)
    where
        F: FnMut(ConnectionId, &[u8]) -> Result<Vec<u8>, String> + Send + 'static,
    {
        self.dispatcher.register(rpc_id, handler);
    }

    /// Send application data (non-RPC passthrough packet).
    pub fn send_data(&mut self, to: Option<ConnectionId>, payload: &[u8]) {
        self.manager.send_data(to, payload);
    }

    /// Issue an RPC call; returns the call id to match the reply against.
    pub fn call(&mut self, to: ConnectionId, rpc_id: u16, args: &[u8]) -> u32 {
        let call_id = self.next_call;
        self.next_call = self.next_call.wrapping_add(1).max(1);
        self.pending.insert(call_id, to);
        let frame = rpc_frame_call(call_id, rpc_id, args);
        self.manager.send_data(Some(to), &frame);
        call_id
    }

    pub fn is_pending(&self, call_id: u32) -> bool {
        self.pending.contains_key(&call_id)
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Poll the transport, dispatch incoming calls (sending replies
    /// immediately), and translate replies/passthrough packets to events.
    pub fn poll(&mut self) -> Vec<RpcEvent> {
        let mut out = Vec::new();
        for event in self.manager.poll() {
            match event {
                NetworkEvent::Connected(id) => out.push(RpcEvent::Connected(id)),
                NetworkEvent::Disconnected(id) => {
                    self.pending.retain(|_, peer| *peer != id);
                    out.push(RpcEvent::Disconnected(id));
                }
                NetworkEvent::Packet { from, payload } => {
                    if let Some((call_id, ok, data)) = rpc_parse_reply(&payload) {
                        self.pending.remove(&call_id);
                        if ok {
                            out.push(RpcEvent::Response {
                                call_id,
                                payload: data.to_vec(),
                            });
                        } else {
                            out.push(RpcEvent::CallError {
                                call_id,
                                message: String::from_utf8_lossy(data).into_owned(),
                            });
                        }
                        continue;
                    }
                    match self.dispatcher.dispatch(from, &payload) {
                        RpcDispatch::NotRpc => out.push(RpcEvent::Packet { from, payload }),
                        RpcDispatch::Replied(frame) => {
                            self.manager.send_data(Some(from), &frame);
                        }
                        RpcDispatch::UnknownRpc { call_id, rpc_id } => {
                            let frame = rpc_frame_reply(
                                call_id,
                                false,
                                format!("unknown rpc id {rpc_id}").as_bytes(),
                            );
                            self.manager.send_data(Some(from), &frame);
                            out.push(RpcEvent::UnhandledCall { from, rpc_id });
                        }
                    }
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Snapshot replication (server-authoritative entity/component bytes)
// ---------------------------------------------------------------------------

/// One replicated entity: component id → opaque serialized bytes
/// (games produce/consume these via `ferrum-serialization` or their own
/// codec; Core deliberately stays byte-oriented).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplicatedEntity {
    pub components: HashMap<u32, Vec<u8>>,
}

/// Full replica state at some tick (server builds it, client applies
/// snapshots into its copy).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplicaState {
    pub tick: u64,
    pub entities: HashMap<u32, ReplicatedEntity>,
}

impl ReplicaState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_component(&mut self, entity: u32, component: u32, bytes: Vec<u8>) {
        self.entities
            .entry(entity)
            .or_default()
            .components
            .insert(component, bytes);
    }

    pub fn remove_component(&mut self, entity: u32, component: u32) -> bool {
        self.entities
            .get_mut(&entity)
            .and_then(|e| e.components.remove(&component))
            .is_some()
    }

    pub fn remove_entity(&mut self, entity: u32) -> bool {
        self.entities.remove(&entity).is_some()
    }

    pub fn component(&self, entity: u32, component: u32) -> Option<&[u8]> {
        self.entities
            .get(&entity)
            .and_then(|e| e.components.get(&component))
            .map(Vec::as_slice)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NetSpawn {
    pub entity: u32,
    /// (component id, bytes), sorted by component id.
    pub components: Vec<(u32, Vec<u8>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NetUpdate {
    pub entity: u32,
    /// Changed/new (component id, bytes), sorted by component id.
    pub components: Vec<(u32, Vec<u8>)>,
    /// Component ids removed since the previous snapshot, sorted.
    pub removed_components: Vec<u32>,
}

/// Tick-stamped delta between two replica states.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub tick: u64,
    pub spawns: Vec<NetSpawn>,
    pub updates: Vec<NetUpdate>,
    /// Sorted entity ids present in `prev` but gone in `next`.
    pub despawns: Vec<u32>,
}

fn sorted_components(entity: &ReplicatedEntity) -> Vec<(u32, Vec<u8>)> {
    let mut comps: Vec<(u32, Vec<u8>)> = entity
        .components
        .iter()
        .map(|(id, b)| (*id, b.clone()))
        .collect();
    comps.sort_by_key(|(id, _)| *id);
    comps
}

/// Compute the delta that turns `prev` into `next` at `tick`. Entity and
/// component ordering in the result is sorted (deterministic bytes).
pub fn diff_snapshots(prev: &ReplicaState, next: &ReplicaState, tick: u64) -> Snapshot {
    let mut spawns = Vec::new();
    let mut updates = Vec::new();
    let mut despawns = Vec::new();
    for (id, entity) in &next.entities {
        match prev.entities.get(id) {
            None => spawns.push(NetSpawn {
                entity: *id,
                components: sorted_components(entity),
            }),
            Some(old) => {
                let mut changed: Vec<(u32, Vec<u8>)> = entity
                    .components
                    .iter()
                    .filter(|(cid, bytes)| old.components.get(*cid) != Some(*bytes))
                    .map(|(cid, bytes)| (*cid, bytes.clone()))
                    .collect();
                changed.sort_by_key(|(cid, _)| *cid);
                let mut removed: Vec<u32> = old
                    .components
                    .keys()
                    .filter(|cid| !entity.components.contains_key(*cid))
                    .copied()
                    .collect();
                removed.sort_unstable();
                if !changed.is_empty() || !removed.is_empty() {
                    updates.push(NetUpdate {
                        entity: *id,
                        components: changed,
                        removed_components: removed,
                    });
                }
            }
        }
    }
    for id in prev.entities.keys() {
        if !next.entities.contains_key(id) {
            despawns.push(*id);
        }
    }
    spawns.sort_by_key(|s| s.entity);
    updates.sort_by_key(|u| u.entity);
    despawns.sort_unstable();
    Snapshot {
        tick,
        spawns,
        updates,
        despawns,
    }
}

/// Apply a snapshot onto a replica state (spawn replaces wholesale,
/// update patches listed components/removals, despawn removes).
pub fn apply_snapshot(state: &mut ReplicaState, snapshot: &Snapshot) {
    state.tick = snapshot.tick;
    for id in &snapshot.despawns {
        state.entities.remove(id);
    }
    for spawn in &snapshot.spawns {
        let mut entity = ReplicatedEntity::default();
        for (cid, bytes) in &spawn.components {
            entity.components.insert(*cid, bytes.clone());
        }
        state.entities.insert(spawn.entity, entity);
    }
    for update in &snapshot.updates {
        let entity = state.entities.entry(update.entity).or_default();
        for cid in &update.removed_components {
            entity.components.remove(cid);
        }
        for (cid, bytes) in &update.components {
            entity.components.insert(*cid, bytes.clone());
        }
    }
}

/// Encode a snapshot as little-endian binary (u64 tick, then three
/// count-prefixed sections). Decoding is bounds-checked.
pub fn encode_snapshot(snapshot: &Snapshot) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&snapshot.tick.to_le_bytes());
    let write_components = |out: &mut Vec<u8>, comps: &[(u32, Vec<u8>)]| {
        out.extend_from_slice(&(comps.len() as u32).to_le_bytes());
        for (cid, bytes) in comps {
            out.extend_from_slice(&cid.to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
    };
    out.extend_from_slice(&(snapshot.spawns.len() as u32).to_le_bytes());
    for spawn in &snapshot.spawns {
        out.extend_from_slice(&spawn.entity.to_le_bytes());
        write_components(&mut out, &spawn.components);
    }
    out.extend_from_slice(&(snapshot.updates.len() as u32).to_le_bytes());
    for update in &snapshot.updates {
        out.extend_from_slice(&update.entity.to_le_bytes());
        write_components(&mut out, &update.components);
        out.extend_from_slice(&(update.removed_components.len() as u32).to_le_bytes());
        for cid in &update.removed_components {
            out.extend_from_slice(&cid.to_le_bytes());
        }
    }
    out.extend_from_slice(&(snapshot.despawns.len() as u32).to_le_bytes());
    for id in &snapshot.despawns {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

struct SnapshotCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> SnapshotCursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "snapshot size overflow".to_string())?;
        if end > self.buf.len() {
            return Err("snapshot truncated".into());
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn components(&mut self) -> Result<Vec<(u32, Vec<u8>)>, String> {
        let count = self.u32()? as usize;
        let mut out = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            let cid = self.u32()?;
            let len = self.u32()? as usize;
            out.push((cid, self.take(len)?.to_vec()));
        }
        Ok(out)
    }
}

/// Decode a snapshot produced by [`encode_snapshot`]; trailing bytes are
/// rejected.
pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, String> {
    let mut cur = SnapshotCursor { buf: bytes, pos: 0 };
    let tick = cur.u64()?;
    let spawn_count = cur.u32()? as usize;
    let mut spawns = Vec::with_capacity(spawn_count.min(1 << 16));
    for _ in 0..spawn_count {
        let entity = cur.u32()?;
        spawns.push(NetSpawn {
            entity,
            components: cur.components()?,
        });
    }
    let update_count = cur.u32()? as usize;
    let mut updates = Vec::with_capacity(update_count.min(1 << 16));
    for _ in 0..update_count {
        let entity = cur.u32()?;
        let components = cur.components()?;
        let removed_count = cur.u32()? as usize;
        let mut removed_components = Vec::with_capacity(removed_count.min(1 << 16));
        for _ in 0..removed_count {
            removed_components.push(cur.u32()?);
        }
        updates.push(NetUpdate {
            entity,
            components,
            removed_components,
        });
    }
    let despawn_count = cur.u32()? as usize;
    let mut despawns = Vec::with_capacity(despawn_count.min(1 << 16));
    for _ in 0..despawn_count {
        despawns.push(cur.u32()?);
    }
    if cur.pos != bytes.len() {
        return Err("snapshot has trailing bytes".into());
    }
    Ok(Snapshot {
        tick,
        spawns,
        updates,
        despawns,
    })
}

// ---------------------------------------------------------------------------
// Client-side prediction with server reconciliation
// ---------------------------------------------------------------------------

/// Generic client predictor: replays unconfirmed inputs on top of the
/// latest server-confirmed state. `apply(state, input_payload) -> state`
/// is supplied by the game (deterministic simulation step); inputs are
/// opaque byte payloads tagged with monotonically increasing ticks.
#[derive(Debug, Clone, PartialEq)]
pub struct Predictor<S: Clone + PartialEq> {
    confirmed: S,
    confirmed_tick: u64,
    predicted: S,
    pending: VecDeque<(u64, Vec<u8>)>,
    snapshots: VecDeque<(u64, S)>,
}

impl<S: Clone + PartialEq> Predictor<S> {
    pub fn new(initial: S) -> Self {
        Self {
            confirmed_tick: 0,
            confirmed: initial.clone(),
            predicted: initial,
            pending: VecDeque::new(),
            snapshots: VecDeque::new(),
        }
    }

    pub fn predicted(&self) -> &S {
        &self.predicted
    }

    pub fn confirmed(&self) -> &S {
        &self.confirmed
    }

    pub fn confirmed_tick(&self) -> u64 {
        self.confirmed_tick
    }

    /// Unconfirmed inputs still awaiting server acknowledgement.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Predicted state right after input `tick` was applied, if retained.
    pub fn snapshot_at(&self, tick: u64) -> Option<&S> {
        self.snapshots
            .iter()
            .find(|(t, _)| *t == tick)
            .map(|(_, s)| s)
    }

    /// Apply a local input immediately (client prediction) and queue it
    /// for reconciliation.
    pub fn push_input(&mut self, tick: u64, payload: Vec<u8>, apply: &dyn Fn(&S, &[u8]) -> S) {
        self.predicted = apply(&self.predicted, &payload);
        self.pending.push_back((tick, payload));
        self.snapshots.push_back((tick, self.predicted.clone()));
    }

    /// Reconcile with an authoritative server state at `server_tick`:
    /// inputs up to that tick are dropped, the rest are replayed on top
    /// of `server_state`. Returns true when the predicted state changed
    /// (a visible correction). Stale reconciliations (tick not newer
    /// than the current confirmed tick) are ignored.
    pub fn reconcile(
        &mut self,
        server_tick: u64,
        server_state: S,
        apply: &dyn Fn(&S, &[u8]) -> S,
    ) -> bool {
        if server_tick < self.confirmed_tick {
            return false;
        }
        let before = self.predicted.clone();
        self.confirmed = server_state;
        self.confirmed_tick = server_tick;
        while self
            .pending
            .front()
            .is_some_and(|(tick, _)| *tick <= server_tick)
        {
            self.pending.pop_front();
        }
        self.snapshots.clear();
        self.predicted = self.confirmed.clone();
        for (tick, payload) in &self.pending {
            self.predicted = apply(&self.predicted, payload);
            self.snapshots.push_back((*tick, self.predicted.clone()));
        }
        self.predicted != before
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
    fn seq_comparison_wraps_like_the_sender() {
        // Normal progress.
        assert!(seq_is_newer(5, 4));
        assert!(!seq_is_newer(4, 4));
        assert!(!seq_is_newer(3, 4));
        // Across the u32 wrap: 0 comes right after u32::MAX.
        assert!(seq_is_newer(0, u32::MAX));
        assert!(seq_is_newer(2, u32::MAX - 1));
        assert!(!seq_is_newer(u32::MAX, 0));
        // A far-future forged seq is treated as old, not as a huge jump.
        assert!(!seq_is_newer(1 << 31, 0));
    }

    #[test]
    fn udp_peer_survives_sequence_wrap() {
        // Drive the receive path across the wrap by sending a hand-made
        // envelope: seq = u32::MAX then seq = 0 must both be accepted.
        let mut receiver = UdpTransport::bind("127.0.0.1:0").unwrap();
        let recv_addr = receiver.local_addr().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let envelope = |seq: u32, body: &[u8]| {
            let mut packet = seq.to_le_bytes().to_vec();
            packet.extend_from_slice(body);
            packet
        };
        let mut accepted: Vec<Vec<u8>> = Vec::new();
        for seq in [u32::MAX - 1, u32::MAX, 0, 1] {
            sender.send_to(&envelope(seq, b"x"), recv_addr).unwrap();
            pump_until(|| {
                let mut progressed = false;
                for ev in receiver.poll() {
                    if let NetworkEvent::Packet { payload, .. } = ev {
                        accepted.push(payload);
                        progressed = true;
                    }
                }
                progressed
            });
        }
        assert_eq!(accepted.len(), 4, "all packets across the wrap");
        assert_eq!(receiver.stats().lost_estimate, 0, "no fake loss at wrap");
    }

    #[test]
    fn forged_far_ahead_seq_does_not_inflate_loss() {
        let mut receiver = UdpTransport::bind("127.0.0.1:0").unwrap();
        let recv_addr = receiver.local_addr().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut packet = 10u32.to_le_bytes().to_vec();
        packet.push(b'a');
        sender.send_to(&packet, recv_addr).unwrap();
        pump_until(|| !receiver.poll().is_empty());
        // Untrusted peer claims seq 0xBFFFFFFF: treated as old, dropped.
        packet = 0xBFFF_FFFFu32.to_le_bytes().to_vec();
        packet.push(b'b');
        sender.send_to(&packet, recv_addr).unwrap();
        // A legitimate next packet still arrives and proves the forged one
        // was drained (not queued forever) and cost nothing.
        packet = 11u32.to_le_bytes().to_vec();
        packet.push(b'c');
        sender.send_to(&packet, recv_addr).unwrap();
        let mut saw_legit = false;
        pump_until(|| {
            for ev in receiver.poll() {
                if let NetworkEvent::Packet { payload, .. } = ev {
                    if payload == b"c" {
                        saw_legit = true;
                        return true;
                    }
                }
            }
            false
        });
        assert!(saw_legit);
        assert_eq!(receiver.stats().lost_estimate, 0);
    }

    #[test]
    fn peer_cap_bounds_spoofed_addresses() {
        let mut receiver = UdpTransport::bind("127.0.0.1:0").unwrap().with_max_peers(2);
        let recv_addr = receiver.local_addr().unwrap();
        let senders: Vec<UdpSocket> = (0..3)
            .map(|_| {
                let s = UdpSocket::bind("127.0.0.1:0").unwrap();
                s.send_to(&[0u8, 0, 0, 0, b'x'], recv_addr).unwrap();
                s
            })
            .collect();
        pump_until(|| !receiver.poll().is_empty());
        assert_eq!(receiver.stats().peers, 2, "third address must be dropped");
        // A tracked peer keeps working after the cap is reached.
        senders[0]
            .send_to(&[1u8, 0, 0, 0, b'y'], recv_addr)
            .unwrap();
        let mut got = false;
        pump_until(|| {
            for ev in receiver.poll() {
                if let NetworkEvent::Packet { payload, .. } = ev {
                    if payload == b"y" {
                        got = true;
                    }
                }
            }
            got
        });
    }

    #[test]
    fn idle_peers_expire() {
        let mut receiver = UdpTransport::bind("127.0.0.1:0")
            .unwrap()
            .with_peer_timeout(std::time::Duration::from_millis(5));
        let recv_addr = receiver.local_addr().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&[0u8, 0, 0, 0, b'x'], recv_addr).unwrap();
        pump_until(|| !receiver.poll().is_empty());
        assert_eq!(receiver.stats().peers, 1);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let events = receiver.poll();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, NetworkEvent::Disconnected(_))),
            "{events:?}"
        );
        assert_eq!(receiver.stats().peers, 0);
        // A peer that keeps talking stays.
        let sender2 = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender2.send_to(&[0u8, 0, 0, 0, b'y'], recv_addr).unwrap();
        pump_until(|| !receiver.poll().is_empty());
        assert_eq!(receiver.stats().peers, 1);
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

    #[test]
    fn rpc_call_reply_and_unknown_id_over_loopback() {
        let server_transport = UdpTransport::bind("127.0.0.1:0").unwrap();
        let server_addr = server_transport.local_addr().unwrap().to_string();
        let mut server = RpcEndpoint::new_server(server_transport);
        server.register_handler(7, |_from, args| {
            let mut reversed: Vec<u8> = args.iter().rev().copied().collect();
            reversed.extend_from_slice(b"!");
            Ok(reversed)
        });
        let mut client = RpcEndpoint::new_client(UdpTransport::bind("127.0.0.1:0").unwrap());
        client.connect(&server_addr);

        let mut client_conn: Option<ConnectionId> = None;
        pump_until(|| {
            for ev in client.poll() {
                if let RpcEvent::Connected(id) = ev {
                    client_conn = Some(id);
                }
            }
            let _ = server.poll();
            client_conn.is_some()
        });
        let server_logical = client_conn.unwrap();

        let call_id = client.call(server_logical, 7, b"ping");
        assert!(client.is_pending(call_id));
        let mut response: Option<Vec<u8>> = None;
        pump_until(|| {
            let _ = server.poll();
            for ev in client.poll() {
                if let RpcEvent::Response {
                    call_id: id,
                    payload,
                } = ev
                {
                    assert_eq!(id, call_id);
                    response = Some(payload);
                    return true;
                }
            }
            false
        });
        assert_eq!(response.as_deref(), Some(b"gnip!".as_slice()));
        assert!(!client.is_pending(call_id));

        // Unknown rpc id -> error reply, not a hang.
        let bad_call = client.call(server_logical, 99, b"x");
        let mut error: Option<String> = None;
        pump_until(|| {
            let _ = server.poll();
            for ev in client.poll() {
                if let RpcEvent::CallError {
                    call_id: id,
                    message,
                } = ev
                {
                    assert_eq!(id, bad_call);
                    error = Some(message);
                    return true;
                }
            }
            false
        });
        assert!(error.unwrap().contains("unknown rpc"));
        assert_eq!(client.pending_count(), 0);
    }

    #[test]
    fn replication_diff_apply_and_codec_roundtrip() {
        let mut prev = ReplicaState::new();
        prev.set_component(1, 10, b"a".to_vec());
        prev.set_component(2, 10, b"keep".to_vec());
        prev.set_component(3, 10, b"gone".to_vec());
        prev.set_component(3, 11, b"gone-too".to_vec());

        let mut next = prev.clone();
        next.set_component(1, 10, b"b".to_vec()); // changed
        next.set_component(1, 12, b"new".to_vec()); // added component
        next.remove_component(2, 10); // removed component
        next.remove_entity(3); // despawn
        next.set_component(4, 10, b"spawn".to_vec()); // spawn

        let snapshot = diff_snapshots(&prev, &next, 42);
        assert_eq!(snapshot.tick, 42);
        assert_eq!(snapshot.despawns, vec![3]);
        assert_eq!(snapshot.spawns.len(), 1);
        assert_eq!(snapshot.spawns[0].entity, 4);
        let upd1 = snapshot.updates.iter().find(|u| u.entity == 1).unwrap();
        assert_eq!(upd1.components.len(), 2);
        let upd2 = snapshot.updates.iter().find(|u| u.entity == 2).unwrap();
        assert_eq!(upd2.removed_components, vec![10]);

        // Codec roundtrip preserves the delta exactly.
        let bytes = encode_snapshot(&snapshot);
        assert_eq!(decode_snapshot(&bytes).unwrap(), snapshot);
        assert!(decode_snapshot(&bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode_snapshot(&trailing).is_err());

        // Applying the diff to prev reproduces next (modulo tick field).
        let mut applied = prev.clone();
        apply_snapshot(&mut applied, &snapshot);
        assert_eq!(applied.tick, 42);
        next.tick = 42;
        assert_eq!(applied, next);
    }

    #[test]
    fn predictor_replays_unconfirmed_inputs_on_reconcile() {
        // Toy state: f32 position; input payload byte = dx to add.
        let apply =
            |state: &f32, payload: &[u8]| state + payload.first().copied().unwrap_or(0) as f32;
        let mut predictor = Predictor::new(0.0f32);
        predictor.push_input(1, vec![2], &apply);
        predictor.push_input(2, vec![3], &apply);
        assert_eq!(*predictor.predicted(), 5.0);
        assert_eq!(predictor.snapshot_at(1), Some(&2.0));
        assert_eq!(predictor.pending_count(), 2);

        // Server confirmed tick 1 but at position 10 (extra knockback):
        // replay input 2 (+3) on top -> 13, correction reported.
        assert!(predictor.reconcile(1, 10.0, &apply));
        assert_eq!(*predictor.predicted(), 13.0);
        assert_eq!(*predictor.confirmed(), 10.0);
        assert_eq!(predictor.confirmed_tick(), 1);
        assert_eq!(predictor.pending_count(), 1);
        assert_eq!(predictor.snapshot_at(1), None, "confirmed inputs dropped");

        // Stale reconciliation ignored.
        assert!(!predictor.reconcile(0, 999.0, &apply));
        assert_eq!(*predictor.predicted(), 13.0);

        // Clean confirmation with identical replay -> no correction.
        assert!(!predictor.reconcile(2, 13.0, &apply));
        assert_eq!(predictor.pending_count(), 0);
    }
}
