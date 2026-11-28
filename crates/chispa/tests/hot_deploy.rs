use std::path::PathBuf;
use std::time::Duration;

use chispa::client;
use chispa::config::Config;
use chispa::config::PoolConfig;
use serde_json::json;

fn deploy(admin: &str, index: &str) -> Vec<u8> {
    let body = json!({ "files": {
        "function.json": r#"{"entrypoint": "index.js"}"#,
        "index.js": index,
    }});
    let url = format!("{admin}/_chispa/v1/projects/hot/functions/versioned");
    let response = client::request("PUT", &url, body.to_string().as_bytes()).unwrap();
    assert_eq!(response.status, 200);
    response.body
}

fn recycle(admin: &str) -> Vec<u8> {
    let url = format!("{admin}/_chispa/v1/pool/recycle");
    client::request("POST", &url, b"").unwrap().body
}

#[test]
fn in_flight_request_keeps_its_version_and_the_old_one_drains() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("hot-deploy-test-data");
    let _ = std::fs::remove_dir_all(&data);
    // No blank isolates, so recycle counts only the bound free ones.
    let config = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        workers: 2,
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
    let admin = format!("http://{}", running.admin);
    let url = format!("http://{}/hot/versioned", running.public);

    let v1 = deploy(
        &admin,
        r#"Deno.serve(async () => {
  await new Promise((resolve) => setTimeout(resolve, 800));
  return new Response("1");
});"#,
    );
    assert_eq!(v1, br#"{"version":1}"#);

    let slow_url = url.clone();
    let slow = std::thread::spawn(move || client::request("GET", &slow_url, b"").unwrap());
    std::thread::sleep(Duration::from_millis(200));
    let v2 = deploy(&admin, r#"Deno.serve(() => new Response("2"));"#);
    assert_eq!(v2, br#"{"version":2}"#);
    assert!(!slow.is_finished(), "the deploy waited for the old request");

    let slow = slow.join().unwrap();
    assert_eq!(slow.status, 200);
    assert_eq!(slow.body, b"1");
    assert_eq!(slow.header("x-chispa-version"), Some("1"));

    // The isolate of version 1 went back free and was destroyed on drain.
    assert_eq!(recycle(&admin), br#"{"destroyed":0}"#);

    let next = client::request("GET", &url, b"").unwrap();
    assert_eq!(next.status, 200);
    assert_eq!(next.body, b"2");
    assert_eq!(next.header("x-chispa-version"), Some("2"));
    assert_eq!(recycle(&admin), br#"{"destroyed":1}"#);
}
