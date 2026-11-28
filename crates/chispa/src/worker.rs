//! Worker threads (vault/CONTRACT.md §3): each one runs a tokio
//! `current_thread` runtime and owns its isolates, which never leave it. The
//! router sends each invocation to the worker with the fewest active
//! invocations and, among those, to one with a free isolate of that version
//! (vault/CONTRACT.md D20).
//!
//! After a successful invocation the isolate goes back, free, to its
//! version; after an error or a termination by a limit it is destroyed.
//! Pool limits and expiry arrive with the full pool.
//!
//! The wall-clock timer of each invocation runs on the caller's runtime, not
//! on the worker's, because a worker running JS cannot fire its own timers
//! (vault/CONTRACT.md D21).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::sync::oneshot;

use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::isolate::Isolate;
use crate::limits::Limit;
use crate::limits::Meter;
use crate::store::Version;
use crate::store::VersionKey;

/// Result of one invocation.
pub struct Outcome {
    pub result: Result<InvokeResponse, InvokeError>,
    /// CPU time of the isolate during the invocation.
    pub cpu_ms: f64,
    /// Largest V8 heap in use during the invocation.
    pub memory_bytes: usize,
}

struct Job {
    version: Arc<Version>,
    request: InvokeRequest,
    control: Arc<Mutex<Control>>,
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

/// Free isolates per version, as seen by the router.
type IdleCounts = Arc<Mutex<HashMap<VersionKey, usize>>>;

struct Worker {
    jobs: mpsc::UnboundedSender<Job>,
    active: AtomicUsize,
    idle: IdleCounts,
}

pub struct Workers {
    workers: Vec<Worker>,
}

impl Workers {
    /// Starts `count` worker threads whose isolates are created from the
    /// base snapshot if `use_snapshot`.
    pub fn start(count: usize, use_snapshot: bool) -> Workers {
        let workers = (0..count)
            .map(|index| {
                let (jobs, rx) = mpsc::unbounded_channel();
                let idle = IdleCounts::default();
                let thread_idle = idle.clone();
                std::thread::Builder::new()
                    .name(format!("chispa-worker-{index}"))
                    .spawn(move || run(rx, thread_idle, use_snapshot))
                    .expect("spawn worker thread");
                Worker {
                    jobs,
                    active: AtomicUsize::new(0),
                    idle,
                }
            })
            .collect();
        Workers { workers }
    }

    /// Runs `request` on `version` and waits for its outcome, at most its
    /// `wall_ms`.
    pub async fn invoke(&self, version: Arc<Version>, request: InvokeRequest) -> Outcome {
        let key = version.key();
        let worker = self
            .workers
            .iter()
            .min_by_key(|w| {
                let free = w.idle.lock().unwrap().get(&key).is_some_and(|&n| n > 0);
                (w.active.load(Ordering::Relaxed), !free)
            })
            .expect("at least one worker");
        worker.active.fetch_add(1, Ordering::Relaxed);
        let wall = Duration::from_millis(version.limits.wall_ms);
        let control = Arc::new(Mutex::new(Control::default()));
        let (reply, outcome) = oneshot::channel();
        let job = Job {
            version,
            request,
            control: control.clone(),
            reply,
        };
        let outcome = match worker.jobs.send(job) {
            Ok(()) => match tokio::time::timeout(wall, outcome).await {
                Ok(outcome) => outcome.ok(),
                Err(_) => Some(expire(&control)),
            },
            Err(_) => None,
        };
        worker.active.fetch_sub(1, Ordering::Relaxed);
        outcome.unwrap_or_else(|| Outcome {
            result: Err(InvokeError::Function("worker stopped".into())),
            cpu_ms: 0.0,
            memory_bytes: 0,
        })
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

/// Free isolates of one worker, by version.
type Pool = Rc<RefCell<HashMap<VersionKey, Vec<Isolate>>>>;

fn run(mut jobs: mpsc::UnboundedReceiver<Job>, idle: IdleCounts, use_snapshot: bool) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("worker tokio runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async move {
        let pool = Pool::default();
        while let Some(job) = jobs.recv().await {
            tokio::task::spawn_local(handle(job, pool.clone(), idle.clone(), use_snapshot));
        }
    });
}

async fn handle(job: Job, pool: Pool, idle: IdleCounts, use_snapshot: bool) {
    let Job {
        version,
        request,
        control,
        reply,
    } = job;
    let key = version.key();
    let free = {
        let mut pool = pool.borrow_mut();
        // Free isolates of older versions of this function are not used
        // again: destroy them.
        pool.retain(|k, _| k.0 != key.0 || k.1 != key.1 || k.2 >= key.2);
        let free = pool.get_mut(&key).and_then(Vec::pop);
        publish_idle(&pool, &idle);
        free
    };

    let limits = version.limits;
    let (mut isolate, bound) = match free {
        Some(isolate) => (isolate, true),
        None => (Isolate::new(use_snapshot, limits.memory_mb), false),
    };
    let meter = isolate.meter();
    meter.start(limits.cpu_ms);
    {
        let mut control = control.lock().unwrap();
        control.meter = Some(meter.clone());
        if control.expired {
            meter.terminate(Limit::WallClock);
        }
    }

    // Booting a new isolate counts towards the invocation's limits.
    let work = async {
        if !bound {
            isolate
                .bind(&version.dir, &version.entrypoint, version.env.clone())
                .await?;
        }
        isolate.invoke(request).await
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
    if outcome.result.is_ok() {
        let mut pool = pool.borrow_mut();
        pool.entry(key).or_default().push(isolate);
        publish_idle(&pool, &idle);
    } else {
        // Never reused after an error or a termination.
        drop(isolate);
    }
    let _ = reply.send(outcome);
}

fn publish_idle(pool: &HashMap<VersionKey, Vec<Isolate>>, idle: &IdleCounts) {
    let counts = pool
        .iter()
        .filter(|(_, free)| !free.is_empty())
        .map(|(key, free)| (key.clone(), free.len()))
        .collect();
    *idle.lock().unwrap() = counts;
}
