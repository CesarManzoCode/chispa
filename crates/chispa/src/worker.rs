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
//! An isolate is bound with the `env` of its version plus the secrets of
//! its project at that moment, and remembers their generation: once the
//! project's secrets change it is not used again, and its free isolates are
//! destroyed (vault/CONTRACT.md §5). Its `console` output goes to
//! `console.jsonl` through the redacting log.
//!
//! The wall-clock timer of each invocation runs on the caller's runtime, not
//! on the worker's, because a worker running JS cannot fire its own timers
//! (vault/CONTRACT.md D21).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;

use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

use crate::extension::ConsoleSink;
use crate::extension::RESERVED_ENV_PREFIX;
use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::isolate::Isolate;
use crate::limits::Limit;
use crate::limits::Meter;
use crate::redact::JsonlLog;
use crate::secrets::Secrets;
use crate::server::rfc3339;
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
    invocation_id: String,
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

/// What a worker thread is asked to do.
enum Message {
    Invoke(Job),
    /// Destroy the free isolates of one project, or all of them, and reply
    /// with how many.
    Recycle {
        project: Option<String>,
        reply: oneshot::Sender<usize>,
    },
}

/// Free isolates per version, as seen by the router.
type IdleCounts = Arc<Mutex<HashMap<VersionKey, usize>>>;

/// What every worker thread shares with the rest of the process.
struct Shared {
    use_snapshot: bool,
    secrets: Arc<Secrets>,
    console: Arc<JsonlLog>,
}

struct Worker {
    jobs: mpsc::UnboundedSender<Message>,
    active: AtomicUsize,
    idle: IdleCounts,
}

pub struct Workers {
    workers: Vec<Worker>,
}

impl Workers {
    /// Starts `count` worker threads whose isolates are created from the
    /// base snapshot if `use_snapshot`, see the project `secrets` and write
    /// their `console` output to `console`.
    pub fn start(
        count: usize,
        use_snapshot: bool,
        secrets: Arc<Secrets>,
        console: Arc<JsonlLog>,
    ) -> Workers {
        let shared = Arc::new(Shared {
            use_snapshot,
            secrets,
            console,
        });
        let workers = (0..count)
            .map(|index| {
                let (jobs, rx) = mpsc::unbounded_channel();
                let idle = IdleCounts::default();
                let thread_idle = idle.clone();
                let shared = shared.clone();
                std::thread::Builder::new()
                    .name(format!("chispa-worker-{index}"))
                    .spawn(move || run(rx, thread_idle, shared))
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

    /// Destroys the free isolates of `project`, or of every project, in
    /// every worker and returns how many there were.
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

    /// Runs `request` on `version` and waits for its outcome, at most its
    /// `wall_ms`.
    pub async fn invoke(
        &self,
        version: Arc<Version>,
        invocation_id: String,
        request: InvokeRequest,
    ) -> Outcome {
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
            invocation_id,
            request,
            control: control.clone(),
            reply,
        };
        let outcome = match worker.jobs.send(Message::Invoke(job)) {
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

/// A free isolate and the generation of the secrets it was bound with.
struct Free {
    isolate: Isolate,
    generation: u64,
}

/// Free isolates of one worker, by version.
type Pool = Rc<RefCell<HashMap<VersionKey, Vec<Free>>>>;

fn run(mut jobs: mpsc::UnboundedReceiver<Message>, idle: IdleCounts, shared: Arc<Shared>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("worker tokio runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async move {
        let pool = Pool::default();
        while let Some(message) = jobs.recv().await {
            match message {
                Message::Invoke(job) => {
                    tokio::task::spawn_local(handle(
                        job,
                        pool.clone(),
                        idle.clone(),
                        shared.clone(),
                    ));
                }
                Message::Recycle { project, reply } => {
                    let mut pool = pool.borrow_mut();
                    let mut destroyed = 0;
                    pool.retain(|key, free| {
                        let matches = project.as_ref().is_none_or(|p| *p == key.0);
                        if matches {
                            destroyed += free.len();
                        }
                        !matches
                    });
                    publish_idle(&pool, &idle);
                    let _ = reply.send(destroyed);
                }
            }
        }
    });
}

async fn handle(job: Job, pool: Pool, idle: IdleCounts, shared: Arc<Shared>) {
    let Job {
        version,
        invocation_id,
        request,
        control,
        reply,
    } = job;
    let key = version.key();
    let secrets = shared.secrets.get(&version.project);
    let free = {
        let mut pool = pool.borrow_mut();
        // Free isolates of older versions of this function, or bound with
        // older secrets, are not used again: destroy them.
        pool.retain(|k, _| k.0 != key.0 || k.1 != key.1 || k.2 >= key.2);
        if let Some(free) = pool.get_mut(&key) {
            free.retain(|f| f.generation == secrets.generation);
        }
        let free = pool.get_mut(&key).and_then(Vec::pop);
        publish_idle(&pool, &idle);
        free
    };

    let limits = version.limits;
    let (mut isolate, bound) = match free {
        Some(free) => (free.isolate, true),
        None => (Isolate::new(shared.use_snapshot, limits.memory_mb), false),
    };
    isolate.set_console(console_sink(&shared, &version, &invocation_id));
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
            let env = bind_env(&version.env, &secrets.values);
            isolate.bind(&version.dir, &version.entrypoint, env).await?;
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
    // Never reused after an error or a termination, nor once the secrets
    // of its project changed.
    let current = shared.secrets.get(&version.project).generation;
    if outcome.result.is_ok() && current == secrets.generation {
        let mut pool = pool.borrow_mut();
        pool.entry(key).or_default().push(Free {
            isolate,
            generation: secrets.generation,
        });
        publish_idle(&pool, &idle);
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

fn publish_idle(pool: &HashMap<VersionKey, Vec<Free>>, idle: &IdleCounts) {
    let counts = pool
        .iter()
        .filter(|(_, free)| !free.is_empty())
        .map(|(key, free)| (key.clone(), free.len()))
        .collect();
    *idle.lock().unwrap() = counts;
}
