use std::io::Read as _;
use std::io::Write as _;
use std::net::TcpStream;
use std::path::Path;
use std::path::PathBuf;

use chispa::client;
use chispa::config::Config;
use serde_json::json;

/// Deploys every file of `examples/<name>` (all of them flat) as
/// `ex/<function>`.
fn deploy_example(admin: &str, name: &str, function: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name);
    let mut files = serde_json::Map::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let key = path.file_name().unwrap().to_string_lossy().into_owned();
        files.insert(key, std::fs::read_to_string(&path).unwrap().into());
    }
    let url = format!("{admin}/_chispa/v1/projects/ex/functions/{function}");
    let body = json!({ "files": files }).to_string();
    let response = client::request("PUT", &url, body.as_bytes()).unwrap();
    assert_eq!(response.status, 200, "{name}");
}

#[test]
fn static_site_and_mcp_server_examples_answer() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("examples-test-data");
    let _ = std::fs::remove_dir_all(&data);
    let config = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        workers: 1,
        ..Config::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(chispa::server::start(&config, &data))
        .unwrap();
    let admin = format!("http://{}", running.admin);
    deploy_example(&admin, "static-site", "site");
    deploy_example(&admin, "mcp-server", "mcp");

    let public = format!("http://{}", running.public);
    let index = client::request("GET", &format!("{public}/ex/site/"), b"").unwrap();
    assert_eq!(index.status, 200);
    assert_eq!(
        index.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    let expected = include_str!("../../../examples/static-site/index.html");
    assert_eq!(String::from_utf8(index.body.clone()).unwrap(), expected);
    assert!(index.header("etag").is_some());

    // The chispa client sends no custom headers; MCP needs its transport ones.
    let body = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "add",
            "arguments": { "a": 2, "b": 3 },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    })
    .to_string();
    let mut stream = TcpStream::connect(running.public).unwrap();
    let head = format!(
        "POST /ex/mcp HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: add\r\n\
         Content-Length: {}\r\n\r\n",
        running.public,
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let reply: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["resultType"], "complete");
    assert_eq!(
        reply["result"]["content"],
        json!([{ "type": "text", "text": "5" }])
    );
}
