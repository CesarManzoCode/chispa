//! `chispa serve`: the public server, which routes `/<project>/<function>`
//! and `/<project>/<function>/<rest>` to the live version of the function,
//! and the admin API (vault/CONTRACT.md §3, §4, §5, §6, §7 and §14).
//!
//! A path whose first segment after the project is not a function goes
//! through the project's custom routes (src/routes.rs); the captured
//! parameters reach the function as `x-chispa-route-params`, a header that
//! is always removed from client requests (vault/CONTRACT.md §8).
//!
//! A function that answers with `Deno.upgradeWebSocket` gets a 101: the
//! server takes over the connection from hyper and moves frames between it
//! and the isolate with tokio-tungstenite while the invocation lasts.
//!
//! Scheduled functions are invoked here too, through the same path as a
//! request, with `x-chispa-trigger: schedule` (src/schedule.rs).
//!
//! A response whose body is a stream goes out with `Transfer-Encoding:
//! chunked`, each chunk as the function writes it; if the invocation is cut
//! with the stream open, the connection closes without the final chunk
//! (vault/CONTRACT.md §4 and §8). Its `invocations.jsonl` line is written
//! once the invocation ends, after the stream and the background tasks.
//!
//! A function with `verify_jwt` only runs for a request with a valid JWT,
//! whose claims it gets as `x-chispa-claims` (src/auth.rs); that header is
//! always removed from client requests too.
//!
//! Every ended invocation is also queued for OTLP export (src/telemetry.rs)
//! and added to the alert windows (src/alerts.rs).
//!
//! Every log line and every error message about a function goes through
//! the `Redactor` of src/redact.rs before it leaves the process.
//!
//! With `inspect` in the configuration it also starts the DevTools
//! inspector of src/inspector.rs, whose sessions join the isolate of that
//! function.
//!
//! A function with `tier: "microvm"` runs in its Firecracker VM
//! (src/microvm.rs) instead of a worker: the same admission, JWT check,
//! `x-chispa-*` headers and logs, with the request relayed over vsock.
//! Inside the VM, `Guest` serves the same public handler over vsock to
//! the one function the host sent it (src/guest.rs).

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use deno_core::InspectorSessionProxy;
use futures_util::SinkExt as _;
use futures_util::StreamExt as _;
use http_body_util::BodyExt as _;
use http_body_util::Either;
use http_body_util::Full;
use hyper::Method;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use hyper::body::Bytes;
use hyper::body::Frame;
use hyper::body::Incoming;
use hyper::header::HeaderName;
use hyper::header::HeaderValue;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::alerts::Alerts;
use crate::auth;
use crate::auth::CLAIMS_HEADER;
use crate::config::Config;
use crate::extension::SocketIn;
use crate::extension::SocketOut;
use crate::inspector::OpenSession;
use crate::isolate::BodyChunks;
use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::isolate::SocketEnds;
use crate::limits::Limits;
use crate::microvm::MicroVms;
use crate::redact::JsonlLog;
use crate::redact::Redactor;
use crate::routes::RouteSpec;
use crate::routes::RouteTable;
use crate::secrets::Secrets;
use crate::store::Function;
use crate::store::Store;
use crate::store::Tier;
use crate::store::Version;
use crate::store::VersionKey;
use crate::store::check_name;
use crate::telemetry::Exporter;
use crate::telemetry::InvocationRecord;
use crate::worker::Invocation;
use crate::worker::Outcome;
use crate::worker::Workers;

type Body = Either<Full<Bytes>, Streamed>;

fn full(bytes: impl Into<Bytes>) -> Body {
    Either::Left(Full::new(bytes.into()))
}

/// Body of a streamed response. hyper frames it as chunked because its size
/// is unknown. If the chunks stop before the end mark (a limit or an error
/// destroyed the isolate) it fails, and hyper closes the connection without
/// the final chunk.
struct Streamed {
    chunks: BodyChunks,
    ended: bool,
}

impl hyper::body::Body for Streamed {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if self.ended {
            return Poll::Ready(None);
        }
        match self.chunks.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Some(chunk))) => Poll::Ready(Some(Ok(Frame::data(chunk.into())))),
            Poll::Ready(Some(None)) => {
                self.ended = true;
                Poll::Ready(None)
            }
            Poll::Ready(None) => Poll::Ready(Some(Err(io::Error::other(
                "the invocation ended before its body",
            )))),
        }
    }
}

/// Addresses of a started server.
pub struct Running {
    pub public: SocketAddr,
    pub admin: SocketAddr,
    /// The DevTools inspector, if `inspect` is set.
    pub inspect: Option<SocketAddr>,
    exporter: Option<Arc<Exporter>>,
    microvms: Option<Arc<MicroVms>>,
}

impl Running {
    /// Stops every microVM and sends the OTLP batch still pending; called
    /// when the server stops.
    pub async fn shutdown(&self) {
        if let Some(microvms) = &self.microvms {
            microvms.stop(None).await;
        }
        if let Some(exporter) = &self.exporter {
            exporter.flush().await;
        }
    }
}

struct State {
    store: Store,
    routes: RouteTable,
    /// Scheduled functions whose loop is running.
    schedules: Mutex<HashSet<(String, String)>>,
    workers: Workers,
    secrets: Arc<Secrets>,
    redactor: Arc<Redactor>,
    invocations: JsonlLog,
    exporter: Option<Arc<Exporter>>,
    alerts: Option<Arc<Alerts>>,
    /// The VMs of `tier: "microvm"` functions, if `microvm` is configured.
    microvms: Option<Arc<MicroVms>>,
    /// Inside a microVM: every request goes to the one deployed function.
    guest: bool,
    public: SocketAddr,
}

/// Loads the store under `data`, starts the workers and both listeners,
/// and returns once both accept connections. Must run inside a
/// multi-threaded tokio runtime, which keeps serving afterwards.
pub async fn start(config: &Config, data: &Path) -> io::Result<Running> {
    let public_listener = TcpListener::bind(&config.listen).await?;
    let admin_listener = TcpListener::bind(&config.admin_listen).await?;
    let public = public_listener.local_addr()?;
    let admin = admin_listener.local_addr()?;
    let state = open_state(config, data, public, false)?;
    for (project, function) in state.store.names() {
        ensure_schedule(&state, &project, &function);
    }
    let inspect = match &config.inspect {
        Some(inspect) => {
            let (project, function) = (inspect.project.clone(), inspect.function.clone());
            let state = state.clone();
            // The isolate gets the heap of the live version, if deployed.
            let open: OpenSession = Box::new(move |proxy: InspectorSessionProxy| {
                let memory_mb = match state.store.get(&project, &function) {
                    Some(target) => target.current.load().limits.memory_mb,
                    None => Limits::default().memory_mb,
                };
                state.workers.open_session(proxy, memory_mb)
            });
            Some(
                crate::inspector::start(&inspect.listen, &inspect.project, &inspect.function, open)
                    .await?,
            )
        }
        None => None,
    };
    let exporter = state.exporter.clone();
    let microvms = state.microvms.clone();
    tokio::spawn(accept(public_listener, state.clone(), Side::Public));
    tokio::spawn(accept(admin_listener, state, Side::Admin));
    Ok(Running {
        public,
        admin,
        inspect,
        exporter,
        microvms,
    })
}

/// The state of a server whose public address is `public`; `guest` inside
/// a microVM.
fn open_state(
    config: &Config,
    data: &Path,
    public: SocketAddr,
    guest: bool,
) -> io::Result<Arc<State>> {
    let store = Store::open(data, config.max_isolates_per_function)?;
    let routes = RouteTable::open(data)?;
    let secrets = Arc::new(Secrets::open(data)?);
    let redactor = Arc::new(Redactor::new(secrets.clone()));
    std::fs::create_dir_all(data.join("logs"))?;
    // `Chispa.tmp` files left by a previous process belong to no isolate.
    let tmp_root = data.join("tmp");
    let _ = std::fs::remove_dir_all(&tmp_root);
    let invocations = JsonlLog::open(&data.join("logs/invocations.jsonl"), redactor.clone())?;
    let console = Arc::new(JsonlLog::open(
        &data.join("logs/console.jsonl"),
        redactor.clone(),
    )?);

    let exporter = config
        .otlp
        .endpoint
        .as_deref()
        .filter(|endpoint| !endpoint.is_empty())
        .map(|endpoint| Exporter::start(endpoint, redactor.clone()));
    let alerts = if config.alerts.is_empty() {
        None
    } else {
        Some(Alerts::start(
            config.alerts.clone(),
            &data.join("logs"),
            redactor.clone(),
        )?)
    };
    let microvms = match &config.microvm {
        Some(microvm) => Some(Arc::new(MicroVms::open(microvm, data)?)),
        None => None,
    };

    Ok(Arc::new(State {
        store,
        routes,
        schedules: Mutex::default(),
        workers: Workers::start(
            config.workers,
            config.snapshot.enabled,
            config.pool.clone(),
            secrets.clone(),
            console,
            tmp_root,
            config
                .inspect
                .as_ref()
                .map(|i| (i.project.clone(), i.function.clone())),
        ),
        secrets,
        redactor,
        invocations,
        exporter,
        alerts,
        microvms,
        guest,
        public,
    }))
}

/// The isolate tier inside a microVM (src/guest.rs): `PUT /_guest/function`
/// and the invocations of that function, over any connection.
pub struct Guest(Arc<State>);

impl Guest {
    /// Loads the store under `data` and starts the workers. Must run inside
    /// a multi-threaded tokio runtime.
    pub fn open(config: &Config, data: &Path) -> io::Result<Guest> {
        let public = SocketAddr::from(([127, 0, 0, 1], 0));
        Ok(Guest(open_state(config, data, public, true)?))
    }

    /// Serves HTTP/1.1 on `io` in a task of its own.
    pub fn serve<I>(&self, io: I)
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        serve_connection(io, self.0.clone(), Side::Guest);
    }
}

/// Which handler a connection gets.
#[derive(Clone, Copy)]
enum Side {
    Public,
    Admin,
    Guest,
}

async fn accept(listener: TcpListener, state: Arc<State>, side: Side) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => serve_connection(stream, state.clone(), side),
            Err(error) => eprintln!("chispa: accept: {error}"),
        }
    }
}

fn serve_connection<I>(io: I, state: Arc<State>, side: Side)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let service = service_fn(move |request| {
            let state = state.clone();
            async move {
                let response = match side {
                    Side::Public => serve_public(state, request).await,
                    Side::Admin => serve_admin(&state, request).await,
                    Side::Guest => serve_guest(state, request).await,
                };
                Ok::<_, Infallible>(response)
            }
        });
        // A client that goes away mid-request is not an error of ours.
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(io), service)
            .with_upgrades()
            .await;
    });
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(full(value.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// Error response of vault/CONTRACT.md §4: JSON body and `x-chispa-error`
/// with the same code.
fn error_response(status: StatusCode, code: &'static str) -> Response<Body> {
    let mut response = json_response(status, json!({ "error": code }));
    response
        .headers_mut()
        .insert("x-chispa-error", HeaderValue::from_static(code));
    response
}

// --- Public ------------------------------------------------------------------

/// The handshake of a WebSocket request: hyper's upgrade of the connection
/// and the client's `sec-websocket-key`.
struct Upgrade {
    on: OnUpgrade,
    key: String,
}

async fn serve_public(state: Arc<State>, mut request: Request<Incoming>) -> Response<Body> {
    // Inside a microVM the host already chose the function, checked the
    // JWT, set the route parameters and named the invocation.
    let guest = state.guest;
    let invocation_id = request
        .headers()
        .get("x-chispa-invocation-id")
        .and_then(|id| id.to_str().ok())
        .filter(|_| guest)
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
    let path = request.uri().path().to_string();
    let after_slash = path.strip_prefix('/').unwrap_or(&path);
    let (project, rest) = match after_slash.find('/') {
        Some(slash) => (&after_slash[..slash], &after_slash[slash..]),
        None => (after_slash, "/"),
    };
    let first = rest[1..].split('/').next().unwrap_or("");
    let found = if guest {
        let names = state.store.names();
        names.first().and_then(|(p, f)| state.store.get(p, f))
    } else {
        state.store.get(project, first)
    };
    let (target, params) = match found {
        Some(target) => (Some(target), None),
        None if guest => (None, None),
        None => match state.routes.get(project) {
            Some(routes) => match routes.find(rest) {
                Some((function, params)) => (state.store.get(project, function), Some(params)),
                None => (None, None),
            },
            None => (None, None),
        },
    };
    let Some(target) = target else {
        let mut response = error_response(StatusCode::NOT_FOUND, "function_not_found");
        set_header(&mut response, "x-chispa-invocation-id", &invocation_id);
        return response;
    };

    let upgrade = is_websocket(request.headers()).then(|| Upgrade {
        on: hyper::upgrade::on(&mut request),
        key: request
            .headers()
            .get("sec-websocket-key")
            .and_then(|key| key.to_str().ok())
            .unwrap_or("")
            .to_string(),
    });
    let (parts, body) = request.into_parts();
    let host = parts
        .headers
        .get(hyper::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| state.public.to_string());
    let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    // Only the host may set the route parameters and the JWT claims.
    let mut headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .filter(|(name, _)| {
            guest || (name.as_str() != ROUTE_PARAMS && name.as_str() != CLAIMS_HEADER)
        })
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.as_str().to_string(), value)
        })
        .collect();
    if let Some(params) = params {
        headers.push((ROUTE_PARAMS.to_string(), json!(params).to_string()));
    }
    let body = match body.collect().await {
        Ok(body) => body.to_bytes().to_vec(),
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "bad_request"),
    };
    let invoke_request = InvokeRequest {
        method: parts.method.as_str().to_string(),
        url: format!("http://{host}{path_and_query}"),
        headers,
        body,
    };
    call(
        &state,
        &target,
        invocation_id,
        invoke_request,
        upgrade,
        !guest,
    )
    .await
    .0
}

/// Header with the parameters of a custom route, as a JSON object.
const ROUTE_PARAMS: &str = "x-chispa-route-params";

/// A request to upgrade the connection to a WebSocket.
fn is_websocket(headers: &hyper::HeaderMap) -> bool {
    headers
        .get(hyper::header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
}

/// Invokes the live version of `target` with `request` and returns its
/// response, plus, if it answered, the task that ends with the invocation
/// and writes its `invocations.jsonl` line. A client request (`from_client`)
/// to a version with `verify_jwt` is answered 401 without a valid JWT.
async fn call(
    state: &Arc<State>,
    target: &Function,
    invocation_id: String,
    mut request: InvokeRequest,
    upgrade: Option<Upgrade>,
    from_client: bool,
) -> (Response<Body>, Option<JoinHandle<()>>) {
    // The version is captured on admission and kept until the end, even if
    // another one is deployed meanwhile.
    let admitted = admit(state, target);
    let version = admitted.version.clone();
    let number = version.number.to_string();
    let started = Instant::now();
    if from_client && version.verify_jwt {
        let secrets = state.secrets.get(&version.project);
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.as_str());
        let secret = secrets.values.get(auth::JWT_SECRET).map(String::as_str);
        match auth::verify(authorization, secret) {
            Some(claims) => request.headers.push((CLAIMS_HEADER.to_string(), claims)),
            None => {
                let outcome = Outcome {
                    result: Err(InvokeError::InvalidJwt),
                    cpu_ms: 0.0,
                    memory_bytes: 0,
                };
                let status = StatusCode::UNAUTHORIZED;
                record(
                    state,
                    &version,
                    &invocation_id,
                    status.as_u16(),
                    started,
                    &outcome,
                );
                let mut response = error_response(status, "invalid_jwt");
                set_header(&mut response, "x-chispa-version", &number);
                set_header(&mut response, "x-chispa-invocation-id", &invocation_id);
                return (response, None);
            }
        }
    }
    let permit = target.permits.clone().acquire_owned().await;
    let invocation = match (version.tier, &state.microvms) {
        (Tier::Isolate, _) => {
            state
                .workers
                .invoke(version.clone(), invocation_id.clone(), request)
                .await
        }
        (Tier::Microvm, Some(microvms)) => {
            microvms
                .invoke(&state.secrets, version.clone(), &invocation_id, request)
                .await
        }
        (Tier::Microvm, None) => Invocation::failed(InvokeError::MicrovmUnavailable(
            "no microvm configuration".into(),
        )),
    };

    let (mut response, ended) = match invocation.response {
        Some(invoked) => {
            let response = function_response(invoked, upgrade);
            // The invocation goes on while the body streams, the socket is
            // open and the background tasks run; it ends, and is logged,
            // afterwards.
            let status = response.status().as_u16();
            let state = state.clone();
            let invocation_id = invocation_id.clone();
            let ended = tokio::spawn(async move {
                let outcome = invocation.outcome.await;
                drop(permit);
                record(&state, &version, &invocation_id, status, started, &outcome);
                drop(admitted);
            });
            (response, Some(ended))
        }
        None => {
            let mut outcome = invocation.outcome.await;
            drop(permit);
            // Without a response, a limit always arrives before any header.
            let error = match outcome.result {
                Err(error) => error,
                Ok(()) => InvokeError::Function("no response".into()),
            };
            let status = match &error {
                InvokeError::Boot(_) => StatusCode::SERVICE_UNAVAILABLE,
                InvokeError::Function(_) => StatusCode::INTERNAL_SERVER_ERROR,
                InvokeError::Limit(limit) => StatusCode::from_u16(limit.status())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                InvokeError::InvalidJwt => StatusCode::UNAUTHORIZED,
                InvokeError::MicrovmUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
                InvokeError::MicrovmCrashed(_) => StatusCode::BAD_GATEWAY,
            };
            let response = error_response(status, error.outcome());
            outcome.result = Err(error);
            record(
                state,
                &version,
                &invocation_id,
                status.as_u16(),
                started,
                &outcome,
            );
            (response, None)
        }
    };
    set_header(&mut response, "x-chispa-version", &number);
    set_header(&mut response, "x-chispa-invocation-id", &invocation_id);
    (response, ended)
}

/// HTTP response of a function: its status, its headers and its whole or
/// streamed body, or the 101 of a WebSocket handshake, whose frames a task
/// relays from then on. A socket without a WebSocket request to upgrade is
/// closed at once and answered with a `function_error`.
fn function_response(invoked: InvokeResponse, upgrade: Option<Upgrade>) -> Response<Body> {
    if let Some(socket) = invoked.socket {
        let Some(upgrade) = upgrade else {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "function_error");
        };
        let accept = derive_accept_key(upgrade.key.as_bytes());
        tokio::spawn(relay(upgrade.on, socket));
        let mut response = Response::new(full(Bytes::new()));
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        copy_headers(&mut response, &invoked.headers);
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
        return response;
    }
    let body = match invoked.stream {
        Some(chunks) => Either::Right(Streamed {
            chunks,
            ended: false,
        }),
        None => full(invoked.body),
    };
    let mut response = Response::new(body);
    match StatusCode::from_u16(invoked.status) {
        Ok(status) => *response.status_mut() = status,
        Err(_) => *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR,
    }
    copy_headers(&mut response, &invoked.headers);
    response
}

/// Copies the headers a function set, except those of the framing.
fn copy_headers(response: &mut Response<Body>, headers: &[(String, String)]) {
    for (name, value) in headers {
        // hyper frames the body itself.
        if matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "connection"
        ) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            response.headers_mut().append(name, value);
        }
    }
}

/// Moves frames between the upgraded connection and the invocation's
/// socket until either side closes: the client closing, or the connection
/// failing, reaches the function as a close event, and the invocation
/// ending closes the connection.
async fn relay(upgrade: OnUpgrade, socket: SocketEnds) {
    let SocketEnds { events, mut out } = socket;
    // Without the upgrade, dropping `events` closes the socket with 1006.
    let Ok(upgraded) = upgrade.await else {
        return;
    };
    let stream = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
    let (mut sink, mut stream) = stream.split();
    if events.send(SocketIn::Open).is_err() {
        return;
    }
    let mut closed = false;
    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let _ = events.send(SocketIn::Text(text.as_str().to_string()));
                }
                Some(Ok(Message::Binary(data))) => {
                    let _ = events.send(SocketIn::Binary(data.to_vec()));
                }
                Some(Ok(Message::Close(frame))) => {
                    let (code, reason) = frame.map_or((1005, String::new()), |frame| {
                        (u16::from(frame.code), frame.reason.as_str().to_string())
                    });
                    let _ = events.send(SocketIn::Close(code, reason));
                    closed = true;
                }
                // tungstenite answers pings itself.
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            },
            message = out.recv() => {
                let message = match message {
                    Some(SocketOut::Text(text)) => Message::text(text),
                    Some(SocketOut::Binary(data)) => Message::binary(data),
                    Some(SocketOut::Close(code, reason)) => Message::Close(Some(CloseFrame {
                        code: code.into(),
                        reason: reason.into(),
                    })),
                    // The invocation ended.
                    None => {
                        let _ = sink.close().await;
                        break;
                    }
                };
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        }
    }
    if !closed {
        let _ = events.send(SocketIn::Close(1006, String::new()));
    }
}

/// Starts the schedule loop of `project/function` if its live version is
/// scheduled and no loop runs for it yet. The loop ends, and leaves the
/// set, once the live version has no `schedule`; both checks happen under
/// the same lock, so a deploy that adds a schedule back never finds a loop
/// that is about to end.
fn ensure_schedule(state: &Arc<State>, project: &str, function: &str) {
    let Some(target) = state.store.get(project, function) else {
        return;
    };
    let key = (project.to_string(), function.to_string());
    {
        let mut running = state.schedules.lock().unwrap();
        if target.current.load().schedule_ms.is_none() || !running.insert(key.clone()) {
            return;
        }
    }
    let state = state.clone();
    tokio::spawn(async move {
        let interval = || {
            let mut running = state.schedules.lock().unwrap();
            let every = target.current.load().schedule_ms;
            if every.is_none() {
                running.remove(&key);
            }
            every.map(Duration::from_millis)
        };
        crate::schedule::run(interval, || fire(&state, &target, &key.0, &key.1)).await;
    });
}

/// One scheduled run: `POST /<p>/<f>` with `x-chispa-trigger: schedule`,
/// awaited until the invocation ends, body and background tasks included.
async fn fire(state: &Arc<State>, target: &Function, project: &str, function: &str) {
    let host = state.public.to_string();
    let request = InvokeRequest {
        method: "POST".into(),
        url: format!("http://{host}/{project}/{function}"),
        headers: vec![
            ("host".into(), host),
            ("x-chispa-trigger".into(), "schedule".into()),
        ],
        body: Vec::new(),
    };
    let invocation_id = uuid::Uuid::new_v4().to_string();
    // Scheduled runs come from the host, not a client: no JWT to verify.
    let (response, ended) = call(state, target, invocation_id, request, None, false).await;
    // A streamed body only flows while someone reads it.
    let _ = response.into_body().collect().await;
    if let Some(ended) = ended {
        let _ = ended.await;
    }
}

/// Writes the `invocations.jsonl` line of an ended invocation, and its error,
/// redacted, to stderr; queues its span and metric point and adds it to the
/// alert windows.
fn record(
    state: &State,
    version: &Version,
    invocation_id: &str,
    status: u16,
    started: Instant,
    outcome: &Outcome,
) {
    let elapsed = started.elapsed();
    let end = SystemTime::now();
    let duration_ms = elapsed.as_secs_f64() * 1000.0;
    let outcome_name = match &outcome.result {
        Ok(()) => "ok",
        Err(error) => {
            // The message may quote a secret the function threw.
            let message = state.redactor.redact(&version.project, &error.to_string());
            eprintln!(
                "chispa: {}/{} v{} {invocation_id}: {message}",
                version.project, version.function, version.number
            );
            error.outcome()
        }
    };
    let line = json!({
        "ts": rfc3339(end),
        "project": version.project,
        "function": version.function,
        "version": version.number,
        "invocation_id": invocation_id,
        "status": status,
        "outcome": outcome_name,
        "duration_ms": (duration_ms * 1000.0).round() / 1000.0,
        "cpu_ms": (outcome.cpu_ms * 1000.0).round() / 1000.0,
        "memory_bytes": outcome.memory_bytes,
    });
    state.invocations.append(&version.project, line);
    if let Some(exporter) = &state.exporter {
        exporter.record(&InvocationRecord {
            project: version.project.clone(),
            function: version.function.clone(),
            version: version.number,
            invocation_id: invocation_id.to_string(),
            duration_ms,
            cpu_ms: outcome.cpu_ms,
            memory_bytes: outcome.memory_bytes as u64,
            outcome: outcome_name,
            start: end - elapsed,
            end,
        });
    }
    if let Some(alerts) = &state.alerts {
        alerts.observe(
            &version.project,
            &version.function,
            duration_ms,
            outcome_name,
        );
    }
}

/// An invocation in flight on its version; dropping it ends the invocation
/// and drains the version if it was the last one of a replaced version.
struct Admitted {
    state: Arc<State>,
    version: Arc<Version>,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        if self.version.leave() {
            drain(&self.state, &self.version.key());
        }
    }
}

/// Destroys the free isolates and stops the microVM of a drained version.
fn drain(state: &State, key: &VersionKey) {
    state.workers.drain(key);
    if let Some(microvms) = &state.microvms {
        microvms.drain(key);
    }
}

/// Captures the live version of `function`. A version replaced between the
/// load and the admission admits nothing more, so the load is retried and
/// gets the newer one.
fn admit(state: &Arc<State>, function: &Function) -> Admitted {
    loop {
        let version = function.current.load_full();
        if version.enter() {
            return Admitted {
                state: state.clone(),
                version,
            };
        }
    }
}

fn set_header(response: &mut Response<Body>, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

// --- Admin -------------------------------------------------------------------

#[derive(Deserialize)]
struct DeployBody {
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RoutesBody {
    routes: Vec<RouteSpec>,
}

async fn serve_admin(state: &Arc<State>, request: Request<Incoming>) -> Response<Body> {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (&method, segments.as_slice()) {
        (&Method::GET, ["_chispa", "v1", "health"]) => {
            json_response(StatusCode::OK, json!({ "status": "ok" }))
        }
        (&Method::PUT, ["_chispa", "v1", "projects", project, "functions", function]) => {
            let body = match request.into_body().collect().await {
                Ok(body) => body.to_bytes(),
                Err(_) => return admin_error(StatusCode::BAD_REQUEST, "unreadable body"),
            };
            let deploy: DeployBody = match serde_json::from_slice(&body) {
                Ok(deploy) => deploy,
                Err(e) => return admin_error(StatusCode::BAD_REQUEST, &e.to_string()),
            };
            match state.store.deploy(project, function, deploy.files).await {
                // The new version is live already: later requests get it.
                Ok((version, drained)) => {
                    if let Some(old) = drained {
                        drain(state, &old.key());
                    }
                    ensure_schedule(state, project, function);
                    json_response(StatusCode::OK, json!({ "version": version }))
                }
                Err(message) => admin_error(StatusCode::BAD_REQUEST, &message),
            }
        }
        (&Method::PUT, ["_chispa", "v1", "projects", project, "secrets"]) => {
            if let Err(message) = check_name("project", project) {
                return admin_error(StatusCode::BAD_REQUEST, &message);
            }
            let body = match request.into_body().collect().await {
                Ok(body) => body.to_bytes(),
                Err(_) => return admin_error(StatusCode::BAD_REQUEST, "unreadable body"),
            };
            // The serde error could quote a value: do not echo it.
            let values: BTreeMap<String, String> = match serde_json::from_slice(&body) {
                Ok(values) => values,
                Err(_) => {
                    return admin_error(
                        StatusCode::BAD_REQUEST,
                        "expected a JSON object of string values",
                    );
                }
            };
            if let Err(message) = state.secrets.set(project, values) {
                return admin_error(StatusCode::BAD_REQUEST, &message);
            }
            // Free isolates and running microVMs still hold the old
            // secrets.
            state.workers.recycle(Some(project)).await;
            if let Some(microvms) = &state.microvms {
                microvms.stop(Some(project)).await;
            }
            let mut response = Response::new(full(Bytes::new()));
            *response.status_mut() = StatusCode::NO_CONTENT;
            response
        }
        (&Method::PUT, ["_chispa", "v1", "projects", project, "routes"]) => {
            let body = match request.into_body().collect().await {
                Ok(body) => body.to_bytes(),
                Err(_) => return admin_error(StatusCode::BAD_REQUEST, "unreadable body"),
            };
            let routes: RoutesBody = match serde_json::from_slice(&body) {
                Ok(routes) => routes,
                Err(e) => return admin_error(StatusCode::BAD_REQUEST, &e.to_string()),
            };
            match state.routes.set(project, routes.routes) {
                Ok(count) => json_response(StatusCode::OK, json!({ "routes": count })),
                Err(message) => admin_error(StatusCode::BAD_REQUEST, &message),
            }
        }
        (&Method::POST, ["_chispa", "v1", "pool", "recycle"]) => {
            let destroyed = state.workers.recycle(None).await;
            json_response(StatusCode::OK, json!({ "destroyed": destroyed }))
        }
        (&Method::POST, ["_chispa", "v1", "microvm", "recycle"]) => {
            let stopped = match &state.microvms {
                Some(microvms) => microvms.stop(None).await,
                None => 0,
            };
            json_response(StatusCode::OK, json!({ "stopped": stopped }))
        }
        _ => json_response(StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
    }
}

// --- Guest -------------------------------------------------------------------

#[derive(Deserialize)]
struct GuestFunction {
    project: String,
    function: String,
    files: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
}

/// Inside a microVM: `PUT /_guest/function` installs the function the host
/// sends, with its project secrets; anything else is an invocation of it.
async fn serve_guest(state: Arc<State>, request: Request<Incoming>) -> Response<Body> {
    if request.method() != Method::PUT || request.uri().path() != crate::guest::FUNCTION_PATH {
        return serve_public(state, request).await;
    }
    let body = match request.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(_) => return admin_error(StatusCode::BAD_REQUEST, "unreadable body"),
    };
    // The serde error could quote a secret value: do not echo it.
    let Ok(mut function) = serde_json::from_slice::<GuestFunction>(&body) else {
        return admin_error(StatusCode::BAD_REQUEST, "expected a guest function");
    };
    if let Err(message) = check_name("project", &function.project) {
        return admin_error(StatusCode::BAD_REQUEST, &message);
    }
    if let Some(manifest) = function.files.get_mut("function.json") {
        match crate::guest::manifest(manifest) {
            Ok(rewritten) => *manifest = rewritten,
            Err(message) => return admin_error(StatusCode::BAD_REQUEST, &message),
        }
    }
    if !function.secrets.is_empty()
        && let Err(message) = state.secrets.set(&function.project, function.secrets)
    {
        return admin_error(StatusCode::BAD_REQUEST, &message);
    }
    let deployed = state
        .store
        .deploy(&function.project, &function.function, function.files)
        .await;
    match deployed {
        Ok((version, drained)) => {
            if let Some(old) = drained {
                drain(&state, &old.key());
            }
            json_response(StatusCode::OK, json!({ "version": version }))
        }
        Err(message) => admin_error(StatusCode::BAD_REQUEST, &message),
    }
}

fn admin_error(status: StatusCode, message: &str) -> Response<Body> {
    json_response(
        status,
        json!({ "error": "invalid_request", "message": message }),
    )
}

// --- Time --------------------------------------------------------------------

/// UTC timestamp in RFC 3339 with milliseconds, e.g.
/// `2026-11-28T12:34:56.789Z`.
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let since_epoch = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since_epoch.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since_epoch.subsec_millis()
    )
}
