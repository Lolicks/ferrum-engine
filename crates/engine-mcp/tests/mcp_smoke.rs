//! End-to-end MCP smoke test: real debug server + real engine-mcp binary
//! driven through an rmcp client over stdio child process.

use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParam;
use rmcp::transport::TokioChildProcess;
use tokio::process::Command;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_tools_list_and_stats_proxy() {
    use rmcp::transport::ConfigureCommandExt;

    let (addr, _handle) =
        ferrum_debug_protocol::start(ferrum_debug_protocol::StaticSource::new(), "127.0.0.1:0")
            .expect("debug server starts");

    let transport = TokioChildProcess::new(
        Command::new(env!("CARGO_BIN_EXE_engine-mcp")).configure(move |cmd| {
            cmd.env("FERRUM_DEBUG_ADDR", addr.to_string());
        }),
    )
    .expect("child process transport");

    let client = ().serve(transport).await.expect("mcp handshake");
    let tools = client.list_all_tools().await.expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for expected in [
        "get_world_state",
        "get_perf_stats",
        "spawn_entity",
        "set_component",
        "capture_frame",
        "inject_input",
        "run_benchmark",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }

    let result = client
        .call_tool(CallToolRequestParam {
            name: "get_perf_stats".into(),
            arguments: None,
        })
        .await
        .expect("call_tool get_perf_stats");
    let text = format!("{:?}", result.content);
    assert!(text.contains("draw_calls"), "unexpected result: {text}");

    let _ = client.cancel().await;
}
