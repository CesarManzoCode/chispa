//! Worker threads (vault/CONTRACT.md §3): each one runs a tokio
//! `current_thread` runtime and owns its isolates, which never leave it. The
//! router sends each invocation to the worker with the fewest active
//! invocations and, among those, to one with a free isolate of that version
//! (vault/CONTRACT.md D20).
//!
//! Each worker keeps `pool.blank_per_worker` blank isolates, created with
//! the default heap and not bound yet, and refills them in the background
//! after using one; a function with another `memory_mb` creates its own
//! isolate instead. After a successful invocation the isolate goes back,
//! free, to its version (src/pool.rs); after an error or a termination by a
//! limit it is destroyed. Free isolates expire after `pool.idle_ttl_ms` and
//! are evicted, least recently used first, while the process holds more
//! than `pool.max_idle_total` or its RSS passes `pool.rss_high_water_mb`
//! (vault/CONTRACT.md §6). With `pool.enabled=false` every invocation
//! creates an isolate and destroys it afterwards.
//!
//! An isolate is bound with the `env` of its version plus the secrets of
//! its project at that moment, and remembers their generation: once the
//! project's secrets change it is not used again, and its free isolates are
//! destroyed (vault/CONTRACT.md §5). Its `console` output goes to
//! `console.jsonl` through the redacting log.
//!
//! A drained version (src/store.rs) has its free isolates destroyed in every
//! worker, and an isolate of it that becomes free is destroyed too
//! (vault/CONTRACT.md §7).
//!
//! An invocation hands its response to the caller as soon as the handler
//! returns it, and lasts until its streamed body is sent and its
//! `EdgeRuntime.waitUntil` promises settle; until then its isolate stays
//! busy and its CPU limit applies (vault/CONTRACT.md §3 and §8).
//!
//! The wall-clock timer of each invocation runs on the caller's runtime, not
//! on the worker's, because a worker running JS cannot fire its own timers
//! (vault/CONTRACT.md D21). It covers the whole invocation, stream and
//! background tasks included.
//!
//! Each bound isolate gets `<data>/tmp/<isolate-id>/` for `Chispa.tmp`,
//! and outbound I/O that runs on the caller's multi-threaded runtime: `fetch`
//! to the `egress` of its version (src/fetch.rs) and `Chispa.pg` to the
//! `DATABASE_URL` of its project (src/pg.rs).
//!
//! The function named by `--inspect-function` (vault/CONTRACT.md §12)
//! has, on worker 0, one isolate with deno_core's inspector that DevTools
//! sessions join. While a session is open, every invocation of that
//! function runs on that isolate, one at a time and without CPU or
//! wall-clock limits (a breakpoint would exceed them). Between invocations
//! worker 0 keeps handling the messages of its sessions.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::task::Waker;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use deno_core::InspectorSessionProxy;
use deno_core::futures::channel::mpsc::UnboundedSender;
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

use crate::config::PoolConfig;
use crate::extension::ConsoleSink;
use crate::extension::HostIo;
use crate::extension::RESERVED_ENV_PREFIX;
use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::isolate::Isolate;
use crate::limits::Limit;
use crate::limits::Limits;
use crate::limits::Meter;
use crate::pg::DATABASE_URL;
use crate::pg::Postgres;
use crate::pool::WarmPool;
use crate::pool::rss_mb;
use crate::redact::JsonlLog;
use crate::secrets::Secrets;
use crate::server::rfc3339;
use crate::store::Version;
use crate::store::VersionKey;

/// Result of one invocation, once it has ended.
pub struct Outcome {
    pub result: Result<(), InvokeError>,
    /// CPU time of the isolate during the invocation.
    pub cpu_ms: f64,
    /// Largest V8 heap in use during the invocation.
    pub memory_bytes: usize,
}

/// An invocation in flight.
pub struct Invocation {
    /// The handler's response, as soon as it returns it; `None` if the
    /// invocation ended without one, and then `outcome` says why.
    pub response: Option<InvokeResponse>,
    /// Resolves when the invocation ends: after its streamed body and its
    /// background tasks, or when its wall clock runs out. It must be awaited
    /// for the worker to count the invocation as finished.
    pub outcome: Pin<Box<dyn Future<Output = Outcome> + Send>>,
}

impl Invocation {
    /// An invocation that ended with `error` before any response.
    pub fn failed(error: InvokeError) -> Invocation {
        Invocation {
            response: None,
            outcome: Box::pin(std::future::ready(Outcome {
                result: Err(error),
                cpu_ms: 0.0,
                memory_bytes: 0,
            })),
        }
    }
}

struct Job {
    version: Arc<Version>,
    invocation_id: String,
    request: InvokeRequest,
    /// Runs on the inspected isolate, without CPU limit.
    inspected: bool,
    control: Arc<Mutex<Control>>,
    /// Gets the response once the handler returns it; dropped unsent if the
    /// invocation fails first.
    head: oneshot::Sender<InvokeResponse>,
    reply: oneshot::Sender<Outcome>,
}

/// Lets the wall-clock timer reach the isolate running a job. The worker
/// attaches the isolate's meter while the job runs and detaches it before
/// deciding the outcome, so an expiry either terminates the job or misses an
/// isolate that already finished.
#[derive(Default)]
struct Control {
    expired: bool,
    meter: Option<Arc<Meter>>,
}

/// What a worker thread is asked to do.
enum Message {
    Invoke(Job),
    /// Destroy the free isolates of one project, or all of them and the
    /// blank ones, and reply with how many.
    Recycle {
        project: Option<String>,
        reply: oneshot::Sender<usize>,
    },
    /// Destroy the free isolates of a drained version.
    Drain(VersionKey),
    /// Join a DevTools session to the inspected isolate, creating it with
    /// a heap of `memory_mb` if there is none.
    Inspect {
        proxy: InspectorSessionProxy,
        memory_mb: u64,
    },
}

/// The function under `--inspect-function` and its open sessions.
struct Inspect {
    project: String,
    function: String,
    sessions: AtomicUsize,
    /// Its invocations take turns on its single isolate.
    turn: Arc<Semaphore>,
}

impl Inspect {
    /// Invocations of `version` go to the inspected isolate now.
    fn covers(&self, version: &Version) -> bool {
        version.project == self.project
            && version.function == self.function
            && self.sessions.load(Ordering::SeqCst) > 0
    }
}

/// An open DevTools session: counted until dropped.
pub struct Session(Arc<Inspect>);

impl Drop for Session {
    fn drop(&mut self) {
        self.0.sessions.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Free isolates per version, as seen by the router.
type IdleCounts = Arc<Mutex<HashMap<VersionKey, usize>>>;

/// What every worker thread shares with the rest of the process.
struct Shared {
    use_snapshot: bool,
    pool: PoolConfig,
    /// Free bound isolates in every worker.
    idle_total: Arc<AtomicUsize>,
    secrets: Arc<Secrets>,
    console: Arc<JsonlLog>,
    /// `<data>/tmp/`, parent of every isolate's `Chispa.tmp` directory.
    tmp_root: PathBuf,
    /// The multi-threaded runtime where `fetch` and `Chispa.pg` run.
    io: tokio::runtime::Handle,
    pg: Arc<Postgres>,
}

struct Worker {
    jobs: mpsc::UnboundedSender<Message>,
    active: Arc<AtomicUsize>,
    idle: IdleCounts,
}

pub struct Workers {
    workers: Vec<Worker>,
    /// Held while choosing a worker and counting the invocation on it, so
    /// invocations admitted at the same time see each other's load.
    dispatch: Mutex<()>,
    inspect: Option<Arc<Inspect>>,
}

impl Workers {
    /// Starts `count` worker threads whose isolates are created from the
    /// base snapshot if `use_snapshot` and pooled as `pool` says, see the
    /// project `secrets`, write their `console` output to `console` and keep
    /// their `Chispa.tmp` files under `tmp_root`; `inspect` is the
    /// `(project, function)` that DevTools sessions may inspect. Must be
    /// called inside the multi-threaded runtime that will run their
    /// outbound I/O.
    pub fn start(
        count: usize,
        use_snapshot: bool,
        pool: PoolConfig,
        secrets: Arc<Secrets>,
        console: Arc<JsonlLog>,
        tmp_root: PathBuf,
        inspect: Option<(String, String)>,
    ) -> Workers {
        let shared = Arc::new(Shared {
            use_snapshot,
            pool,
            idle_total: Arc::default(),
            secrets,
            console,
            tmp_root,
            io: tokio::runtime::Handle::current(),
            pg: Arc::default(),
        });
        let workers = (0..count)
            .map(|index| {
                let (jobs, rx) = mpsc::unbounded_channel();
                let idle = IdleCounts::default();
                let thread_idle = idle.clone();
                let shared = shared.clone();
                let inspector = index == 0 && inspect.is_some();
                std::thread::Builder::new()
                    .name(format!("chispa-worker-{index}"))
                    .spawn(move || run(rx, thread_idle, shared, inspector))
                    .expect("spawn worker thread");
                Worker {
                    jobs,
                    active: Arc::default(),
                    idle,
                }
            })
            .collect();
        let inspect = inspect.map(|(project, function)| {
            Arc::new(Inspect {
                project,
                function,
                sessions: AtomicUsize::new(0),
                turn: Arc::new(Semaphore::new(1)),
            })
        });
        Workers {
            workers,
            dispatch: Mutex::default(),
            inspect,
        }
    }

    /// Joins a DevTools session to the isolate of the inspected function,
    /// on worker 0, which creates it with a heap of `memory_mb` if needed.
    /// `None` without `--inspect-function`.
    pub fn open_session(&self, proxy: InspectorSessionProxy, memory_mb: u64) -> Option<Session> {
        let inspect = self.inspect.clone()?;
        // Counted before the message, so invocations admitted after it go
        // to worker 0, behind the session.
        inspect.sessions.fetch_add(1, Ordering::SeqCst);
        let session = Session(inspect);
        let _ = self.workers[0]
            .jobs
            .send(Message::Inspect { proxy, memory_mb });
        Some(session)
    }

    /// Destroys the free isolates of `project`, or of every project and the
    /// blank ones, in every worker and returns how many there were.
    pub async fn recycle(&self, project: Option<&str>) -> usize {
        let mut replies = Vec::new();
        for worker in &self.workers {
            let (reply, destroyed) = oneshot::channel();
            let message = Message::Recycle {
                project: project.map(str::to_string),
                reply,
            };
            if worker.jobs.send(message).is_ok() {
                replies.push(destroyed);
            }
        }
        let mut total = 0;
        for destroyed in replies {
            total += destroyed.await.unwrap_or(0);
        }
        total
    }

    /// Destroys the free isolates of the drained version `key` in every
    /// worker. Each worker handles it after the messages sent before it.
    pub fn drain(&self, key: &VersionKey) {
        for worker in &self.workers {
            let _ = worker.jobs.send(Message::Drain(key.clone()));
        }
    }

    /// Runs `request` on `version` and waits for its response, at most its
    /// `wall_ms`; the rest of the invocation, within the same `wall_ms`, is
    /// the returned `outcome`. An inspected invocation waits its turn and
    /// has no `wall_ms`.
    pub async fn invoke(
        &self,
        version: Arc<Version>,
        invocation_id: String,
        request: InvokeRequest,
    ) -> Invocation {
        let key = version.key();
        let turn = match self.inspect.as_ref().filter(|i| i.covers(&version)) {
            Some(inspect) => inspect.turn.clone().acquire_owned().await.ok(),
            None => None,
        };
        let inspected = turn.is_some();
        let dispatch = self.dispatch.lock().unwrap();
        let worker = if inspected {
            &self.workers[0]
        } else {
            self.workers
                .iter()
                .min_by_key(|w| {
                    let free = w.idle.lock().unwrap().get(&key).is_some_and(|&n| n > 0);
                    (w.active.load(Ordering::Relaxed), !free)
                })
                .expect("at least one worker")
        };
        worker.active.fetch_add(1, Ordering::Relaxed);
        drop(dispatch);
        let active = worker.active.clone();
        let deadline = (!inspected)
            .then(|| tokio::time::Instant::now() + Duration::from_millis(version.limits.wall_ms));
        let control = Arc::new(Mutex::new(Control::default()));
        let (head, response) = oneshot::channel();
        let (reply, outcome) = oneshot::channel();
        let job = Job {
            version,
            invocation_id,
            request,
            inspected,
            control: control.clone(),
            head,
            reply,
        };
        // A worker that stopped drops the job, and with it both senders.
        let _ = worker.jobs.send(Message::Invoke(job));
        let response = within(deadline, response).await.and_then(Result::ok);
        let outcome = Box::pin(async move {
            let outcome = match within(deadline, outcome).await {
                Some(outcome) => outcome.ok(),
                None => Some(expire(&control)),
            };
            active.fetch_sub(1, Ordering::Relaxed);
            drop::<Option<OwnedSemaphorePermit>>(turn);
            outcome.unwrap_or_else(|| Outcome {
                result: Err(InvokeError::Function("worker stopped".into())),
                cpu_ms: 0.0,
                memory_bytes: 0,
            })
        });
        Invocation { response, outcome }
    }
}

/// Awaits `future` until `deadline`, if any; `None` if it passed first.
async fn within<F: Future>(deadline: Option<tokio::time::Instant>, future: F) -> Option<F::Output> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
        None => Some(future.await),
    }
}

/// The wall clock of a job ran out: terminates its isolate, if it has one,
/// and returns the outcome. A limit that fired just before keeps its code.
fn expire(control: &Mutex<Control>) -> Outcome {
    let mut control = control.lock().unwrap();
    control.expired = true;
    let (limit, cpu_ms, memory_bytes) = match &control.meter {
        Some(meter) => {
            meter.terminate(Limit::WallClock);
            let limit = meter.exceeded().unwrap_or(Limit::WallClock);
            (limit, meter.cpu_ms(), meter.peak_heap_bytes())
        }
        None => (Limit::WallClock, 0.0, 0),
    };
    Outcome {
        result: Err(InvokeError::Limit(limit)),
        cpu_ms,
        memory_bytes,
    }
}

/// Isolates of one worker thread.
struct Pools {
    warm: RefCell<WarmPool<Isolate>>,
    /// Blank isolates with the default heap, not bound yet.
    blank: RefCell<Vec<Isolate>>,
    refilling: Cell<bool>,
    idle: IdleCounts,
    shared: Arc<Shared>,
    /// The inspected isolate while no invocation uses it (worker 0).
    inspected: RefCell<Option<Inspectee>>,
    /// Where DevTools sessions join the inspected isolate, also while an
    /// invocation uses it; `None` once it is destroyed.
    inspect_sessions: RefCell<Option<UnboundedSender<InspectorSessionProxy>>>,
    /// Wakes the task that polls the free inspected isolate.
    inspect_waker: RefCell<Option<Waker>>,
}

struct Inspectee {
    isolate: Isolate,
    memory_mb: u64,
    /// Version and secrets generation it is bound to, once bound.
    bound: Option<(VersionKey, u64)>,
}

fn run(
    mut jobs: mpsc::UnboundedReceiver<Message>,
    idle: IdleCounts,
    shared: Arc<Shared>,
    inspector: bool,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("worker tokio runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async move {
        let ttl = Duration::from_millis(shared.pool.idle_ttl_ms);
        let warm = WarmPool::new(ttl, shared.pool.max_idle_total, shared.idle_total.clone());
        let pools = Rc::new(Pools {
            warm: RefCell::new(warm),
            blank: RefCell::default(),
            refilling: Cell::new(false),
            idle,
            shared,
            inspected: RefCell::default(),
            inspect_sessions: RefCell::default(),
            inspect_waker: RefCell::default(),
        });
        if pools.shared.pool.enabled {
            refill(&pools);
            tokio::task::spawn_local(sweep(pools.clone()));
        }
        if inspector {
            tokio::task::spawn_local(poll_inspected(pools.clone()));
        }
        while let Some(message) = jobs.recv().await {
            match message {
                Message::Invoke(job) => {
                    tokio::task::spawn_local(handle(job, pools.clone()));
                }
                Message::Recycle { project, reply } => {
                    let mut destroyed = pools.warm.borrow_mut().recycle(project.as_deref());
                    if project.is_none() {
                        destroyed += pools.blank.borrow_mut().drain(..).count();
                    }
                    publish_idle(&pools);
                    let _ = reply.send(destroyed);
                    refill(&pools);
                }
                Message::Drain(key) => {
                    pools.warm.borrow_mut().remove(&key);
                    publish_idle(&pools);
                }
                Message::Inspect { proxy, memory_mb } => {
                    if pools.inspect_sessions.borrow().is_none() {
                        install_inspected(&pools, memory_mb);
                    }
                    // Fails only if the isolate is gone: dropping the proxy
                    // closes the session.
                    if let Some(sessions) = pools.inspect_sessions.borrow().as_ref() {
                        let _ = sessions.unbounded_send(proxy);
                    }
                    wake_inspected(&pools);
                }
            }
        }
    });
}

/// Replaces the inspected isolate, closing the sessions of the old one,
/// with a new unbound one with a heap of `memory_mb`.
fn install_inspected(pools: &Pools, memory_mb: u64) {
    let isolate = Isolate::new_inspected(pools.shared.use_snapshot, memory_mb);
    *pools.inspect_sessions.borrow_mut() = Some(isolate.inspector_sessions());
    *pools.inspected.borrow_mut() = Some(Inspectee {
        isolate,
        memory_mb,
        bound: None,
    });
    wake_inspected(pools);
}

/// Takes the inspected isolate for an invocation of version `key` with the
/// secrets `generation`, and whether it is bound already. One bound to
/// another version or generation, or unbound with another heap, is
/// replaced by a new one.
fn take_inspected(
    pools: &Pools,
    key: &VersionKey,
    generation: u64,
    memory_mb: u64,
) -> (Isolate, bool) {
    let usable = pools
        .inspected
        .borrow()
        .as_ref()
        .is_some_and(|i| match &i.bound {
            Some((k, g)) => k == key && *g == generation,
            None => i.memory_mb == memory_mb,
        });
    if !usable {
        install_inspected(pools, memory_mb);
    }
    let inspectee = pools
        .inspected
        .borrow_mut()
        .take()
        .expect("the inspected isolate was just installed");
    (inspectee.isolate, inspectee.bound.is_some())
}

/// Handles the DevTools messages of the inspected isolate while it is free.
async fn poll_inspected(pools: Rc<Pools>) {
    std::future::poll_fn(|cx| {
        *pools.inspect_waker.borrow_mut() = Some(cx.waker().clone());
        if let Some(inspectee) = pools.inspected.borrow_mut().as_mut() {
            inspectee.isolate.poll_inspector(cx);
        }
        Poll::<()>::Pending
    })
    .await
}

/// Makes `poll_inspected` poll again: after the inspected isolate changes
/// or comes back from an invocation, whose event loop took over its waker.
fn wake_inspected(pools: &Pools) {
    if let Some(waker) = pools.inspect_waker.borrow_mut().take() {
        waker.wake();
    }
}

/// Starts creating blank isolates in the background, unless it is already
/// doing it, until there are `pool.blank_per_worker`.
fn refill(pools: &Rc<Pools>) {
    let shared = &pools.shared;
    let target = if shared.pool.enabled {
        shared.pool.blank_per_worker
    } else {
        0
    };
    if pools.refilling.get() || pools.blank.borrow().len() >= target {
        return;
    }
    pools.refilling.set(true);
    let pools = pools.clone();
    tokio::task::spawn_local(async move {
        while pools.blank.borrow().len() < target {
            // Invocations waiting on this worker run before each creation.
            tokio::task::yield_now().await;
            let isolate = Isolate::new(pools.shared.use_snapshot, Limits::default().memory_mb);
            pools.blank.borrow_mut().push(isolate);
        }
        pools.refilling.set(false);
    });
}

/// Expires and evicts free isolates on a timer.
async fn sweep(pools: Rc<Pools>) {
    let period = Duration::from_millis(pools.shared.pool.idle_ttl_ms.clamp(10, 1000));
    let mut interval = tokio::time::interval(period);
    loop {
        interval.tick().await;
        pools.warm.borrow_mut().expire(Instant::now());
        evict_over_rss(&pools);
        publish_idle(&pools);
    }
}

/// Evicts least recently used free isolates while the RSS of the process
/// passes `pool.rss_high_water_mb`.
fn evict_over_rss(pools: &Pools) {
    let high_water = pools.shared.pool.rss_high_water_mb;
    let mut warm = pools.warm.borrow_mut();
    while rss_mb().is_some_and(|rss| rss > high_water) && warm.evict_lru() {}
}

async fn handle(job: Job, pools: Rc<Pools>) {
    let Job {
        version,
        invocation_id,
        request,
        inspected,
        control,
        head,
        reply,
    } = job;
    let shared = pools.shared.clone();
    let enabled = shared.pool.enabled;
    let key = version.key();
    let limits = version.limits;
    let secrets = shared.secrets.get(&version.project);
    // Free isolates of older versions of this function, or bound with
    // older secrets, are not used again: the pool destroys them.
    let warm = if enabled && !inspected {
        let warm = pools.warm.borrow_mut().take(&key, secrets.generation);
        publish_idle(&pools);
        warm
    } else {
        None
    };
    let (mut isolate, bound) = match warm {
        Some(isolate) => (isolate, true),
        None if inspected => take_inspected(&pools, &key, secrets.generation, limits.memory_mb),
        None => {
            let blank = if enabled && limits.memory_mb == Limits::default().memory_mb {
                pools.blank.borrow_mut().pop()
            } else {
                None
            };
            if blank.is_some() {
                refill(&pools);
            }
            let isolate =
                blank.unwrap_or_else(|| Isolate::new(shared.use_snapshot, limits.memory_mb));
            (isolate, false)
        }
    };
    isolate.set_console(console_sink(&shared, &version, &invocation_id));
    let meter = isolate.meter();
    meter.start(if inspected { u64::MAX } else { limits.cpu_ms });
    {
        let mut control = control.lock().unwrap();
        control.meter = Some(meter.clone());
        if control.expired {
            meter.terminate(Limit::WallClock);
        }
    }

    // Booting a new isolate counts towards the invocation's limits, and so
    // do the streamed body and the background tasks after the response.
    let work = async {
        if !bound {
            let env = bind_env(&version.env, &secrets.values);
            let tmp = shared.tmp_root.join(uuid::Uuid::new_v4().to_string());
            isolate.set_host(HostIo {
                fetch: crate::fetch::fetcher(shared.io.clone(), version.egress.clone()),
                pg: shared.pg.clone().querier(
                    shared.io.clone(),
                    version.project.clone(),
                    secrets.values.get(DATABASE_URL).cloned(),
                ),
            });
            isolate
                .bind(
                    (&version.project, &version.function),
                    &version.dir,
                    &version.entrypoint,
                    env,
                    tmp,
                )
                .await?;
        }
        let response = isolate.invoke(request).await?;
        let _ = head.send(response);
        isolate.finish().await
    };
    let result = tokio::select! {
        biased;
        () = meter.terminated() => Err(InvokeError::Function("terminated".into())),
        result = work => result,
    };

    control.lock().unwrap().meter = None;
    let result = match meter.exceeded() {
        Some(limit) => Err(InvokeError::Limit(limit)),
        None => result,
    };
    let outcome = Outcome {
        result,
        cpu_ms: meter.cpu_ms(),
        memory_bytes: meter.peak_heap_bytes(),
    };
    // The inspected isolate survives an exception, so its sessions do; a
    // boot error or a termination destroys it and closes them.
    if inspected {
        if matches!(outcome.result, Ok(()) | Err(InvokeError::Function(_))) {
            *pools.inspected.borrow_mut() = Some(Inspectee {
                isolate,
                memory_mb: limits.memory_mb,
                bound: Some((key, secrets.generation)),
            });
        } else {
            drop(isolate);
            pools.inspect_sessions.borrow_mut().take();
        }
        wake_inspected(&pools);
        let _ = reply.send(outcome);
        return;
    }
    // Never reused after an error or a termination, once the secrets of
    // its project changed or once its version is drained.
    let current = shared.secrets.get(&version.project).generation;
    if enabled && outcome.result.is_ok() && current == secrets.generation && !version.drained() {
        pools
            .warm
            .borrow_mut()
            .put(key, secrets.generation, isolate, Instant::now());
        evict_over_rss(&pools);
        publish_idle(&pools);
    } else {
        drop(isolate);
    }
    let _ = reply.send(outcome);
}

/// Environment of `Deno.env.get`: the `env` of `function.json` plus the
/// project secrets, which win on a name clash, without reserved names.
fn bind_env(
    env: &HashMap<String, String>,
    secrets: &BTreeMap<String, String>,
) -> HashMap<String, String> {
    env.iter()
        .chain(secrets)
        .filter(|(name, _)| !name.starts_with(RESERVED_ENV_PREFIX))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Sends the `console` output of one invocation to `console.jsonl`.
fn console_sink(shared: &Shared, version: &Version, invocation_id: &str) -> ConsoleSink {
    let console = shared.console.clone();
    let project = version.project.clone();
    let function = version.function.clone();
    let number = version.number;
    let invocation_id = invocation_id.to_string();
    ConsoleSink(Box::new(move |level, message| {
        let line = json!({
            "ts": rfc3339(SystemTime::now()),
            "project": project,
            "function": function,
            "version": number,
            "invocation_id": invocation_id,
            "level": level,
            "message": message,
        });
        console.append(&project, line);
    }))
}

fn publish_idle(pools: &Pools) {
    *pools.idle.lock().unwrap() = pools.warm.borrow().counts();
}
