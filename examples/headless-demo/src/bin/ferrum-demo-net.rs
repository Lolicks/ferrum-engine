//! ferrum-demo-net — deterministic loopback networking slice.
//!
//! One process, two UDP transports on 127.0.0.1: handshake through
//! `ConnectionManager`, an RPC call/reply round trip (plus unknown-id
//! error), snapshot replication diff/apply with codec round-trip, and
//! client prediction with server reconciliation. Assertion failures
//! exit non-zero (CI gate).
//!
//! Run: cargo run --bin ferrum-demo-net -p ferrum-example-headless

use std::time::{Duration, Instant};

use ferrum_core::network::{
    ConnectionId, Predictor, ReplicaState, RpcEndpoint, RpcEvent, Transport, UdpTransport,
    apply_snapshot, decode_snapshot, diff_snapshots, encode_snapshot,
};

fn pump_until<F: FnMut() -> bool>(mut cond: F, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("demo_net: timed out waiting for {what}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // --- RPC over loopback -------------------------------------------------
    let server_transport = UdpTransport::bind("127.0.0.1:0")?;
    let server_addr = server_transport
        .local_addr()
        .expect("server addr")
        .to_string();
    let mut server = RpcEndpoint::new_server(server_transport);
    // rpc 7: reverse the argument bytes and append '!'.
    server.register_handler(7, |_from, args| {
        let mut reversed: Vec<u8> = args.iter().rev().copied().collect();
        reversed.push(b'!');
        Ok(reversed)
    });
    let mut client = RpcEndpoint::new_client(UdpTransport::bind("127.0.0.1:0")?);
    client.connect(&server_addr);

    let mut client_conn: Option<ConnectionId> = None;
    pump_until(
        || {
            for ev in client.poll() {
                if let RpcEvent::Connected(id) = ev {
                    client_conn = Some(id);
                }
            }
            let _ = server.poll();
            client_conn.is_some()
        },
        "handshake",
    );
    let server_logical = client_conn.expect("client logical id");

    let call_id = client.call(server_logical, 7, b"ping");
    let mut response: Option<Vec<u8>> = None;
    pump_until(
        || {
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
        },
        "rpc reply",
    );
    assert_eq!(response.as_deref(), Some(b"gnip!".as_slice()));

    let bad_call = client.call(server_logical, 99, b"x");
    let mut error: Option<String> = None;
    pump_until(
        || {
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
        },
        "rpc error reply",
    );
    assert!(error.expect("rpc error").contains("unknown rpc"));
    println!("demo_net: rpc OK (echo + unknown-id error)");

    // --- Snapshot replication ---------------------------------------------
    let mut prev = ReplicaState::new();
    prev.set_component(1, 10, b"a".to_vec());
    prev.set_component(2, 10, b"keep".to_vec());
    prev.set_component(3, 10, b"gone".to_vec());
    let mut next = prev.clone();
    next.set_component(1, 10, b"b".to_vec());
    next.remove_entity(3);
    next.set_component(4, 10, b"spawn".to_vec());

    let snapshot = diff_snapshots(&prev, &next, 42);
    let decoded = decode_snapshot(&encode_snapshot(&snapshot))?;
    assert_eq!(decoded, snapshot);
    let mut applied = prev.clone();
    apply_snapshot(&mut applied, &decoded);
    next.tick = 42;
    assert_eq!(applied, next);
    println!("demo_net: replication OK (tick 42, 1 spawn / 1 update / 1 despawn)");

    // --- Prediction + reconciliation ---------------------------------------
    let apply = |state: &f32, payload: &[u8]| state + payload.first().copied().unwrap_or(0) as f32;
    let mut predictor = Predictor::new(0.0f32);
    predictor.push_input(1, vec![2], &apply);
    predictor.push_input(2, vec![3], &apply);
    assert_eq!(*predictor.predicted(), 5.0);
    // Server confirms tick 1 at x=10 (knockback); replay input 2 (+3).
    assert!(predictor.reconcile(1, 10.0, &apply), "correction expected");
    assert_eq!(*predictor.predicted(), 13.0);
    assert_eq!(predictor.pending_count(), 1);
    println!("demo_net: prediction OK (predicted corrected to 13.0)");

    println!("demo_net: OK");
    Ok(())
}
