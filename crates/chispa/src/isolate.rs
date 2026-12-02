//! One V8 isolate (a deno_core `JsRuntime`): created from the base snapshot
//! or from scratch, bound once to a function version, and invoked with a
//! request to get the handler's response. `finish` then ends the
//! invocation: it sends a streamed body chunk by chunk, or runs the
//! `WebSocket` of `Deno.upgradeWebSocket` until it closes, and waits for the
//! `EdgeRuntime.waitUntil` promises (vault/CONTRACT.md §8).
//!
//! A bound isolate has its own `Chispa.tmp` directory, removed when the
//! isolate is dropped, and the host's outbound I/O for `fetch` and
//! `Chispa.pg` (see src/fetch.rs and src/pg.rs).
//!
//! An isolate must be created inside a tokio runtime: creating a `JsRuntime`
//! outside one aborts the process (vault/RESEARCH.md §1).
//!
//! A worker thread owns several isolates and creates and destroys them in
//! any order, but rusty_v8 enters an isolate when it is created and asserts,
//! when dropping it, that it is the current one. So an `Isolate` exits its
//! V8 isolate right after creating it, enters it only around each poll of
//! its own work, and enters it again just before being dropped.
//!
//! Its heap limit is fixed when it is created; CPU, peak heap and
//! termination are tracked by its `Meter` (see src/limits.rs).
//!
//! An isolate created with `new_inspected` has deno_core's
//! `JsRuntimeInspector`, which DevTools sessions join (src/inspector.rs).
//! Its event loop polls the sessions during an invocation, and V8 runs a
//! nested message loop while it is paused on a breakpoint; between
//! invocations the worker polls them with `poll_inspector`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use deno_core::InspectorSessionProxy;
use deno_core::JsRuntime;
use deno_core::ModuleSpecifier;
use deno_core::PollEventLoopOptions;
use deno_core::RuntimeOptions;
use deno_core::futures::channel::mpsc::UnboundedSender;
use deno_core::serde_v8;
use deno_core::v8;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::extension;
use crate::extension::BodySink;
use crate::extension::ConsoleSink;
use crate::extension::FetchBodies;
use crate::extension::FunctionEnv;
use crate::extension::HostIo;
use crate::extension::ServeState;
use crate::extension::SocketIn;
use crate::extension::SocketOut;
use crate::extension::SocketPort;
use crate::extension::TmpDir;
use crate::limits::Limit;
use crate::limits::Meter;
use crate::loader::FunctionLoader;
use crate::loader::module_url;

/// Base snapshot built by `build.rs`: deno_webidl, deno_web and the chispa
/// bootstrap, never user code.
pub static SNAPSHOT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/CHISPA_SNAPSHOT.bin"));

// `RESIDUAL_LAZY_JS` and `RESIDUAL_LAZY_ESM`: lazy extension sources that the
// snapshot did not consume.
include!(concat!(env!("OUT_DIR"), "/residual_lazy.rs"));

/// Request handed to the function.
#[derive(Debug, Clone, Default)]
pub struct InvokeRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Chunks of a streamed body, then `None` once it ends. The channel closing
/// without that mark means the body was cut.
pub type BodyChunks = mpsc::Receiver<Option<Vec<u8>>>;

/// Host ends of the `WebSocket` of an upgraded invocation: `events` feeds
/// it and `out` yields what it sends, and ends once the invocation does.
#[derive(Debug)]
pub struct SocketEnds {
    pub events: mpsc::UnboundedSender<SocketIn>,
    pub out: mpsc::UnboundedReceiver<SocketOut>,
}

/// Response returned by the function: its whole `body`, or, if its body is
/// a `ReadableStream`, an empty `body` and the `stream` that `finish` feeds.
/// The response of `Deno.upgradeWebSocket` has status 101 and the `socket`
/// that `finish` runs.
#[derive(Debug)]
pub struct InvokeResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub stream: Option<BodyChunks>,
    pub socket: Option<SocketEnds>,
}

/// Why an isolate could not boot or answer.
#[derive(Debug)]
pub enum InvokeError {
    /// The module failed to load or evaluate, or did not call `Deno.serve`
    /// exactly once.
    Boot(String),
    /// The handler threw, rejected or returned something that is not a
    /// `Response`.
    Function(String),
    /// A limit terminated the isolate.
    Limit(Limit),
    /// `verify_jwt` is on and the request has no valid JWT: the function
    /// did not run.
    InvalidJwt,
    /// A `tier: "microvm"` function without a microvm configuration, without
    /// `/dev/kvm` or whose VM could not boot.
    MicrovmUnavailable(String),
    /// The VM of a `tier: "microvm"` function died during the invocation.
    MicrovmCrashed(String),
}

impl InvokeError {
    /// `outcome` of the invocation (vault/CONTRACT.md §4).
    pub fn outcome(&self) -> &'static str {
        match self {
            InvokeError::Boot(_) => "boot_error",
            InvokeError::Function(_) => "function_error",
            InvokeError::Limit(limit) => limit.code(),
            InvokeError::InvalidJwt => "invalid_jwt",
            InvokeError::MicrovmUnavailable(_) => "microvm_unavailable",
            InvokeError::MicrovmCrashed(_) => "microvm_crashed",
        }
    }
}

impl fmt::Display for InvokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InvokeError::Boot(message)
            | InvokeError::Function(message)
            | InvokeError::MicrovmUnavailable(message)
            | InvokeError::MicrovmCrashed(message) => {
                write!(f, "{}: {message}", self.outcome())
            }
            InvokeError::Limit(limit) => f.write_str(limit.code()),
            InvokeError::InvalidJwt => f.write_str(self.outcome()),
        }
    }
}

impl std::error::Error for InvokeError {}

#[derive(Serialize)]
struct RawRequest {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<serde_v8::ToJsBuffer>,
}

#[derive(Deserialize)]
struct RawResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Option<serde_v8::JsBuffer>,
    streaming: bool,
    websocket: bool,
}

pub struct Isolate {
    runtime: JsRuntime,
    loader: Rc<FunctionLoader>,
    handler: Option<v8::Global<v8::Function>>,
    finish: Option<v8::Global<v8::Function>>,
    /// Host directory of `Chispa.tmp`, once bound.
    tmp: Option<PathBuf>,
    raw: v8::UnsafeRawIsolatePtr,
    meter: Arc<Meter>,
}

/// Runs a future with the V8 isolate entered during each of its polls, and
/// accounts the CPU time and heap of each poll to the isolate's meter.
struct Entered<F> {
    raw: v8::UnsafeRawIsolatePtr,
    meter: Arc<Meter>,
    inner: Option<Pin<Box<F>>>,
}

impl<F: Future> Future for Entered<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: `raw` points to the isolate owned by the `Isolate` that the
        // inner future borrows, so it outlives this poll.
        let mut raw = self.raw;
        let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut raw) };
        unsafe { isolate.enter() };
        let meter = self.meter.clone();
        let inner = self
            .inner
            .as_mut()
            .expect("inner future is present until drop");
        let result = meter.account(|| inner.as_mut().poll(cx));
        meter.record_heap(isolate.get_heap_statistics().used_heap_size());
        unsafe { isolate.exit() };
        result
    }
}

impl<F> Drop for Entered<F> {
    fn drop(&mut self) {
        // An unfinished future (cut by a limit) still holds V8 handles.
        if let Some(inner) = self.inner.take() {
            let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&self.raw) };
            unsafe { isolate.enter() };
            drop(inner);
            unsafe { isolate.exit() };
        }
    }
}

impl Drop for Isolate {
    fn drop(&mut self) {
        if let Some(tmp) = &self.tmp {
            let _ = std::fs::remove_dir_all(tmp);
        }
        // `OwnedIsolate::drop` requires it to be the current isolate and
        // exits it.
        unsafe { self.runtime.v8_isolate().enter() };
    }
}

impl Isolate {
    /// Creates an unbound isolate with a heap of at most `memory_mb` MiB,
    /// from the base snapshot or, without it, by evaluating the extensions
    /// from scratch.
    pub fn new(use_snapshot: bool, memory_mb: u64) -> Isolate {
        Isolate::create(use_snapshot, memory_mb, false)
    }

    /// Like `new`, with a `JsRuntimeInspector` for DevTools sessions.
    pub fn new_inspected(use_snapshot: bool, memory_mb: u64) -> Isolate {
        Isolate::create(use_snapshot, memory_mb, true)
    }

    fn create(use_snapshot: bool, memory_mb: u64, inspector: bool) -> Isolate {
        let loader = Rc::new(FunctionLoader::default());
        let (startup_snapshot, residual_js, residual_esm): (_, &'static [_], &'static [_]) =
            if use_snapshot {
                (Some(SNAPSHOT), RESIDUAL_LAZY_JS, RESIDUAL_LAZY_ESM)
            } else {
                (None, &[], &[])
            };
        let heap_max = memory_mb
            .checked_mul(1 << 20)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .unwrap_or(usize::MAX);
        let mut runtime = JsRuntime::new(RuntimeOptions {
            create_params: Some(v8::CreateParams::default().heap_limits(0, heap_max)),
            module_loader: Some(loader.clone()),
            extensions: extension::extensions(),
            startup_snapshot,
            residual_lazy_js_sources: residual_js,
            residual_lazy_esm_sources: residual_esm,
            inspector,
            // Names its context "main realm" for DevTools.
            is_main: inspector,
            ..Default::default()
        });
        // Installs `Deno` and `EdgeRuntime` and removes the internals from
        // the global scope (see src/js/bootstrap.js).
        runtime
            .execute_script("ext:chispa/finalize.js", "globalThis.__chispaFinalize();")
            .expect("chispa bootstrap finalize");
        let meter = Arc::new(Meter::new(runtime.v8_isolate().thread_safe_handle()));
        // Near the heap limit V8 would abort the whole process: terminate
        // the isolate instead and give it room (twice the current limit) to
        // unwind.
        let heap_meter = meter.clone();
        runtime.add_near_heap_limit_callback(move |current, _initial| {
            heap_meter.terminate(Limit::Memory);
            current.saturating_mul(2)
        });
        let raw = unsafe { runtime.v8_isolate().as_raw_isolate_ptr() };
        unsafe { runtime.v8_isolate().exit() };
        Isolate {
            runtime,
            loader,
            handler: None,
            finish: None,
            tmp: None,
            raw,
            meter,
        }
    }

    /// Usage and termination state of this isolate.
    pub fn meter(&self) -> Arc<Meter> {
        self.meter.clone()
    }

    /// Sets where the `console` output of the next invocation goes.
    pub fn set_console(&mut self, sink: ConsoleSink) {
        self.runtime.op_state().borrow_mut().put(sink);
    }

    /// Where new DevTools sessions join this isolate, created with
    /// `new_inspected`.
    pub fn inspector_sessions(&self) -> UnboundedSender<InspectorSessionProxy> {
        self.runtime.inspector().get_session_sender()
    }

    /// Handles the pending messages of the DevTools sessions while no
    /// invocation runs, blocking while paused, and registers `cx` to be
    /// woken by the next one. Only for an isolate made with `new_inspected`.
    pub fn poll_inspector(&mut self, cx: &mut Context<'_>) {
        let mut raw = self.raw;
        // SAFETY: `raw` is the isolate of this runtime, alive while `self` is.
        let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut raw) };
        unsafe { isolate.enter() };
        self.runtime.inspector().poll_sessions_from_event_loop(cx);
        unsafe { isolate.exit() };
    }

    /// Sets the outbound I/O of `fetch` and `Chispa.pg`; the worker installs
    /// it before binding.
    pub fn set_host(&mut self, io: HostIo) {
        self.runtime.op_state().borrow_mut().put(io);
    }

    /// Binds the isolate to a version of `project/function`: its directory,
    /// entrypoint, the environment visible to `Deno.env.get` and the
    /// directory behind `Chispa.tmp`, which must be its own and is removed
    /// with it. Loads and evaluates the entrypoint, which must call
    /// `Deno.serve` exactly once.
    pub async fn bind(
        &mut self,
        (project, function): (&str, &str),
        dir: &Path,
        entrypoint: &str,
        env: HashMap<String, String>,
        tmp: PathBuf,
    ) -> Result<(), InvokeError> {
        let raw = self.raw;
        let meter = self.meter.clone();
        let inner = Some(Box::pin(self.bind_entered(
            (project, function),
            dir,
            entrypoint,
            env,
            tmp,
        )));
        Entered { raw, meter, inner }.await
    }

    async fn bind_entered(
        &mut self,
        (project, function): (&str, &str),
        dir: &Path,
        entrypoint: &str,
        env: HashMap<String, String>,
        tmp: PathBuf,
    ) -> Result<(), InvokeError> {
        let boot = |e: &dyn fmt::Display| InvokeError::Boot(e.to_string());
        if self.handler.is_some() {
            return Err(InvokeError::Boot("isolate is already bound".into()));
        }
        let root = dir
            .canonicalize()
            .map_err(|e| boot(&format!("function directory {}: {e}", dir.display())))?;
        let main = ModuleSpecifier::parse(&module_url(project, function, entrypoint))
            .map_err(|_| boot(&format!("invalid entrypoint {entrypoint:?}")))?;
        self.loader.bind(root, project, function);
        self.runtime.op_state().borrow_mut().put(FunctionEnv(env));
        self.runtime
            .op_state()
            .borrow_mut()
            .put(TmpDir(tmp.clone()));
        self.tmp = Some(tmp);

        let id = self
            .runtime
            .load_main_es_module(&main)
            .await
            .map_err(|e| boot(&e))?;
        let evaluation = self.runtime.mod_evaluate(id);
        self.runtime
            .with_event_loop_promise(Box::pin(evaluation), PollEventLoopOptions::default())
            .await
            .map_err(|e| boot(&e))?;

        let op_state = self.runtime.op_state();
        let mut op_state = op_state.borrow_mut();
        let serve = op_state.borrow_mut::<ServeState>();
        match serve.calls {
            0 => Err(boot(&"the module did not call Deno.serve")),
            1 => {
                self.handler = serve.handler.take();
                self.finish = serve.finish.take();
                Ok(())
            }
            _ => Err(boot(&"Deno.serve was called more than once")),
        }
    }

    /// Calls the handler registered by `Deno.serve` and returns its response,
    /// whose streamed body, if any, only flows during `finish`.
    pub async fn invoke(&mut self, request: InvokeRequest) -> Result<InvokeResponse, InvokeError> {
        let raw = self.raw;
        let meter = self.meter.clone();
        let inner = Some(Box::pin(self.invoke_entered(request)));
        Entered { raw, meter, inner }.await
    }

    async fn invoke_entered(
        &mut self,
        request: InvokeRequest,
    ) -> Result<InvokeResponse, InvokeError> {
        let function = |e: &dyn fmt::Display| InvokeError::Function(e.to_string());
        let handler = self
            .handler
            .clone()
            .ok_or_else(|| InvokeError::Boot("isolate is not bound".into()))?;

        let raw = RawRequest {
            method: request.method,
            url: request.url,
            headers: request.headers,
            body: (!request.body.is_empty()).then(|| request.body.into()),
        };
        let arg = {
            deno_core::scope!(scope, self.runtime);
            let value = serde_v8::to_v8(scope, raw).map_err(|e| function(&e))?;
            v8::Global::new(scope, value)
        };

        // One chunk in flight: the stream waits while the host has not sent
        // the previous one.
        let (chunks, stream) = mpsc::channel(1);
        let sink = BodySink(Box::new(move |chunk| {
            let chunks = chunks.clone();
            Box::pin(async move { chunks.send(chunk).await.is_ok() })
        }));
        self.runtime.op_state().borrow_mut().put(sink);

        let call = self.runtime.call_with_args(&handler, &[arg]);
        let result = self
            .runtime
            .with_event_loop_promise(Box::pin(call), PollEventLoopOptions::default())
            .await
            .map_err(|e| function(&e))?;

        let raw: RawResponse = {
            deno_core::scope!(scope, self.runtime);
            let value = v8::Local::new(scope, result);
            serde_v8::from_v8(scope, value).map_err(|e| function(&e))?
        };
        let stream = if raw.streaming {
            Some(stream)
        } else {
            self.runtime.op_state().borrow_mut().try_take::<BodySink>();
            None
        };
        let socket = raw.websocket.then(|| {
            let (events, events_rx) = mpsc::unbounded_channel();
            let (out_tx, out) = mpsc::unbounded_channel();
            let events_rx = Rc::new(RefCell::new(events_rx));
            let port = SocketPort {
                next: Box::new(move || {
                    let events_rx = events_rx.clone();
                    let next = std::future::poll_fn(move |cx| events_rx.borrow_mut().poll_recv(cx));
                    Box::pin(next) as Pin<Box<dyn Future<Output = Option<SocketIn>>>>
                }),
                send: Box::new(move |message| out_tx.send(message).is_ok()),
            };
            self.runtime.op_state().borrow_mut().put(port);
            SocketEnds { events, out }
        });
        Ok(InvokeResponse {
            status: raw.status,
            headers: raw.headers,
            body: raw.body.map(|body| body.to_vec()).unwrap_or_default(),
            stream,
            socket,
        })
    }

    /// Ends the invocation after `invoke`: sends the streamed body or runs
    /// the `WebSocket` until it closes, if any, and waits until that and
    /// every `EdgeRuntime.waitUntil` promise settle.
    pub async fn finish(&mut self) -> Result<(), InvokeError> {
        let raw = self.raw;
        let meter = self.meter.clone();
        let inner = Some(Box::pin(self.finish_entered()));
        Entered { raw, meter, inner }.await
    }

    async fn finish_entered(&mut self) -> Result<(), InvokeError> {
        let finish = self
            .finish
            .clone()
            .ok_or_else(|| InvokeError::Boot("isolate is not bound".into()))?;
        let call = self.runtime.call(&finish);
        let result = self
            .runtime
            .with_event_loop_promise(Box::pin(call), PollEventLoopOptions::default())
            .await;
        self.runtime.op_state().borrow_mut().try_take::<BodySink>();
        // Unread `fetch` bodies end with the invocation.
        self.runtime
            .op_state()
            .borrow_mut()
            .put(FetchBodies::default());
        // Closes the connection of the socket, if any.
        self.runtime
            .op_state()
            .borrow_mut()
            .try_take::<SocketPort>();
        result
            .map(drop)
            .map_err(|e| InvokeError::Function(e.to_string()))
    }
}
