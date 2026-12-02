//! Per-invocation limits of heap, CPU and wall clock (vault/CONTRACT.md §3
//! and §4).
//!
//! Every isolate has a `Meter`, shared with the threads that may terminate
//! it: the CPU watchdog, the near-heap-limit callback and the wall-clock
//! timer. The first limit to fire wins, calls `terminate_execution` and wakes
//! the worker, which destroys the isolate.
//!
//! CPU accounting: around each poll of an isolate's work, its worker adds
//! the delta of `CLOCK_THREAD_CPUTIME_ID` to the invocation and publishes
//! which meter is polling. A single watchdog thread reads every worker's CPU
//! clock each 5 ms and terminates the polling invocation once it is over its
//! `cpu_ms`. Waiting for I/O happens outside polls and does not count.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::Weak;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use deno_core::v8;
use serde::Deserialize;
use tokio::sync::Notify;

/// `limits` of `function.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub memory_mb: u64,
    pub cpu_ms: u64,
    pub wall_ms: u64,
}

/// Smallest heap accepted (vault/CONTRACT.md D22).
pub const MIN_MEMORY_MB: u64 = 32;

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            memory_mb: 256,
            cpu_ms: 2000,
            wall_ms: 150_000,
        }
    }
}

impl Limits {
    pub fn check(&self) -> Result<(), String> {
        if self.memory_mb < MIN_MEMORY_MB {
            return Err(format!("limits.memory_mb must be at least {MIN_MEMORY_MB}"));
        }
        if self.cpu_ms == 0 || self.wall_ms == 0 {
            return Err("limits.cpu_ms and limits.wall_ms must be at least 1".into());
        }
        Ok(())
    }
}

/// A limit that terminated an invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Cpu = 1,
    Memory = 2,
    WallClock = 3,
}

impl Limit {
    /// `outcome` and `x-chispa-error` code.
    pub fn code(self) -> &'static str {
        match self {
            Limit::Cpu => "cpu_time_exceeded",
            Limit::Memory => "memory_limit_exceeded",
            Limit::WallClock => "wall_clock_exceeded",
        }
    }

    /// HTTP status when no header was sent yet.
    pub fn status(self) -> u16 {
        match self {
            Limit::Cpu | Limit::Memory => 546,
            Limit::WallClock => 504,
        }
    }

    fn from_u8(value: u8) -> Option<Limit> {
        match value {
            1 => Some(Limit::Cpu),
            2 => Some(Limit::Memory),
            3 => Some(Limit::WallClock),
            _ => None,
        }
    }
}

/// Usage and termination state of one isolate. CPU and peak heap are reset
/// at the start of each invocation; a termination is final, because a
/// terminated isolate is destroyed.
pub struct Meter {
    handle: v8::IsolateHandle,
    cpu_limit_ns: AtomicU64,
    cpu_ns: AtomicU64,
    peak_heap: AtomicUsize,
    exceeded: AtomicU8,
    terminated: Notify,
}

impl Meter {
    /// A meter without CPU limit until `start`.
    pub fn new(handle: v8::IsolateHandle) -> Meter {
        Meter {
            handle,
            cpu_limit_ns: AtomicU64::new(u64::MAX),
            cpu_ns: AtomicU64::new(0),
            peak_heap: AtomicUsize::new(0),
            exceeded: AtomicU8::new(0),
            terminated: Notify::new(),
        }
    }

    /// Starts accounting a new invocation with its CPU limit.
    pub fn start(&self, cpu_ms: u64) {
        self.cpu_ns.store(0, Ordering::SeqCst);
        self.peak_heap.store(0, Ordering::SeqCst);
        self.cpu_limit_ns
            .store(cpu_ms.saturating_mul(1_000_000), Ordering::SeqCst);
    }

    /// Terminates the isolate for `limit` unless another limit already did.
    pub fn terminate(&self, limit: Limit) {
        if self
            .exceeded
            .compare_exchange(0, limit as u8, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.handle.terminate_execution();
            self.terminated.notify_one();
        }
    }

    /// The limit that terminated the isolate, if any.
    pub fn exceeded(&self) -> Option<Limit> {
        Limit::from_u8(self.exceeded.load(Ordering::SeqCst))
    }

    /// Resolves once the isolate has been terminated.
    pub async fn terminated(&self) {
        self.terminated.notified().await
    }

    /// CPU time of the current invocation.
    pub fn cpu_ms(&self) -> f64 {
        self.cpu_ns.load(Ordering::SeqCst) as f64 / 1e6
    }

    /// Largest V8 heap in use seen during the current invocation.
    pub fn peak_heap_bytes(&self) -> usize {
        self.peak_heap.load(Ordering::SeqCst)
    }

    pub(crate) fn record_heap(&self, used: usize) {
        self.peak_heap.fetch_max(used, Ordering::SeqCst);
    }

    /// Runs one poll of the isolate's work on the current thread, adding its
    /// CPU time to the invocation and exposing it to the watchdog meanwhile.
    pub(crate) fn account<R>(self: &Arc<Meter>, poll: impl FnOnce() -> R) -> R {
        WORKER_CLOCK.with(|worker| {
            let started = cpu_ns(libc::CLOCK_THREAD_CPUTIME_ID);
            *worker.polling.lock().unwrap() = Some((self.clone(), started));
            let result = poll();
            worker.polling.lock().unwrap().take();
            let spent = cpu_ns(libc::CLOCK_THREAD_CPUTIME_ID).saturating_sub(started);
            let used = self.cpu_ns.fetch_add(spent, Ordering::SeqCst) + spent;
            if used > self.cpu_limit_ns.load(Ordering::SeqCst) {
                self.terminate(Limit::Cpu);
            }
            result
        })
    }
}

// --- Watchdog ----------------------------------------------------------------

const WATCH_PERIOD: Duration = Duration::from_millis(5);

/// What the watchdog sees of one thread that runs isolates.
struct WorkerClock {
    /// CPU clock of the thread, from `pthread_getcpuclockid`.
    clock: libc::clockid_t,
    /// Meter of the isolate being polled and the thread CPU time when the
    /// poll started.
    polling: Mutex<Option<(Arc<Meter>, u64)>>,
}

thread_local! {
    static WORKER_CLOCK: Arc<WorkerClock> = WorkerClock::register();
}

static WORKERS: Mutex<Vec<Weak<WorkerClock>>> = Mutex::new(Vec::new());
static WATCHDOG: Once = Once::new();

impl WorkerClock {
    /// Registers the current thread with the watchdog, starting it once per
    /// process.
    fn register() -> Arc<WorkerClock> {
        let mut clock = libc::CLOCK_THREAD_CPUTIME_ID;
        // SAFETY: `pthread_self` is the calling thread and `clock` a valid
        // out pointer.
        let status = unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut clock) };
        assert_eq!(status, 0, "pthread_getcpuclockid failed");
        let worker = Arc::new(WorkerClock {
            clock,
            polling: Mutex::new(None),
        });
        WATCHDOG.call_once(|| {
            std::thread::Builder::new()
                .name("chispa-watchdog".into())
                .spawn(watch)
                .expect("spawn watchdog thread");
        });
        WORKERS.lock().unwrap().push(Arc::downgrade(&worker));
        worker
    }

    /// Terminates the polling invocation if it is over its CPU limit.
    fn check(&self) {
        let polling = self.polling.lock().unwrap();
        if let Some((meter, started)) = polling.as_ref() {
            let running = cpu_ns(self.clock).saturating_sub(*started);
            let used = meter.cpu_ns.load(Ordering::SeqCst) + running;
            if used > meter.cpu_limit_ns.load(Ordering::SeqCst) {
                meter.terminate(Limit::Cpu);
            }
        }
    }
}

fn watch() {
    loop {
        std::thread::sleep(WATCH_PERIOD);
        let workers: Vec<Arc<WorkerClock>> = {
            let mut workers = WORKERS.lock().unwrap();
            workers.retain(|w| w.strong_count() > 0);
            workers.iter().filter_map(Weak::upgrade).collect()
        };
        for worker in workers {
            worker.check();
        }
    }
}

/// Nanoseconds of `clock`.
fn cpu_ns(clock: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
