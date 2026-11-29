use std::io::Read as _;
use std::io::Write as _;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use chispa::client;
use chispa::config::Config;
use serde_json::json;

fn deploy(admin: &str, function: &str, index: &str) {
    let body = json!({ "files": {
        "function.json": r#"{"entrypoint": "index.js"}"#,
        "index.js": index,
    }});
    let url = format!("{admin}/_chispa/v1/projects/platform/functions/{function}");
    let response = client::request("PUT", &url, body.to_string().as_bytes()).unwrap();
    assert_eq!(response.status, 200, "{function}");
}

const THREE_CHUNKS: &str = r#"const encoder = new TextEncoder();
Deno.serve(() => {
  let i = 0;
  const body = new ReadableStream({
    async pull(controller) {
      if (i > 0) await new Promise((resolve) => setTimeout(resolve, 300));
      if (i === 3) return controller.close();
      controller.enqueue(encoder.encode(`chunk-${i++}\n`));
    },
  });
  return new Response(body);
});
"#;

const TMP_PATHS: &str = r#"Deno.serve(async () => {
  const observed = {};
  for (const path of ["/etc/passwd", "/tmp/../x", "tmp/x", "/tmp/"]) {
    try {
      await Chispa.tmp.writeTextFile(path, "x");
      observed[path] = "written";
    } catch (error) {
      observed[path] = error.constructor.name;
    }
  }
  await Chispa.tmp.writeTextFile("/tmp/a/b.txt", "hola");
  observed.read = await Chispa.tmp.readTextFile("/tmp/a/b.txt");
  return Response.json(observed);
});
"#;

#[test]
fn streams_chunk_by_chunk_and_confines_tmp() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("platform-test-data");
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
    deploy(&admin, "chunks", THREE_CHUNKS);
    deploy(&admin, "tmp", TMP_PATHS);

    // Raw socket: the time each chunk arrives is what is under test.
    let mut stream = TcpStream::connect(running.public).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let head = format!(
        "GET /platform/chunks HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        running.public
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let mut first_chunk = None;
    let mut buffer = [0; 1024];
    loop {
        let n = stream.read(&mut buffer).unwrap();
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..n]);
        if first_chunk.is_none() && raw.windows(8).any(|w| w == b"chunk-0\n") {
            first_chunk = Some(Instant::now());
        }
    }
    let ended = Instant::now();
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("transfer-encoding: chunked"),
        "{head}"
    );
    assert!(body.ends_with("0\r\n\r\n"), "{body:?}");
    for i in 0..3 {
        assert!(body.contains(&format!("chunk-{i}\n")), "{body:?}");
    }
    // The handler waits 300 ms before each later chunk: had the body been
    // buffered, the first chunk would arrive together with the last.
    let first_chunk = first_chunk.expect("chunk-0 arrived");
    assert!(
        ended - first_chunk >= Duration::from_millis(400),
        "first chunk only {:?} before the end",
        ended - first_chunk
    );

    let public = format!("http://{}", running.public);
    let response = client::request("GET", &format!("{public}/platform/tmp"), b"").unwrap();
    assert_eq!(response.status, 200);
    let observed: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        observed,
        json!({
            "/etc/passwd": "TypeError",
            "/tmp/../x": "TypeError",
            "tmp/x": "TypeError",
            "/tmp/": "TypeError",
            "read": "hola",
        })
    );
}
