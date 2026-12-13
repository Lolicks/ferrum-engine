//! `engine-mcp` — MCP server (stdio) proxying tools to the ferrum-engine
//! debug HTTP protocol (`ferrum-debug-protocol`).
//!
//! Environment:
//! - `FERRUM_DEBUG_ADDR` — debug server address (default `127.0.0.1:8765`)
//! - `FERRUM_ENGINE_WORKSPACE` — workspace for `run_benchmark`
//!   (default: current directory)
//!
//! Connect from Claude Code / Cursor / Continue with e.g.:
//! ```json
//! {"mcpServers": {"ferrum": {"command": "engine-mcp"}}}
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;

use base64::Engine as _;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Content};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SpawnArgs {
    /// Optional component JSON text to assign to the new entity, e.g. {"hp": 10}
    pub component_json: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SetComponentArgs {
    /// Entity index/id in the debug world's terms
    pub entity: u64,
    /// Component JSON text to set on the entity
    pub component_json: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct InjectInputArgs {
    /// Input payload as JSON text (action/button/axis state)
    pub input_json: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunBenchmarkArgs {
    /// Benchmark suite: ecs_iteration | batch | parallel | facade_overhead
    pub name: String,
    /// Quick criterion mode (default true)
    pub quick: Option<bool>,
}

#[derive(Clone)]
struct EngineTools {
    debug_addr: String,
    workspace: PathBuf,
    // rmcp 0.10 хранит роутер инструментов в поле, а не в статике.
    tool_router: rmcp::handler::server::router::tool::ToolRouter<Self>,
}

impl EngineTools {
    fn new() -> Self {
        Self {
            debug_addr: std::env::var("FERRUM_DEBUG_ADDR")
                .unwrap_or_else(|_| "127.0.0.1:8765".to_string()),
            workspace: std::env::var_os("FERRUM_ENGINE_WORKSPACE")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
            tool_router: Self::tool_router(),
        }
    }

    fn http(&self, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>, String> {
        let mut stream = TcpStream::connect(&self.debug_addr).map_err(|e| {
            format!(
                "connect {} failed: {e} (is the game running with the debug protocol?)",
                self.debug_addr
            )
        })?;
        let body = body.unwrap_or("");
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(raw.len());
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let status: u32 = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let payload = raw[split..].to_vec();
        if status >= 400 {
            return Err(format!(
                "debug server {path} -> {status}: {}",
                String::from_utf8_lossy(&payload)
            ));
        }
        Ok(payload)
    }

    fn get_text(&self, path: &str) -> Result<String, String> {
        let bytes = self.http("GET", path, None)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn post_command(&self, value: Value) -> Result<String, String> {
        let body = value.to_string();
        let bytes = self.http("POST", "/command", Some(&body))?;
        // Приводим к pretty JSON, если это валидный JSON.
        match serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
            Ok(v) => Ok(serde_json::to_string_pretty(&v)
                .unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned())),
            Err(_) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        }
    }
}

fn ok_text(body: String) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![Content::text(body)]))
}

fn err_text(message: String) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::error(vec![Content::text(message)]))
}

fn parse_json_text(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("invalid JSON argument: {e}"))
}

/// Извлечь оценки времени из вывода criterion: пары (имя бенча, медиана в нс).
fn parse_criterion_estimates(text: &str) -> Vec<Value> {
    let mut estimates = Vec::new();
    let mut current_name: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Benchmarking ") {
            let name = rest.split(':').next().unwrap_or(rest).trim();
            if !name.is_empty() {
                current_name = Some(name.to_string());
            }
            continue;
        }
        if trimmed.starts_with("time:") {
            if let Some(open) = trimmed.find('[') {
                if let Some(close) = trimmed.find(']').filter(|c| *c > open) {
                    let inner = &trimmed[open + 1..close];
                    let tokens: Vec<&str> = inner.split_whitespace().collect();
                    // Формат criterion: [low unit mid unit high unit]
                    if tokens.len() >= 6 {
                        let parse = |tok: &str| tok.parse::<f64>().ok();
                        let unit_ns: f64 = match tokens[1] {
                            "ns" => 1.0,
                            "us" | "µs" => 1e3,
                            "ms" => 1e6,
                            "s" => 1e9,
                            _ => 1.0,
                        };
                        if let (Some(lo), Some(mid), Some(hi)) =
                            (parse(tokens[0]), parse(tokens[2]), parse(tokens[4]))
                        {
                            estimates.push(json!({
                                "benchmark": current_name.clone().unwrap_or_default(),
                                "low_ns": lo * unit_ns,
                                "median_ns": mid * unit_ns,
                                "high_ns": hi * unit_ns,
                            }));
                        }
                    }
                }
            }
            continue;
        }
        if !trimmed.is_empty()
            && !trimmed.contains(':')
            && !trimmed.starts_with("Warming")
            && !trimmed.starts_with("Collecting")
            && !trimmed.starts_with("Analyzing")
            && !trimmed.starts_with("Running")
        {
            current_name = Some(trimmed.to_string());
        }
    }
    estimates
}

fn run_cargo_bench(workspace: PathBuf, name: String, quick: bool) -> Result<String, String> {
    let args: Vec<&str> = match name.as_str() {
        "ecs_iteration" => vec!["bench", "-p", "ferrum-ecs", "--bench", "ecs_iteration"],
        "batch" => vec!["bench", "-p", "ferrum-math", "--bench", "batch"],
        "parallel" => vec!["bench", "-p", "ferrum-jobs", "--bench", "parallel"],
        "facade_overhead" => vec![
            "bench",
            "-p",
            "ferrum-backend-null",
            "--bench",
            "facade_overhead",
        ],
        other => {
            return Err(format!(
                "unknown benchmark '{other}'; known: ecs_iteration, batch, parallel, facade_overhead"
            ));
        }
    };
    let mut cmd = Command::new("cargo");
    cmd.args(&args).current_dir(&workspace);
    if quick {
        cmd.arg("--").arg("--quick");
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run cargo bench: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        let mut tail: Vec<&str> = text.lines().rev().take(30).collect();
        tail.reverse();
        return Err(format!(
            "cargo bench failed ({}):\n{}",
            output.status,
            tail.join("\n")
        ));
    }
    let estimates = parse_criterion_estimates(&text);
    let tail_lines: Vec<String> = text.lines().rev().take(40).map(|l| l.to_string()).collect();
    let mut tail_lines = tail_lines;
    tail_lines.reverse();
    Ok(json!({
        "benchmark": name,
        "quick": quick,
        "exit_ok": true,
        "estimates": estimates,
        "output_tail": tail_lines.join("\n"),
    })
    .to_string())
}

#[tool_router]
impl EngineTools {
    #[tool(
        description = "Get the current world state (entities and component summary) from the running engine"
    )]
    async fn get_world_state(&self) -> Result<CallToolResult, McpError> {
        match self.get_text("/state") {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Get performance counters: frame time, draw calls, allocations, entities")]
    async fn get_perf_stats(&self) -> Result<CallToolResult, McpError> {
        match self.get_text("/stats") {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Spawn a new entity in the running engine world")]
    async fn spawn_entity(
        &self,
        Parameters(args): Parameters<SpawnArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut command = json!({"action": "spawn_entity"});
        if let Some(component_json) = &args.component_json {
            match parse_json_text(component_json) {
                Ok(v) => command["component"] = v,
                Err(e) => return err_text(e),
            }
        }
        match self.post_command(command) {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Set a component (JSON value) on an entity")]
    async fn set_component(
        &self,
        Parameters(args): Parameters<SetComponentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let component = match parse_json_text(&args.component_json) {
            Ok(v) => v,
            Err(e) => return err_text(e),
        };
        let command = json!({
            "action": "set_component",
            "entity": args.entity,
            "component": component,
        });
        match self.post_command(command) {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Capture the current frame as a PNG image")]
    async fn capture_frame(&self) -> Result<CallToolResult, McpError> {
        match self.http("GET", "/screenshot", None) {
            Ok(png) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
                Ok(CallToolResult::success(vec![Content::image(
                    encoded,
                    "image/png",
                )]))
            }
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Inject an input payload (JSON text) into the running engine")]
    async fn inject_input(
        &self,
        Parameters(args): Parameters<InjectInputArgs>,
    ) -> Result<CallToolResult, McpError> {
        let input = match parse_json_text(&args.input_json) {
            Ok(v) => v,
            Err(e) => return err_text(e),
        };
        let command = json!({"action": "inject_input", "input": input});
        match self.post_command(command) {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(description = "Advance the simulation by one fixed step")]
    async fn step_frame(&self) -> Result<CallToolResult, McpError> {
        match self.post_command(json!({"action": "step_frame"})) {
            Ok(body) => ok_text(body),
            Err(e) => err_text(e),
        }
    }

    #[tool(
        description = "Run a criterion benchmark suite on the host and return structured timing estimates (median ns). Suites: ecs_iteration, batch, parallel, facade_overhead"
    )]
    async fn run_benchmark(
        &self,
        Parameters(args): Parameters<RunBenchmarkArgs>,
    ) -> Result<CallToolResult, McpError> {
        let workspace = self.workspace.clone();
        let name = args.name.clone();
        let quick = args.quick.unwrap_or(true);
        let joined =
            tokio::task::spawn_blocking(move || run_cargo_bench(workspace, name, quick)).await;
        match joined {
            Ok(Ok(report)) => ok_text(report),
            Ok(Err(e)) => err_text(e),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }
}

// rmcp 0.10 не умеет `#[tool_router(server_handler)]`: протокол-обработчик
// реализуется вручную поверх роутера (в 3.x это генерировал макрос).
impl rmcp::ServerHandler for EngineTools {
    fn get_info(&self) -> rmcp::model::ServerInfo {
        rmcp::model::ServerInfo {
            instructions: Some(
                "Ferrum Engine debug bridge: world state, stats, entity spawning, input injection"
                    .into(),
            ),
            capabilities: rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
            ..Default::default()
        }
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParam,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        self.tool_router.call(tcc).await
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParam>,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, McpError> {
        Ok(rmcp::model::ListToolsResult::with_all_items(
            self.tool_router.list_all(),
        ))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let service = rmcp::serve_server(EngineTools::new(), rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criterion_parser_extracts_median_ns() {
        let text = "Benchmarking ecs/iter_100k_single_component\n\
            Warming up for 3.0000 s\n\
            ecs/iter_100k_single_component\n\
                        time:   [203.25 µs 206.12 µs 209.07 µs]\n\
            Benchmarking math/cull\n\
            math/cull\n\
                        time:   [1.0690 ms 1.0804 ms 1.0833 ms]\n";
        let est = parse_criterion_estimates(text);
        assert_eq!(est.len(), 2);
        assert_eq!(est[0]["benchmark"], "ecs/iter_100k_single_component");
        assert!((est[0]["median_ns"].as_f64().unwrap() - 206_120.0).abs() < 1.0);
        assert!((est[1]["median_ns"].as_f64().unwrap() - 1_080_400.0).abs() < 1.0);
    }
}
