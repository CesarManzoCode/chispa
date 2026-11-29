//! `chispa services` (vault/CONTRACT.md §10): local subsets of Supabase
//! Storage and Realtime in a process of their own.
//!
//! - Storage, on `<data>/storage/<bucket>/<path>`: `POST` (create or
//!   replace, `{"Key": "<bucket>/<path>"}`), `GET` (the bytes) and `DELETE`
//!   (`{"message": "deleted"}`) of `/storage/v1/object/{bucket}/{*path}`,
//!   and `POST /storage/v1/object/list/{bucket}` with `{"prefix": "<dir>"}`,
//!   which lists the files and directories right under that directory as
//!   `[{"name": ...}]`, sorted. A missing object is 404.
//! - Realtime: WebSocket `GET /realtime/v1/websocket?topic=<t>` and
//!   `POST /realtime/v1/api/broadcast` with `{"messages": [{"topic",
//!   "event", "payload"}]}` → 202; every subscriber of the topic gets the
//!   text frame `{"topic","event","payload"}`.
//!
//! Every HTTP call (Storage and broadcast) needs `Authorization: Bearer
//! <service_key>`, or gets 401; the WebSocket does not. Paths and topics are
//! taken as they come, without decoding `%xx`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use futures_util::SinkExt as _;
use futures_util::StreamExt as _;
use http_body_util::BodyExt as _;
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
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::store::check_name;

/// What a request asks for.
#[derive(Debug, PartialEq)]
enum Route<'a> {
    Upload { bucket: &'a str, path: &'a str },
    Download { bucket: &'a str, path: &'a str },
    Remove { bucket: &'a str, path: &'a str },
    List { bucket: &'a str },
    Subscribe,
    Broadcast,
}

/// Matches `method path`. `POST .../object/list/{bucket}` is a listing,
/// even for a bucket named `list`; an object path needs at least one
/// segment and none empty, `.` or `..`.
fn route<'a>(method: &Method, path: &'a str) -> Option<Route<'a>> {
    if let Some(rest) = path.strip_prefix("/storage/v1/object/") {
        if *method == Method::POST
            && let Some(bucket) = rest.strip_prefix("list/")
            && check_name("bucket", bucket).is_ok()
        {
            return Some(Route::List { bucket });
        }
        let (bucket, path) = rest.split_once('/')?;
        check_name("bucket", bucket).ok()?;
        valid_path(path).then_some(())?;
        return match *method {
            Method::POST => Some(Route::Upload { bucket, path }),
            Method::GET => Some(Route::Download { bucket, path }),
            Method::DELETE => Some(Route::Remove { bucket, path }),
            _ => None,
        };
    }
    match (method, path) {
        (&Method::GET, "/realtime/v1/websocket") => Some(Route::Subscribe),
        (&Method::POST, "/realtime/v1/api/broadcast") => Some(Route::Broadcast),
        _ => None,
    }
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// Subscribers of each topic.
type Topics = Mutex<HashMap<String, Vec<mpsc::UnboundedSender<String>>>>;

struct State {
    storage: PathBuf,
    /// `Bearer <service_key>`.
    bearer: String,
    topics: Topics,
}

#[derive(Deserialize)]
struct ListBody {
    #[serde(default)]
    prefix: String,
}

#[derive(Deserialize)]
struct BroadcastBody {
    messages: Vec<Broadcast>,
}

/// One message of a broadcast, and the frame its subscribers get.
#[derive(Deserialize, Serialize)]
struct Broadcast {
    topic: String,
    event: String,
    payload: serde_json::Value,
}

/// Binds `listen` and serves Storage under `data` and Realtime, with
/// `service_key`, from the current tokio runtime; returns once it accepts
/// connections.
pub async fn start(listen: &str, data: &Path, service_key: &str) -> io::Result<SocketAddr> {
    let storage = data.join("storage");
    std::fs::create_dir_all(&storage)?;
    let listener = TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;
    let state = Arc::new(State {
        storage,
        bearer: format!("Bearer {service_key}"),
        topics: Mutex::default(),
    });
    tokio::spawn(async move {
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    eprintln!("chispa services: accept: {error}");
                    continue;
                }
            };
            let state = state.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let state = state.clone();
                    async move { Ok::<_, Infallible>(serve(&state, request).await) }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    Ok(addr)
}

fn reply(status: StatusCode, body: impl Into<Bytes>, json: bool) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = status;
    let kind = if json {
        "application/json"
    } else {
        "application/octet-stream"
    };
    response
        .headers_mut()
        .insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static(kind));
    response
}

fn error(status: StatusCode, code: &str) -> Response<Full<Bytes>> {
    reply(status, json!({ "error": code }).to_string(), true)
}

async fn serve(state: &State, mut request: Request<Incoming>) -> Response<Full<Bytes>> {
    let path = request.uri().path().to_string();
    let Some(route) = route(request.method(), &path) else {
        return error(StatusCode::NOT_FOUND, "not_found");
    };
    if route == Route::Subscribe {
        return subscribe(state, &mut request);
    }
    let authorized = request
        .headers()
        .get(hyper::header::AUTHORIZATION)
        .is_some_and(|value| value.as_bytes() == state.bearer.as_bytes());
    if !authorized {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let body = match request.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(_) => return error(StatusCode::BAD_REQUEST, "unreadable_body"),
    };
    let object = |bucket: &str, path: &str| state.storage.join(bucket).join(path);
    let failed = |e: io::Error| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    match route {
        Route::Upload { bucket, path } => {
            let file = object(bucket, path);
            let written = file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&file, &body));
            match written {
                Ok(()) => {
                    let key = json!({ "Key": format!("{bucket}/{path}") });
                    reply(StatusCode::OK, key.to_string(), true)
                }
                Err(e) => failed(e),
            }
        }
        Route::Download { bucket, path } => {
            let file = object(bucket, path);
            if !file.is_file() {
                return error(StatusCode::NOT_FOUND, "not_found");
            }
            match std::fs::read(&file) {
                Ok(bytes) => reply(StatusCode::OK, bytes, false),
                Err(e) => failed(e),
            }
        }
        Route::Remove { bucket, path } => {
            let file = object(bucket, path);
            if !file.is_file() {
                return error(StatusCode::NOT_FOUND, "not_found");
            }
            match std::fs::remove_file(&file) {
                Ok(()) => reply(StatusCode::OK, r#"{"message":"deleted"}"#, true),
                Err(e) => failed(e),
            }
        }
        Route::List { bucket } => {
            let list: ListBody = match serde_json::from_slice(&body) {
                Ok(list) => list,
                Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_body"),
            };
            let prefix = list.prefix.trim_matches('/');
            if !prefix.is_empty() && !valid_path(prefix) {
                return error(StatusCode::BAD_REQUEST, "invalid_prefix");
            }
            let mut names: Vec<String> = match std::fs::read_dir(object(bucket, prefix)) {
                Ok(entries) => entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return failed(e),
            };
            names.sort();
            let entries: Vec<_> = names.iter().map(|name| json!({ "name": name })).collect();
            reply(StatusCode::OK, json!(entries).to_string(), true)
        }
        Route::Broadcast => {
            let broadcast: BroadcastBody = match serde_json::from_slice(&body) {
                Ok(broadcast) => broadcast,
                Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_body"),
            };
            let mut topics = state.topics.lock().unwrap();
            for message in &broadcast.messages {
                let frame = serde_json::to_string(message).expect("JSON frame");
                if let Some(subscribers) = topics.get_mut(&message.topic) {
                    subscribers.retain(|subscriber| subscriber.send(frame.clone()).is_ok());
                }
            }
            reply(StatusCode::ACCEPTED, Bytes::new(), true)
        }
        Route::Subscribe => unreachable!("handled above"),
    }
}

/// Registers a subscriber of `?topic=` before answering 101, so a broadcast
/// sent once the client has the 101 reaches it, and relays its frames once
/// hyper hands over the connection.
fn subscribe(state: &State, request: &mut Request<Incoming>) -> Response<Full<Bytes>> {
    let topic = request
        .uri()
        .query()
        .unwrap_or("")
        .split('&')
        .find_map(|pair| pair.strip_prefix("topic="))
        .filter(|topic| !topic.is_empty())
        .map(str::to_string);
    let key = request
        .headers()
        .get("sec-websocket-key")
        .map(|key| derive_accept_key(key.as_bytes()));
    let upgrade = request
        .headers()
        .get(hyper::header::UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let (Some(topic), Some(accept), true) = (topic, key, upgrade) else {
        return error(StatusCode::BAD_REQUEST, "expected a websocket with ?topic=");
    };
    let (frames, rx) = mpsc::unbounded_channel();
    state
        .topics
        .lock()
        .unwrap()
        .entry(topic)
        .or_default()
        .push(frames);
    tokio::spawn(relay(hyper::upgrade::on(request), rx));
    let mut response = reply(StatusCode::SWITCHING_PROTOCOLS, Bytes::new(), false);
    let headers = response.headers_mut();
    headers.remove(hyper::header::CONTENT_TYPE);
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

/// Sends each frame of the topic to the client until it closes.
async fn relay(upgrade: OnUpgrade, mut frames: mpsc::UnboundedReceiver<String>) {
    let Ok(upgraded) = upgrade.await else {
        return;
    };
    let stream = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
    let (mut sink, mut stream) = stream.split();
    loop {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(frame) => {
                    if sink.send(Message::text(frame)).await.is_err() {
                        return;
                    }
                }
                None => return,
            },
            message = stream.next() => match message {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                // tungstenite answers pings itself.
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_routes() {
        let post = Method::POST;
        assert_eq!(
            route(&post, "/storage/v1/object/media/a/b.txt"),
            Some(Route::Upload {
                bucket: "media",
                path: "a/b.txt"
            })
        );
        assert_eq!(
            route(&Method::GET, "/storage/v1/object/media/b.txt"),
            Some(Route::Download {
                bucket: "media",
                path: "b.txt"
            })
        );
        assert_eq!(
            route(&post, "/storage/v1/object/list/media"),
            Some(Route::List { bucket: "media" })
        );
        // A deeper path under `list/` is an object of the bucket `list`.
        assert_eq!(
            route(&post, "/storage/v1/object/list/media/x"),
            Some(Route::Upload {
                bucket: "list",
                path: "media/x"
            })
        );
        for rejected in [
            "/storage/v1/object/media",
            "/storage/v1/object/media/",
            "/storage/v1/object/media/../x",
            "/storage/v1/object/media/a//b",
            "/storage/v1/object/me.dia/x",
        ] {
            assert_eq!(route(&Method::GET, rejected), None, "{rejected}");
        }
        assert_eq!(route(&Method::PUT, "/storage/v1/object/media/x"), None);
    }
}
