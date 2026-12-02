use std::io::Read as _;
use std::io::Write as _;
use std::net::SocketAddr;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

const KEY: &str = "test-service-key";

/// One request with `Connection: close`; returns the status and the body.
fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let auth = key.map_or(String::new(), |key| {
        format!("Authorization: Bearer {key}\r\n")
    });
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{auth}Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, body.to_string())
}

/// Subscribes to `topic` and returns the stream once the 101 arrived.
fn subscribe(addr: SocketAddr, topic: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let head = format!(
        "GET /realtime/v1/websocket?topic={topic} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    stream
}

/// Next server frame, unmasked and shorter than 126 bytes, as text.
fn read_frame(stream: &mut TcpStream) -> String {
    let mut header = [0; 2];
    stream.read_exact(&mut header).unwrap();
    assert_eq!(header[0], 0x81, "a final text frame");
    let mut payload = vec![0; usize::from(header[1] & 0x7f)];
    stream.read_exact(&mut payload).unwrap();
    String::from_utf8(payload).unwrap()
}

#[test]
fn uploads_downloads_and_broadcasts() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("services-test-data");
    let _ = std::fs::remove_dir_all(&data);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let addr = runtime
        .block_on(chispa::services::start("127.0.0.1:0", &data, KEY))
        .unwrap();

    let object = "/storage/v1/object/media/notes/a.txt";
    assert_eq!(http(addr, "POST", object, None, "hola").0, 401);
    assert_eq!(
        http(addr, "POST", object, Some(KEY), "hola"),
        (200, r#"{"Key":"media/notes/a.txt"}"#.to_string())
    );
    assert_eq!(
        http(addr, "GET", object, Some(KEY), ""),
        (200, "hola".to_string())
    );
    let list = "/storage/v1/object/list/media";
    assert_eq!(
        http(addr, "POST", list, Some(KEY), r#"{"prefix":"notes"}"#),
        (200, r#"[{"name":"a.txt"}]"#.to_string())
    );
    assert_eq!(http(addr, "DELETE", object, Some(KEY), "").0, 200);
    assert_eq!(http(addr, "GET", object, Some(KEY), "").0, 404);

    let mut subscriber = subscribe(addr, "room");
    let broadcast = r#"{"messages":[{"topic":"room","event":"ping","payload":{"n":1}}]}"#;
    assert_eq!(
        http(
            addr,
            "POST",
            "/realtime/v1/api/broadcast",
            Some(KEY),
            broadcast
        )
        .0,
        202
    );
    assert_eq!(
        read_frame(&mut subscriber),
        r#"{"topic":"room","event":"ping","payload":{"n":1}}"#
    );
}
