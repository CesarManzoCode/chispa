use std::path::PathBuf;

use chispa::client;
use chispa::config::Config;
use serde_json::json;

fn deploy(admin: &str, function: &str, manifest: &str, index: &str) {
    let body = json!({ "files": { "function.json": manifest, "index.js": index } });
    let url = format!("{admin}/_chispa/v1/projects/limits/functions/{function}");
    let response = client::request("PUT", &url, body.to_string().as_bytes()).unwrap();
    assert_eq!(response.status, 200, "{function}");
}

#[test]
fn limits_terminate_and_the_worker_keeps_serving() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("limits-test-data");
    let _ = std::fs::remove_dir_all(&data);
    // One worker, so the healthy invocations run where the isolates died.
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
    let public = format!("http://{}", running.public);

    deploy(
        &admin,
        "spin",
        r#"{"entrypoint": "index.js", "limits": {"cpu_ms": 100}}"#,
        "Deno.serve(() => { while (true) {} });",
    );
    deploy(
        &admin,
        "hog",
        r#"{"entrypoint": "index.js", "limits": {"memory_mb": 64}}"#,
        "Deno.serve(() => { const keep = []; while (true) keep.push(new Array(100000).fill(keep.length)); });",
    );
    deploy(
        &admin,
        "healthy",
        r#"{"entrypoint": "index.js"}"#,
        r#"Deno.serve(() => new Response("healthy"));"#,
    );

    for (function, code) in [
        ("spin", "cpu_time_exceeded"),
        ("hog", "memory_limit_exceeded"),
    ] {
        let cut = client::request("GET", &format!("{public}/limits/{function}"), b"").unwrap();
        assert_eq!(cut.status, 546, "{function}");
        assert_eq!(cut.header("x-chispa-error"), Some(code));
        assert_eq!(cut.body, format!(r#"{{"error":"{code}"}}"#).as_bytes());

        let next = client::request("GET", &format!("{public}/limits/healthy"), b"").unwrap();
        assert_eq!(next.status, 200, "after {function}");
        assert_eq!(next.body, b"healthy");
    }

    // The line of an invocation is written once it ends, after its response.
    let path = data.join("logs/invocations.jsonl");
    let mut log = String::new();
    for _ in 0..100 {
        log = std::fs::read_to_string(&path).unwrap_or_default();
        if log.lines().count() >= 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let lines: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let outcomes: Vec<&str> = lines
        .iter()
        .map(|line| line["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes,
        ["cpu_time_exceeded", "ok", "memory_limit_exceeded", "ok"]
    );
    assert!(
        lines[0]["cpu_ms"].as_f64().unwrap() >= 100.0,
        "{}",
        lines[0]
    );
}
