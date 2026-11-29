//! `chispa serve`: the public server, which routes `/<project>/<function>`
//! and `/<project>/<function>/<rest>` to the live version of the function,
//! and the admin API (vault/CONTRACT.md §3, §4, §5, §6, §7 and §14).
//!
//! A response whose body is a stream goes out with `Transfer-Encoding:
//! chunked`, each chunk as the function writes it; if the invocation is cut
//! with the stream open, the connection closes without the final chunk
//! (vault/CONTRACT.md §4 and §8). Its `invocations.jsonl` line is written
//! once the invocation ends, after the stream and the background tasks.
//!
//! Every log line and every error message about a function goes through
//! the `Redactor` of src/redact.rs before it leaves the process.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::time::Instant;
use std::time::SystemTime;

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
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;

use crate::config::Config;
use crate::isolate::BodyChunks;
use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::redact::JsonlLog;
use crate::redact::Redactor;
use crate::secrets::Secrets;
use crate::store::Function;
use crate::store::Store;
use crate::store::Version;
use crate::store::check_name;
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
}

struct State {
    store: Store,
    workers: Workers,
    secrets: Arc<Secrets>,
    redactor: Arc<Redactor>,
    invocations: JsonlLog,
    public: SocketAddr,
}

/// Loads the store under `data`, starts the workers and both listeners,
/// and returns once both accept connections. Must run inside a
/// multi-threaded tokio runtime, which keeps serving afterwards.
pub async fn start(config: &Config, data: &Path) -> io::Result<Running> {
    let store = Store::open(data, config.max_isolates_per_function)?;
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

    let public_listener = TcpListener::bind(&config.listen).await?;
    let admin_listener = TcpListener::bind(&config.admin_listen).await?;
    let public = public_listener.local_addr()?;
    let admin = admin_listener.local_addr()?;

    let state = Arc::new(State {
        store,
        workers: Workers::start(
            config.workers,
            config.snapshot.enabled,
            config.pool.clone(),
            secrets.clone(),
            console,
            tmp_root,
        ),
        secrets,
        redactor,
        invocations,
        public,
    });
    tokio::spawn(accept(public_listener, state.clone(), false));
    tokio::spawn(accept(admin_listener, state, true));
    Ok(Running { public, admin })
}

async fn accept(listener: TcpListener, state: Arc<State>, admin: bool) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("chispa: accept: {error}");
                continue;
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let state = state.clone();
                async move {
                    let response = if admin {
                        serve_admin(&state, request).await
                    } else {
                        serve_public(state, request).await
                    };
                    Ok::<_, Infallible>(response)
                }
            });
            // A client that goes away mid-request is not an error of ours.
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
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

async fn serve_public(state: Arc<State>, request: Request<Incoming>) -> Response<Body> {
    let invocation_id = uuid::Uuid::new_v4().to_string();
    let mut segments = request.uri().path().trim_start_matches('/').split('/');
    let project = segments.next().unwrap_or("").to_string();
    let function = segments.next().unwrap_or("").to_string();
    let Some(target) = state.store.get(&project, &function) else {
        let mut response = error_response(StatusCode::NOT_FOUND, "function_not_found");
        set_header(&mut response, "x-chispa-invocation-id", &invocation_id);
        return response;
    };
    // The version is captured on admission and kept until the end, even if
    // another one is deployed meanwhile.
    let admitted = admit(&state, &target);
    let version = admitted.version.clone();

    let (parts, body) = request.into_parts();
    let host = parts
        .headers
        .get(hyper::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| state.public.to_string());
    let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    let headers = parts
        .headers
        .iter()
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.as_str().to_string(), value)
        })
        .collect();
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

    let number = version.number.to_string();
    let started = Instant::now();
    let permit = target.permits.clone().acquire_owned().await;
    let invocation = state
        .workers
        .invoke(version.clone(), invocation_id.clone(), invoke_request)
        .await;

    let mut response = match invocation.response {
        Some(invoked) => {
            let response = function_response(invoked);
            // The invocation goes on while the body streams and the
            // background tasks run; it ends, and is logged, afterwards.
            let status = response.status().as_u16();
            let state = state.clone();
            let invocation_id = invocation_id.clone();
            tokio::spawn(async move {
                let outcome = invocation.outcome.await;
                drop(permit);
                record(&state, &version, &invocation_id, status, started, &outcome);
                drop(admitted);
            });
            response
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
            };
            let response = error_response(status, error.outcome());
            outcome.result = Err(error);
            record(
                &state,
                &version,
                &invocation_id,
                status.as_u16(),
                started,
                &outcome,
            );
            response
        }
    };
    set_header(&mut response, "x-chispa-version", &number);
    set_header(&mut response, "x-chispa-invocation-id", &invocation_id);
    response
}

/// HTTP response of a function: its status, its headers and its whole or
/// streamed body.
fn function_response(invoked: InvokeResponse) -> Response<Body> {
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
    for (name, value) in &invoked.headers {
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
    response
}

/// Writes the `invocations.jsonl` line of an ended invocation, and its error,
/// redacted, to stderr.
fn record(
    state: &State,
    version: &Version,
    invocation_id: &str,
    status: u16,
    started: Instant,
    outcome: &Outcome,
) {
    let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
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
        "ts": rfc3339(SystemTime::now()),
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
            self.state.workers.drain(&self.version.key());
        }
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

async fn serve_admin(state: &State, request: Request<Incoming>) -> Response<Body> {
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
                        state.workers.drain(&old.key());
                    }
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
            // Free isolates still hold the old secrets.
            state.workers.recycle(Some(project)).await;
            let mut response = Response::new(full(Bytes::new()));
            *response.status_mut() = StatusCode::NO_CONTENT;
            response
        }
        (&Method::POST, ["_chispa", "v1", "pool", "recycle"]) => {
            let destroyed = state.workers.recycle(None).await;
            json_response(StatusCode::OK, json!({ "destroyed": destroyed }))
        }
        _ => json_response(StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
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
