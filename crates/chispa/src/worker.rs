//! Worker threads (vault/CONTRACT.md §3): each one runs a tokio
//! `current_thread` runtime and owns its isolates, which never leave it. The
//! router sends each invocation to the worker that has a free isolate of
//! that version or, if none has, to the one with the fewest active
//! invocations.
//!
//! After a successful invocation the isolate goes back, free, to its
//! version; after an error it is destroyed. Pool limits and expiry arrive
//! with the full pool.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use tokio::sync::mpsc;
use tokio::sync::oneshot;

use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::isolate::Isolate;
use crate::store::Version;
use crate::store::VersionKey;

/// Result of one invocation.
pub struct Outcome {
    pub result: Result<InvokeResponse, InvokeError>,
    /// V8 heap in use when the invocation ended.
    pub memory_bytes: usize,
}

struct Job {
    version: Arc<Version>,
    request: InvokeRequest,
    reply: oneshot::Sender<Outcome>,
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

    /// Runs `request` on `version` and waits for its outcome.
    pub async fn invoke(&self, version: Arc<Version>, request: InvokeRequest) -> Outcome {
        let key = version.key();
        let worker = self
            .workers
            .iter()
            .find(|w| w.idle.lock().unwrap().get(&key).is_some_and(|&n| n > 0))
            .or_else(|| {
                self.workers
                    .iter()
                    .min_by_key(|w| w.active.load(Ordering::Relaxed))
            })
            .expect("at least one worker");
        worker.active.fetch_add(1, Ordering::Relaxed);
        let (reply, outcome) = oneshot::channel();
        let job = Job {
            version,
            request,
            reply,
        };
        let outcome = match worker.jobs.send(job) {
            Ok(()) => outcome.await.ok(),
            Err(_) => None,
        };
        worker.active.fetch_sub(1, Ordering::Relaxed);
        outcome.unwrap_or_else(|| Outcome {
            result: Err(InvokeError::Function("worker stopped".into())),
            memory_bytes: 0,
        })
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
    let version = job.version;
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

    let mut isolate = match free {
        Some(isolate) => isolate,
        None => {
            let mut isolate = Isolate::new(use_snapshot);
            if let Err(error) = isolate
                .bind(&version.dir, &version.entrypoint, version.env.clone())
                .await
            {
                let memory_bytes = isolate.used_heap_bytes();
                drop(isolate);
                let _ = job.reply.send(Outcome {
                    result: Err(error),
                    memory_bytes,
                });
                return;
            }
            isolate
        }
    };

    let result = isolate.invoke(job.request).await;
    let memory_bytes = isolate.used_heap_bytes();
    if result.is_ok() {
        let mut pool = pool.borrow_mut();
        pool.entry(key).or_default().push(isolate);
        publish_idle(&pool, &idle);
    } else {
        drop(isolate);
    }
    let _ = job.reply.send(Outcome {
        result,
        memory_bytes,
    });
}

fn publish_idle(pool: &HashMap<VersionKey, Vec<Isolate>>, idle: &IdleCounts) {
    let counts = pool
        .iter()
        .filter(|(_, free)| !free.is_empty())
        .map(|(key, free)| (key.clone(), free.len()))
        .collect();
    *idle.lock().unwrap() = counts;
}
