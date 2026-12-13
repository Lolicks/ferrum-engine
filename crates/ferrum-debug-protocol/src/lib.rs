//! Debug protocol server (stage 10): plain HTTP/JSON over TCP on localhost.
//!
//! Routes:
//! - `GET  /state`      — world state JSON from [`DebugSource::state_json`]
//! - `GET  /stats`      — [`EngineStats`] as JSON
//! - `POST /command`    — JSON command body dispatched to the source
//! - `GET  /screenshot` — PNG bytes, or 501 when the source has none
//!
//! Deliberately dependency-light (std threads + serde_json): the protocol
//! must work inside a running game process without an async runtime.
//! The `engine-mcp` binary proxies MCP tool calls onto these routes.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use ferrum_alloc::TrackingAllocator;
use serde_json::{Value, json};

/// Performance counters exposed at `/stats`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineStats {
    pub frame_time_ms: f64,
    /// Exponentially averaged CPU time per frame, milliseconds.
    pub cpu_ms_avg: f64,
    pub draw_calls: u64,
    pub vertices_drawn: u64,
    pub frames: u64,
    pub entities: u64,
    pub allocations: u64,
    pub live_bytes: i64,
    pub gpu_time_ms: Option<f64>,
}

impl EngineStats {
    pub fn to_json(&self) -> Value {
        json!({
            "frame_time_ms": self.frame_time_ms,
            "cpu_ms_avg": self.cpu_ms_avg,
            "draw_calls": self.draw_calls,
            "vertices_drawn": self.vertices_drawn,
            "frames": self.frames,
            "entities": self.entities,
            "allocations": self.allocations,
            "live_bytes": self.live_bytes,
            "gpu_time_ms": self.gpu_time_ms,
        })
    }
}

/// Application-provided state behind the protocol.
pub trait DebugSource: Send + Sync {
    fn state_json(&self) -> String;
    fn stats(&self) -> EngineStats;
    /// Execute a command body (JSON text). Ok(text) is returned as-is when
    /// it parses as JSON, wrapped in {"result": ...} otherwise.
    fn command(&self, body: &str) -> Result<String, String>;
    fn screenshot_png(&self) -> Option<Vec<u8>>;
}

struct StaticState {
    entities: u64,
    frames: u64,
    draw_calls: u64,
    inputs: u64,
    components_set: u64,
    last_component: Value,
    last_input: Value,
}

/// Default in-process source (demo/tests/headless runs): a small simulated
/// world whose counters commands mutate.
pub struct StaticSource {
    state: Mutex<StaticState>,
    allocator: Option<&'static TrackingAllocator>,
}

/// `Arc<T>` делегирует DebugSource — удобно для источников, разделяемых
/// между игровым циклом и серверным потоком.
impl<T: DebugSource + ?Sized> DebugSource for Arc<T> {
    fn state_json(&self) -> String {
        (**self).state_json()
    }
    fn stats(&self) -> EngineStats {
        (**self).stats()
    }
    fn command(&self, body: &str) -> Result<String, String> {
        (**self).command(body)
    }
    fn screenshot_png(&self) -> Option<Vec<u8>> {
        (**self).screenshot_png()
    }
}

impl Default for StaticSource {
    fn default() -> Self {
        Self::new()
    }
}

impl StaticSource {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StaticState {
                entities: 0,
                frames: 0,
                draw_calls: 0,
                inputs: 0,
                components_set: 0,
                last_component: Value::Null,
                last_input: Value::Null,
            }),
            allocator: None,
        }
    }

    /// Attach the process-wide tracking allocator (the same static installed
    /// via `#[global_allocator]` in the binary root) so `/stats` reports
    /// real allocation counts.
    pub fn with_allocator(mut self, allocator: &'static TrackingAllocator) -> Self {
        self.allocator = Some(allocator);
        self
    }
}

impl DebugSource for StaticSource {
    fn state_json(&self) -> String {
        let st = self.state.lock().unwrap();
        json!({
            "entities": st.entities,
            "frames": st.frames,
            "draw_calls": st.draw_calls,
            "inputs": st.inputs,
            "components_set": st.components_set,
            "last_component": st.last_component,
            "last_input": st.last_input,
        })
        .to_string()
    }

    fn stats(&self) -> EngineStats {
        let st = self.state.lock().unwrap();
        let (allocations, live_bytes) = match &self.allocator {
            Some(a) => (a.allocations() as u64, a.live_bytes()),
            None => (0, 0),
        };
        EngineStats {
            frame_time_ms: 0.0,
            cpu_ms_avg: 0.0,
            draw_calls: st.draw_calls,
            vertices_drawn: 0,
            frames: st.frames,
            entities: st.entities,
            allocations,
            live_bytes,
            gpu_time_ms: None,
        }
    }

    fn command(&self, body: &str) -> Result<String, String> {
        let value: Value =
            serde_json::from_str(body).map_err(|e| format!("invalid command JSON: {e}"))?;
        let action = value
            .get("action")
            .and_then(|a| a.as_str())
            .ok_or_else(|| "command missing string field \"action\"".to_string())?;
        let mut st = self.state.lock().unwrap();
        let result = match action {
            "spawn_entity" => {
                st.entities += 1;
                json!({"ok": true, "action": action, "entities": st.entities})
            }
            "despawn_entity" => {
                st.entities = st.entities.saturating_sub(1);
                json!({"ok": true, "action": action, "entities": st.entities})
            }
            "set_component" => {
                st.components_set += 1;
                st.last_component = value.get("component").cloned().unwrap_or(Value::Null);
                json!({"ok": true, "action": action, "components_set": st.components_set})
            }
            "inject_input" => {
                st.inputs += 1;
                st.last_input = value.get("input").cloned().unwrap_or(Value::Null);
                json!({"ok": true, "action": action, "inputs": st.inputs})
            }
            "step_frame" => {
                st.frames += 1;
                st.draw_calls += 2;
                json!({"ok": true, "action": action, "frames": st.frames})
            }
            "run_benchmark" => {
                // Точка расширения для настоящего движка: запуск замеров
                // внутри процесса. Статический источник отчитывается как
                // принятый; MCP-инструмент run_benchmark дополнительно
                // умеет гонять criterion на стороне хоста.
                let name = value
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("ecs_iteration");
                json!({
                    "ok": true,
                    "action": action,
                    "benchmark": name,
                    "status": "accepted_by_static_source",
                    "note": "StaticSource does not measure; attach a real source or use the MCP-side criterion runner",
                })
            }
            other => {
                return Err(format!("unknown action \"{other}\""));
            }
        };
        Ok(result.to_string())
    }

    fn screenshot_png(&self) -> Option<Vec<u8>> {
        Some(make_solid_png(4, 4, [32, 128, 255, 255]))
    }
}

// ---------------------------------------------------------------------------
// HTTP-сервер (std only)
// ---------------------------------------------------------------------------

/// Запустить сервер на `addr` (порт 0 разрешён) в detached-потоке.
/// Возвращает фактический адрес прослушивания и handle потока.
pub fn start<S: DebugSource + 'static>(
    source: S,
    addr: &str,
) -> std::io::Result<(std::net::SocketAddr, std::thread::JoinHandle<()>)> {
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    let source = Arc::new(source);
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let src = Arc::clone(&source);
                    std::thread::spawn(move || handle_connection(stream, src));
                }
                Err(_) => continue,
            }
        }
    });
    Ok((local, handle))
}

fn handle_connection(mut stream: TcpStream, source: Arc<dyn DebugSource>) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    // --- заголовки ---
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut content_length = 0usize;
    let mut header_bytes = request_line.len();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                header_bytes += line.len();
                if header_bytes > 64 * 1024 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                let lower = line.to_lowercase();
                if let Some(rest) = lower.strip_prefix("content-length:") {
                    content_length = rest.trim().parse().unwrap_or(0);
                }
            }
            Err(_) => break,
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    // Content-Length is client-controlled: cap the body so a huge header
    // cannot make the debug server allocate gigabytes.
    const MAX_BODY: usize = 1024 * 1024;
    let mut body = String::new();
    if content_length > MAX_BODY {
        return;
    }
    if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        if reader.read_exact(&mut buf).is_ok() {
            body = String::from_utf8_lossy(&buf).into_owned();
        }
    }

    let (status, reason, content_type, payload): (u16, &str, &str, Vec<u8>) = match (method, path) {
        ("GET", "/state") => (
            200,
            "OK",
            "application/json",
            source.state_json().into_bytes(),
        ),
        ("GET", "/stats") => (
            200,
            "OK",
            "application/json",
            source.stats().to_json().to_string().into_bytes(),
        ),
        ("POST", "/command") => match source.command(&body) {
            Ok(result) => {
                let payload = serde_json::from_str::<Value>(&result)
                    .unwrap_or_else(|_| json!({"result": result}));
                (
                    200,
                    "OK",
                    "application/json",
                    payload.to_string().into_bytes(),
                )
            }
            Err(e) => (
                400,
                "Bad Request",
                "application/json",
                json!({"error": e}).to_string().into_bytes(),
            ),
        },
        ("GET", "/screenshot") => match source.screenshot_png() {
            Some(png) => (200, "OK", "image/png", png),
            None => (
                501,
                "Not Implemented",
                "application/json",
                json!({"error": "screenshot unavailable"})
                    .to_string()
                    .into_bytes(),
            ),
        },
        _ => (
            404,
            "Not Found",
            "application/json",
            json!({"error": "not found", "method": method, "path": path})
                .to_string()
                .into_bytes(),
        ),
    };

    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&payload);
    let _ = stream.flush();
}

// ---------------------------------------------------------------------------
// Минимальный PNG-энкодер (stored zlib-блоки, без зависимостей)
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Solid-color RGBA PNG (used by the static source's screenshot).
pub fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut raw: Vec<u8> = Vec::with_capacity((1 + width as usize * 4) * height as usize);
    for _ in 0..height {
        raw.extend_from_slice(&[0]); // filter: none
        for _ in 0..width {
            raw.extend_from_slice(&rgba);
        }
    }
    // zlib: заголовок + stored-блоки + adler32
    let mut zlib: Vec<u8> = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    if chunks.peek().is_none() {
        zlib.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        zlib.push(if last { 1 } else { 0 });
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = vec![137u8, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &zlib);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(addr: std::net::SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn huge_content_length_is_rejected_without_allocating() {
        let (addr, _handle) = start(StaticSource::new(), "127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"POST /command HTTP/1.1\r\nContent-Length: 4294967295\r\n\r\n")
            .unwrap();
        // The server drops the connection instead of allocating 4 GiB;
        // the process must stay alive and serve the next request.
        let mut resp = Vec::new();
        let _ = stream.read_to_end(&mut resp);
        let stats = http(addr, "GET /stats HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(stats.contains("HTTP/1.1 200"), "{stats}");
    }

    #[test]
    fn serves_state_stats_command_and_screenshot() {
        let (addr, _handle) = start(StaticSource::new(), "127.0.0.1:0").unwrap();

        let stats = http(addr, "GET /stats HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(stats.contains("HTTP/1.1 200"), "{stats}");
        assert!(stats.contains("\"draw_calls\""), "{stats}");
        assert!(stats.contains("\"cpu_ms_avg\""), "{stats}");
        assert!(stats.contains("\"vertices_drawn\""), "{stats}");

        let spawn_body = r#"{"action":"spawn_entity"}"#;
        let req = format!(
            "POST /command HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            spawn_body.len(),
            spawn_body
        );
        let spawned = http(addr, &req);
        assert!(spawned.contains("\"entities\":1"), "{spawned}");

        let state = http(addr, "GET /state HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(state.contains("\"entities\":1"), "{state}");

        // Screenshot: после заголовков должны идти сигнатура PNG.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /screenshot HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(&raw[split..split + 8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn unknown_route_and_action_are_errors() {
        let (addr, _handle) = start(StaticSource::new(), "127.0.0.1:0").unwrap();
        let missing = http(addr, "GET /nope HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(missing.contains("404"), "{missing}");
        let bad_body = r#"{"action":"explode"}"#;
        let req = format!(
            "POST /command HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            bad_body.len(),
            bad_body
        );
        let resp = http(addr, &req);
        assert!(resp.contains("400"), "{resp}");
        assert!(resp.contains("unknown action"), "{resp}");
    }

    #[test]
    fn solid_png_structure_is_valid() {
        let png = make_solid_png(2, 3, [255, 0, 0, 255]);
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        // IHDR идёт сразу за сигнатурой, длина 13.
        assert_eq!(&png[12..16], b"IHDR");
        assert!(png.ends_with(b"IEND\xaeB`\x82") || png.windows(4).any(|w| w == b"IEND"));
    }
}
