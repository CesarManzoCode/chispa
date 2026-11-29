//! DevTools inspector of `chispa serve --inspect` (vault/CONTRACT.md §12),
//! shaped like `deno --inspect`: `GET /json/version`, `GET /json/list` (and
//! `/json`) with a single target, the function of `--inspect-function`, and
//! the WebSocket of that target at `/ws/<uuid>`.
//!
//! Each WebSocket is one session of deno_core's `JsRuntimeInspector` on the
//! isolate of that function (src/worker.rs): its text frames reach the
//! isolate as Chrome DevTools Protocol messages, and the isolate's replies
//! and notifications come back as text frames. The isolate runs on its own
//! worker thread, which handles the session while it is paused on a
//! breakpoint, so the frames keep flowing.
//!
//! The scripts of the function are named `file:///<p>/<f>/<path>`
//! (src/loader.rs), so `Debugger.setBreakpointByUrl` holds across its
//! versions and isolates.

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use deno_core::InspectorMsg;
use deno_core::InspectorSessionChannels;
use deno_core::InspectorSessionKind;
use deno_core::InspectorSessionProxy;
use deno_core::futures::channel::mpsc;
use futures_util::SinkExt as _;
use futures_util::StreamExt as _;
use http_body_util::Full;
use hyper::Method;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use hyper::body::Bytes;
use hyper::body::Incoming;
use hyper::header::HeaderValue;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::loader::module_url;
use crate::worker::Session;

/// Joins a session to the inspected isolate; `None` if there is none to
/// join.
pub type OpenSession = Box<dyn Fn(InspectorSessionProxy) -> Option<Session> + Send + Sync>;

/// The only target: the function of `--inspect-function`.
struct Target {
    addr: SocketAddr,
    /// Id of the target, fixed for the life of the process.
    id: String,
    project: String,
    function: String,
    open: OpenSession,
}

/// Starts listening on `listen` for DevTools clients of
/// `project/function`, whose sessions `open` joins to its isolate, and
/// returns the bound address.
pub async fn start(
    listen: &str,
    project: &str,
    function: &str,
    open: OpenSession,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(listen).await?;
    let target = Arc::new(Target {
        addr: listener.local_addr()?,
        id: uuid::Uuid::new_v4().to_string(),
        project: project.to_string(),
        function: function.to_string(),
        open,
    });
    let addr = target.addr;
    tokio::spawn(accept(listener, target));
    Ok(addr)
}

async fn accept(listener: TcpListener, target: Arc<Target>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("chispa: inspector accept: {error}");
                continue;
            }
        };
        let target = target.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let target = target.clone();
                async move { Ok::<_, Infallible>(serve(&target, request)) }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

fn serve(target: &Target, mut request: Request<Incoming>) -> Response<Full<Bytes>> {
    if request.method() != Method::GET {
        return reply(StatusCode::NOT_FOUND, "not found".into());
    }
    let path = request.uri().path().to_string();
    match path.as_str() {
        "/json/version" => reply(StatusCode::OK, version_json().to_string()),
        "/json" | "/json/list" => reply(
            StatusCode::OK,
            list_json(target.addr, &target.id, &target.project, &target.function).to_string(),
        ),
        _ if path.strip_prefix("/ws/") == Some(target.id.as_str()) => {
            let key = request
                .headers()
                .get("sec-websocket-key")
                .map(|key| derive_accept_key(key.as_bytes()));
            let Some(accept) = key else {
                return reply(StatusCode::BAD_REQUEST, "expected a WebSocket".into());
            };
            let (to_isolate, rx) = mpsc::unbounded::<String>();
            let (tx, from_isolate) = mpsc::unbounded::<InspectorMsg>();
            let proxy = InspectorSessionProxy {
                channels: InspectorSessionChannels::Regular { tx, rx },
                kind: InspectorSessionKind::NonBlocking {
                    wait_for_disconnect: false,
                },
            };
            let Some(session) = (target.open)(proxy) else {
                return reply(StatusCode::SERVICE_UNAVAILABLE, "no isolate".into());
            };
            let upgrade = hyper::upgrade::on(&mut request);
            tokio::spawn(relay(upgrade, to_isolate, from_isolate, session));
            let mut response = Response::new(Full::new(Bytes::new()));
            *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            let headers = response.headers_mut();
            headers.insert(
                hyper::header::UPGRADE,
                HeaderValue::from_static("websocket"),
            );
            headers.insert(
                hyper::header::CONNECTION,
                HeaderValue::from_static("Upgrade"),
            );
            if let Ok(accept) = HeaderValue::from_str(&accept) {
                headers.insert(hyper::header::SEC_WEBSOCKET_ACCEPT, accept);
            }
            response
        }
        _ => reply(StatusCode::NOT_FOUND, "not found".into()),
    }
}

fn reply(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=UTF-8"),
    );
    response
}

/// Body of `GET /json/version`.
pub fn version_json() -> serde_json::Value {
    json!({
        "Browser": concat!("chispa/", env!("CARGO_PKG_VERSION")),
        "Protocol-Version": "1.3",
        "V8-Version": deno_core::v8::VERSION_STRING,
    })
}

/// Body of `GET /json/list`: the target `id`, `project/function`, served at
/// `addr`.
pub fn list_json(addr: SocketAddr, id: &str, project: &str, function: &str) -> serde_json::Value {
    let ws = format!("{addr}/ws/{id}");
    json!([{
        "description": "chispa",
        "devtoolsFrontendUrl": format!(
            "devtools://devtools/bundled/js_app.html?ws={ws}&experiments=true&v8only=true"
        ),
        "faviconUrl": "",
        "id": id,
        "title": format!("chispa {project}/{function}"),
        "type": "node",
        "url": module_url(project, function, ""),
        "webSocketDebuggerUrl": format!("ws://{ws}"),
    }])
}

/// Moves CDP messages between the upgraded connection and the session
/// until either side ends: the client closing ends the session, and the
/// isolate going away closes the connection.
async fn relay(
    upgrade: OnUpgrade,
    to_isolate: mpsc::UnboundedSender<String>,
    mut from_isolate: mpsc::UnboundedReceiver<InspectorMsg>,
    session: Session,
) {
    let Ok(upgraded) = upgrade.await else {
        return;
    };
    let stream = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
    let (mut sink, mut stream) = stream.split();
    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if to_isolate.unbounded_send(text.as_str().to_string()).is_err() {
                        let _ = sink.close().await;
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = sink.close().await;
                    break;
                }
                // tungstenite answers pings itself.
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            },
            message = from_isolate.next() => match message {
                Some(message) => {
                    if sink.send(Message::text(message.content)).await.is_err() {
                        break;
                    }
                }
                None => {
                    let _ = sink.close().await;
                    break;
                }
            },
        }
    }
    // Dropping `to_isolate` ends the session in the isolate.
    drop(to_isolate);
    drop(session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_names_the_protocol() {
        let version = version_json();
        assert_eq!(version["Protocol-Version"], "1.3");
        assert!(version["Browser"].as_str().unwrap().starts_with("chispa/"));
        assert!(
            version["V8-Version"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        );
    }

    #[test]
    fn list_has_the_websocket_of_the_target() {
        let addr: SocketAddr = "127.0.0.1:9229".parse().unwrap();
        let list = list_json(addr, "abc", "p", "f");
        let target = &list.as_array().unwrap()[0];
        assert_eq!(target["id"], "abc");
        assert_eq!(target["type"], "node");
        assert_eq!(target["url"], "file:///p/f/");
        assert_eq!(target["webSocketDebuggerUrl"], "ws://127.0.0.1:9229/ws/abc");
    }
}
