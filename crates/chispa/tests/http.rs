use std::path::PathBuf;

use chispa::client;
use chispa::config::Config;
use serde_json::json;

#[test]
fn deploy_and_invoke_over_http() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("http-test-data");
    let _ = std::fs::remove_dir_all(&data);
    let config = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        workers: 2,
        ..Config::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(chispa::server::start(&config, &data))
        .unwrap();

    let index = r#"Deno.serve(async (req: Request) => {
  const url = new URL(req.url);
  const body = { method: req.method, path: url.pathname, q: url.searchParams.get("q"), body: await req.text() };
  return new Response(JSON.stringify(body), { status: 201, headers: { "x-echo": "1" } });
});
"#;
    let deploy = json!({ "files": {
        "function.json": r#"{"entrypoint": "index.ts"}"#,
        "index.ts": index,
    }});
    let admin = format!("http://{}", running.admin);
    let response = client::request(
        "PUT",
        &format!("{admin}/_chispa/v1/projects/demo/functions/echo"),
        deploy.to_string().as_bytes(),
    )
    .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, br#"{"version":1}"#);

    let public = format!("http://{}", running.public);
    let response =
        client::request("POST", &format!("{public}/demo/echo/a/b?q=7"), b"hola").unwrap();
    assert_eq!(response.status, 201);
    assert_eq!(
        String::from_utf8(response.body.clone()).unwrap(),
        r#"{"method":"POST","path":"/demo/echo/a/b","q":"7","body":"hola"}"#
    );
    assert_eq!(response.header("x-chispa-version"), Some("1"));
    assert_eq!(response.header("x-echo"), Some("1"));
    assert!(response.header("x-chispa-invocation-id").is_some());

    let missing = client::request("GET", &format!("{public}/demo/nope"), b"").unwrap();
    assert_eq!(missing.status, 404);
    assert_eq!(missing.body, br#"{"error":"function_not_found"}"#);

    let log = std::fs::read_to_string(data.join("logs/invocations.jsonl")).unwrap();
    let line: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(line["outcome"], "ok");
    assert_eq!(line["status"], 201);
}
