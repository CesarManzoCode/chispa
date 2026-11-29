//! The `chispa` deno_core extension: the ops behind `Deno.serve`,
//! `Deno.env.get`, `console`, streamed response bodies, the server side of
//! `Deno.upgradeWebSocket`, `Chispa.tmp`, outbound `fetch`,
//! `Chispa.pg.query` and `crypto.randomUUID`, the bootstrap JS, and the extension list shared by
//! the snapshot built in `build.rs` and every runtime created from it.
//!
//! `build.rs` includes this file with `#[path]`, so it may only depend on
//! crates that are also build-dependencies.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use deno_core::Extension;
use deno_core::JsBuffer;
use deno_core::OpState;
use deno_core::op2;
use deno_core::serde_json;
use deno_core::v8;
use deno_error::JsErrorBox;

/// Environment visible to `Deno.env.get`, handed over by the host when the
/// isolate is bound to a function.
#[derive(Default)]
pub struct FunctionEnv(pub HashMap<String, String>);

/// Handler registered by `Deno.serve`, plus how many times it was called,
/// and the bootstrap function that ends an invocation after its response:
/// it pumps a streamed body and waits for the `EdgeRuntime.waitUntil`
/// promises.
#[derive(Default)]
pub struct ServeState {
    pub handler: Option<v8::Global<v8::Function>>,
    pub finish: Option<v8::Global<v8::Function>>,
    pub calls: u32,
}

/// Where the chunks of a streamed response body go: called with each chunk
/// and with `None` once the body ends, it resolves to false when nobody
/// reads them any more. The isolate installs one per invocation; dropping it
/// without the end mark aborts the body.
pub struct BodySink(pub Box<BodyFn>);

/// Callback behind [`BodySink`].
pub type BodyFn = dyn Fn(Option<Vec<u8>>) -> Pin<Box<dyn Future<Output = bool>>>;

/// What the host tells the server-side `WebSocket` of an invocation.
#[derive(Debug)]
pub enum SocketIn {
    /// The connection was upgraded: the socket is open.
    Open,
    Text(String),
    Binary(Vec<u8>),
    /// The client closed the socket, or the connection was lost (1006).
    Close(u16, String),
}

/// What the server-side `WebSocket` sends to the client.
#[derive(Debug)]
pub enum SocketOut {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

/// The server-side `WebSocket` of the current invocation: `next` resolves to
/// the next [`SocketIn`], or `None` once the host side is gone, and `send`
/// returns false once the connection is. The isolate installs one per
/// upgraded invocation; dropping it closes the connection.
pub struct SocketPort {
    pub next: Box<SocketNextFn>,
    pub send: Box<dyn Fn(SocketOut) -> bool>,
}

/// Callback behind [`SocketPort::next`].
pub type SocketNextFn = dyn Fn() -> Pin<Box<dyn Future<Output = Option<SocketIn>>>>;

/// A [`SocketIn`] as JS sees it: `kind` is `open`, `text`, `binary` or
/// `close`.
#[derive(deno_core::serde::Serialize)]
#[serde(crate = "deno_core::serde")]
struct JsSocketEvent {
    kind: &'static str,
    text: Option<String>,
    binary: Option<deno_core::ToJsBuffer>,
    code: u16,
    reason: String,
}

/// Directory behind the virtual `/tmp/` of a bound isolate,
/// `<data>/tmp/<isolate-id>/`, created on the first write.
pub struct TmpDir(pub PathBuf);

/// Bytes that `Chispa.tmp` may hold per isolate.
pub const TMP_QUOTA_BYTES: u64 = 64 << 20;

/// Where `console` output goes: called with the level (`debug`, `log`,
/// `info`, `warn` or `error`) and the message. The worker installs one per
/// invocation; without it the output is dropped.
pub struct ConsoleSink(pub Box<ConsoleFn>);

/// Callback behind [`ConsoleSink`]: `(level, message)`.
pub type ConsoleFn = dyn Fn(&str, &str);

/// What `fetch` asks the host to send.
pub struct FetchRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Head of a `fetch` response and the reader of its body.
pub struct FetchResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Rc<BodyReadFn>,
}

/// Next chunk of a `fetch` response body; `None` once it ends.
pub type BodyReadFn =
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, JsErrorBox>>>>;

/// Callback behind `fetch`: rejects a destination outside `egress` with a
/// `TypeError` before connecting.
pub type FetchFn =
    dyn Fn(FetchRequest) -> Pin<Box<dyn Future<Output = Result<FetchResponse, JsErrorBox>>>>;

/// Callback behind `Chispa.pg.query`: `(sql, params)` to `{ rows, rowCount }`.
pub type PgQueryFn = dyn Fn(
    String,
    Vec<serde_json::Value>,
)
    -> Pin<Box<dyn Future<Output = Result<serde_json::Value, JsErrorBox>>>>;

/// Outbound I/O of a bound isolate, installed by the host with the `egress`
/// of its version and the `DATABASE_URL` of its project. Without it `fetch`
/// and `Chispa.pg.query` throw.
pub struct HostIo {
    pub fetch: Box<FetchFn>,
    pub pg: Box<PgQueryFn>,
}

/// Bodies of the `fetch` responses of the current invocation that are still
/// being read, by id. The isolate drops them when the invocation ends.
#[derive(Default)]
pub struct FetchBodies {
    next: u32,
    readers: HashMap<u32, Rc<BodyReadFn>>,
}

/// A [`FetchResponse`] head as JS sees it; `id` names its body.
#[derive(deno_core::serde::Serialize)]
#[serde(crate = "deno_core::serde", rename_all = "camelCase")]
struct JsFetchHead {
    id: u32,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
}

/// Names with this prefix are reserved for the host and never exposed.
pub const RESERVED_ENV_PREFIX: &str = "CHISPA_";

#[op2]
fn op_chispa_serve(
    state: &mut OpState,
    #[scoped] handler: v8::Global<v8::Function>,
    #[scoped] finish: v8::Global<v8::Function>,
) {
    let serve = state.borrow_mut::<ServeState>();
    serve.calls += 1;
    if serve.handler.is_none() {
        serve.handler = Some(handler);
        serve.finish = Some(finish);
    }
}

#[op2]
#[string]
fn op_chispa_env_get(state: &mut OpState, #[string] name: String) -> Option<String> {
    if name.starts_with(RESERVED_ENV_PREFIX) {
        return None;
    }
    state
        .try_borrow::<FunctionEnv>()
        .and_then(|env| env.0.get(&name).cloned())
}

#[op2]
#[string]
fn op_chispa_random_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[op2(fast)]
fn op_chispa_console(state: &mut OpState, #[string] level: String, #[string] message: String) {
    if let Some(sink) = state.try_borrow::<ConsoleSink>() {
        (sink.0)(&level, message.strip_suffix('\n').unwrap_or(&message));
    }
}

/// Writes one chunk of the streamed body, waiting while the previous one is
/// still unsent; false once the client is gone.
#[op2]
async fn op_chispa_stream_write(state: Rc<RefCell<OpState>>, #[buffer] chunk: JsBuffer) -> bool {
    let write = state
        .borrow()
        .try_borrow::<BodySink>()
        .map(|sink| (sink.0)(Some(chunk.to_vec())));
    match write {
        Some(write) => write.await,
        None => false,
    }
}

/// Ends the streamed body: the response gets its final chunk.
#[op2]
async fn op_chispa_stream_end(state: Rc<RefCell<OpState>>) {
    let sink = state.borrow_mut().try_take::<BodySink>();
    if let Some(sink) = sink {
        (sink.0)(None).await;
    }
}

/// Aborts the streamed body: the connection closes without the final chunk.
#[op2(fast)]
fn op_chispa_stream_abort(state: &mut OpState) {
    state.try_take::<BodySink>();
}

/// Waits for the next event of the invocation's `WebSocket`; a socket whose
/// host side is gone reports a close with code 1006.
#[op2]
#[serde]
async fn op_chispa_ws_next(state: Rc<RefCell<OpState>>) -> JsSocketEvent {
    let next = state
        .borrow()
        .try_borrow::<SocketPort>()
        .map(|port| (port.next)());
    let event = match next {
        Some(next) => next.await,
        None => None,
    };
    let mut js = JsSocketEvent {
        kind: "close",
        text: None,
        binary: None,
        code: 1006,
        reason: String::new(),
    };
    match event.unwrap_or(SocketIn::Close(1006, String::new())) {
        SocketIn::Open => js.kind = "open",
        SocketIn::Text(text) => {
            js.kind = "text";
            js.text = Some(text);
        }
        SocketIn::Binary(data) => {
            js.kind = "binary";
            js.binary = Some(data.into());
        }
        SocketIn::Close(code, reason) => {
            js.code = code;
            js.reason = reason;
        }
    }
    js
}

fn socket_send(state: &OpState, message: SocketOut) -> bool {
    state
        .try_borrow::<SocketPort>()
        .is_some_and(|port| (port.send)(message))
}

#[op2(fast)]
fn op_chispa_ws_send_text(state: &mut OpState, #[string] text: String) -> bool {
    socket_send(state, SocketOut::Text(text))
}

#[op2(fast)]
fn op_chispa_ws_send_binary(state: &mut OpState, #[buffer] data: &[u8]) -> bool {
    socket_send(state, SocketOut::Binary(data.to_vec()))
}

#[op2(fast)]
fn op_chispa_ws_close(state: &mut OpState, code: u16, #[string] reason: String) {
    socket_send(state, SocketOut::Close(code, reason));
}

/// Host path of a virtual `/tmp/` path. Anything outside `/tmp/`, or with
/// an empty, `.` or `..` segment, is a `TypeError`.
fn tmp_path(state: &OpState, path: &str) -> Result<PathBuf, JsErrorBox> {
    let invalid = || JsErrorBox::type_error(format!("Chispa.tmp: path outside /tmp/: {path:?}"));
    let relative = path.strip_prefix("/tmp/").ok_or_else(invalid)?;
    let valid = relative
        .split('/')
        .all(|segment| !matches!(segment, "" | "." | "..") && !segment.contains('\0'));
    if !valid {
        return Err(invalid());
    }
    let root = state
        .try_borrow::<TmpDir>()
        .ok_or_else(|| JsErrorBox::generic("Chispa.tmp is only available in a bound isolate"))?;
    Ok(root.0.join(relative))
}

fn tmp_error(path: &str, error: io::Error) -> JsErrorBox {
    JsErrorBox::generic(format!("Chispa.tmp: {path}: {error}"))
}

/// Bytes of every file under `dir`; 0 if it does not exist yet.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_bytes(&entry.path()),
            _ => entry.metadata().map_or(0, |m| m.len()),
        })
        .sum()
}

#[op2(fast)]
fn op_chispa_tmp_write(
    state: &mut OpState,
    #[string] path: String,
    #[string] text: String,
) -> Result<(), JsErrorBox> {
    let file = tmp_path(state, &path)?;
    let root = &state.borrow::<TmpDir>().0;
    let replaced = std::fs::metadata(&file).map_or(0, |m| m.len());
    let used = dir_bytes(root).saturating_sub(replaced) + text.len() as u64;
    if used > TMP_QUOTA_BYTES {
        return Err(JsErrorBox::generic(format!(
            "Chispa.tmp: quota of {} MiB exceeded",
            TMP_QUOTA_BYTES >> 20
        )));
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| tmp_error(&path, e))?;
    }
    std::fs::write(&file, text).map_err(|e| tmp_error(&path, e))
}

#[op2]
#[string]
fn op_chispa_tmp_read(state: &mut OpState, #[string] path: String) -> Result<String, JsErrorBox> {
    let file = tmp_path(state, &path)?;
    std::fs::read_to_string(file).map_err(|e| tmp_error(&path, e))
}

#[op2(fast)]
fn op_chispa_tmp_remove(state: &mut OpState, #[string] path: String) -> Result<(), JsErrorBox> {
    let file = tmp_path(state, &path)?;
    std::fs::remove_file(file).map_err(|e| tmp_error(&path, e))
}

#[op2]
#[serde]
async fn op_chispa_fetch(
    state: Rc<RefCell<OpState>>,
    #[string] method: String,
    #[string] url: String,
    #[serde] headers: Vec<(String, String)>,
    #[buffer] body: JsBuffer,
) -> Result<JsFetchHead, JsErrorBox> {
    let request = FetchRequest {
        method,
        url,
        headers,
        body: body.to_vec(),
    };
    let send = state
        .borrow()
        .try_borrow::<HostIo>()
        .map(|io| (io.fetch)(request))
        .ok_or_else(|| JsErrorBox::type_error("fetch is only available in a bound isolate"))?;
    let response = send.await?;
    let mut state = state.borrow_mut();
    let bodies = state.borrow_mut::<FetchBodies>();
    let id = bodies.next;
    bodies.next = bodies.next.wrapping_add(1);
    bodies.readers.insert(id, response.body);
    Ok(JsFetchHead {
        id,
        status: response.status,
        status_text: response.status_text,
        headers: response.headers,
    })
}

/// Next chunk of the body of `fetch` response `id`, or null once it ended.
#[op2]
#[serde]
async fn op_chispa_fetch_read(
    state: Rc<RefCell<OpState>>,
    id: u32,
) -> Result<Option<deno_core::ToJsBuffer>, JsErrorBox> {
    let reader = state
        .borrow()
        .borrow::<FetchBodies>()
        .readers
        .get(&id)
        .cloned();
    let Some(reader) = reader else {
        return Ok(None);
    };
    let chunk = reader().await;
    if !matches!(chunk, Ok(Some(_))) {
        state
            .borrow_mut()
            .borrow_mut::<FetchBodies>()
            .readers
            .remove(&id);
    }
    Ok(chunk?.map(Into::into))
}

/// Drops the body of `fetch` response `id`, unread.
#[op2(fast)]
fn op_chispa_fetch_close(state: &mut OpState, id: u32) {
    state.borrow_mut::<FetchBodies>().readers.remove(&id);
}

#[op2]
#[serde]
async fn op_chispa_pg_query(
    state: Rc<RefCell<OpState>>,
    #[string] sql: String,
    #[serde] params: Vec<serde_json::Value>,
) -> Result<serde_json::Value, JsErrorBox> {
    let query = state
        .borrow()
        .try_borrow::<HostIo>()
        .map(|io| (io.pg)(sql, params))
        .ok_or_else(|| JsErrorBox::generic("Chispa.pg is only available in a bound isolate"))?;
    query.await
}

deno_core::extension!(
    chispa,
    deps = [deno_webidl, deno_web],
    ops = [
        op_chispa_serve,
        op_chispa_env_get,
        op_chispa_console,
        op_chispa_random_uuid,
        op_chispa_stream_write,
        op_chispa_stream_end,
        op_chispa_stream_abort,
        op_chispa_ws_next,
        op_chispa_ws_send_text,
        op_chispa_ws_send_binary,
        op_chispa_ws_close,
        op_chispa_tmp_write,
        op_chispa_tmp_read,
        op_chispa_tmp_remove,
        op_chispa_fetch,
        op_chispa_fetch_read,
        op_chispa_fetch_close,
        op_chispa_pg_query,
    ],
    esm_entry_point = "ext:chispa/bootstrap.js",
    esm = [dir "src/js", "bootstrap.js"],
    state = |state| {
        state.put(ServeState::default());
        state.put(FetchBodies::default());
    },
);

/// Extensions of every chispa runtime, in snapshot order.
pub fn extensions() -> Vec<Extension> {
    vec![
        deno_webidl::deno_webidl::init(),
        deno_web::deno_web::init(
            Arc::new(deno_web::BlobStore::default()),
            None,
            false,
            deno_web::InMemoryBroadcastChannel::default(),
        ),
        chispa::init(),
    ]
}
