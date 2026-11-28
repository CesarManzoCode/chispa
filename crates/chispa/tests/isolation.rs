use std::path::PathBuf;

use chispa::client;
use chispa::config::Config;
use chispa::config::PoolConfig;
use serde_json::json;

const SECRET: &str = "isolation-test-secret-41f0";

fn put(url: &str, body: serde_json::Value) -> client::HttpResponse {
    client::request("PUT", url, body.to_string().as_bytes()).unwrap()
}

fn get_json(url: &str) -> serde_json::Value {
    let response = client::request("GET", url, b"").unwrap();
    assert_eq!(response.status, 200, "{url}");
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn another_project_sees_neither_secret_nor_global() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("isolation-test-data");
    let _ = std::fs::remove_dir_all(&data);
    // One worker, so every isolate shares the thread and the pool. No blank
    // isolates, so recycle counts only the bound free ones.
    let config = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        workers: 1,
        pool: PoolConfig {
            blank_per_worker: 0,
            ..PoolConfig::default()
        },
        ..Config::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(chispa::server::start(&config, &data))
        .unwrap();
    let admin = format!("http://{}/_chispa/v1", running.admin);
    let public = format!("http://{}", running.public);

    let secrets = put(
        &format!("{admin}/projects/p1/secrets"),
        json!({ "TOKEN": SECRET }),
    );
    assert_eq!(secrets.status, 204);
    let owner = r#"globalThis.ownerValue = "owner-global";
Deno.serve(() => {
  const token = Deno.env.get("TOKEN");
  console.log("token is", token);
  return Response.json({ length: token?.length ?? null });
});
"#;
    let owner_dir = data.join("projects/p1/functions/owner/versions/1/index.js");
    let probe = format!(
        r#"const tryImport = (s) => import(s).then(() => "loaded", () => "rejected");
Deno.serve(async () => Response.json({{
  global: typeof globalThis.ownerValue,
  secret: Deno.env.get("TOKEN") ?? null,
  relative: await tryImport("../../../../../p1/functions/owner/versions/1/index.js"),
  absolute: await tryImport({:?}),
}}));
"#,
        owner_dir.to_str().unwrap()
    );
    for (project, function, code) in [("p1", "owner", owner), ("p2", "probe", probe.as_str())] {
        let deploy = put(
            &format!("{admin}/projects/{project}/functions/{function}"),
            json!({ "files": { "function.json": r#"{"entrypoint": "index.js"}"#, "index.js": code } }),
        );
        assert_eq!(deploy.status, 200, "{project}/{function}");
    }

    let expected_probe = json!({
        "global": "undefined",
        "secret": null,
        "relative": "rejected",
        "absolute": "rejected",
    });
    assert_eq!(
        get_json(&format!("{public}/p1/owner")),
        json!({ "length": SECRET.len() })
    );
    assert_eq!(get_json(&format!("{public}/p2/probe")), expected_probe);

    let recycle = client::request("POST", &format!("{admin}/pool/recycle"), b"").unwrap();
    assert_eq!(recycle.body, br#"{"destroyed":2}"#);
    assert_eq!(get_json(&format!("{public}/p2/probe")), expected_probe);

    // A new value reaches only isolates bound afterwards.
    put(
        &format!("{admin}/projects/p1/secrets"),
        json!({ "TOKEN": "short" }),
    );
    assert_eq!(
        get_json(&format!("{public}/p1/owner")),
        json!({ "length": 5 })
    );

    let console = std::fs::read_to_string(data.join("logs/console.jsonl")).unwrap();
    assert!(!console.contains(SECRET), "{console}");
    let first: serde_json::Value = serde_json::from_str(console.lines().next().unwrap()).unwrap();
    assert_eq!(first["level"], "log");
    assert_eq!(first["message"], "token is [REDACTED]");
}
