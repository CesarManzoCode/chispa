//! Microvm tier on the host (vault/CONTRACT.md §13): one Firecracker
//! microVM per version of a `tier: "microvm"` function, booted on its first
//! invocation, with `chispa guest` as its init (src/guest.rs).
//!
//! A VM is `firecracker --api-sock <data>/microvm/<vm>/api.sock --id <vm>`,
//! with its stdout and stderr, the serial console of the guest included, in
//! `<data>/microvm/<vm>/firecracker.log`. It is configured through the API
//! (`PUT /boot-source`, `/drives/rootfs`, `/machine-config`, `/vsock`) and
//! started with `PUT /actions` `InstanceStart`. Once the guest answers on
//! the hybrid vsock (`CONNECT 5000\n` to the `uds_path`, then `OK <port>\n`)
//! it gets the files, the env and the project secrets of the function, and
//! every invocation is an HTTP/1.1 request on a new vsock connection.
//!
//! The first VM of the server is booted that way and, once its guest
//! listens and before it gets any function, paused (`PATCH /vm`), saved as
//! a `Full` snapshot in `<data>/microvm/snapshot/` (`PUT /snapshot/create`)
//! and resumed. Every later VM is a Firecracker without configuration that
//! loads that snapshot (`PUT /snapshot/load` with `resume_vm` and its own
//! vsock `uds_path`) and then gets its function.
//!
//! At most `microvm.max_vms` run at once; starting one more stops the least
//! recently used idle VM, and if none is idle the invocation waits until
//! one is. A VM whose Firecracker exits on its own is `crashed`: it is
//! discarded, and so is one whose connection fails before the response
//! (`microvm_crashed`); the next invocation restores another. A drained
//! version, a change of the project secrets, `POST
//! /_chispa/v1/microvm/recycle` and the server shutdown stop VMs. Every
//! boot, snapshot, restore, stop and crash is a line of
//! `<data>/microvm/events.jsonl`.

use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use http_body_util::BodyExt as _;
use http_body_util::Full;
use hyper::Method;
use hyper::Request;
use hyper::Response;
use hyper::body::Bytes;
use hyper::body::Incoming;
use hyper::header::HeaderName;
use hyper::header::HeaderValue;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt as _;
use tokio::net::UnixStream;
use tokio::process::Child;
use tokio::process::Command;
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;

use crate::config::MicrovmConfig;
use crate::guest;
use crate::isolate::InvokeError;
use crate::isolate::InvokeRequest;
use crate::isolate::InvokeResponse;
use crate::limits::Limit;
use crate::secrets::Secrets;
use crate::server::rfc3339;
use crate::store::Version;
use crate::store::VersionKey;
use crate::store::read_files;
use crate::worker::Invocation;
use crate::worker::Outcome;

/// Kernel command line of every guest.
const BOOT_ARGS: &str = "console=ttyS0 reboot=k panic=1 pci=off";
/// CID of every guest on its own vsock device.
const GUEST_CID: u32 = 3;
/// Longest path of a Unix socket (`sun_path` without its NUL).
const SUN_PATH_MAX: usize = 107;
const KVM: &std::ffi::CStr = c"/dev/kvm";
/// How long a new Firecracker gets to open its API socket.
const API_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a started VM gets to boot and listen on vsock.
const GUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(20);
/// The guest enforces `wall_ms` itself; the host waits this much longer
/// for a response before it gives the VM up.
const RESPONSE_MARGIN: Duration = Duration::from_secs(5);
/// How long a cut response waits to learn whether Firecracker exited.
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// Request headers that belong to the client's connection, not to the
/// request; hyper sets its own `content-length`.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-chispa-invocation-id",
];

/// The VMs of the microvm tier.
pub struct MicroVms {
    inner: Arc<Inner>,
}

struct Inner {
    config: MicrovmConfig,
    /// `<data>/microvm/`.
    dir: PathBuf,
    events: Mutex<File>,
    /// The running VM of each version. Held while a VM starts, so the
    /// concurrent first invocations of a version share one VM.
    vms: tokio::sync::Mutex<HashMap<VersionKey, Arc<Vm>>>,
    booted: AtomicU64,
    /// True once `<data>/microvm/snapshot/` holds the snapshot of this
    /// server; only read and set while `vms` is held.
    snapshotted: AtomicBool,
    /// Wakes the invocations waiting for a VM to become idle or to go.
    freed: Arc<Notify>,
}

/// A running Firecracker process.
struct Vm {
    name: String,
    pid: u32,
    /// `uds_path` of its vsock device.
    vsock: PathBuf,
    booted: Instant,
    in_flight: AtomicUsize,
    last_used: Mutex<Instant>,
    /// Asks its supervisor task to kill Firecracker; taken by the first
    /// stop.
    kill: Mutex<Option<oneshot::Sender<()>>>,
    /// True once Firecracker has exited.
    exited: watch::Receiver<bool>,
    freed: Arc<Notify>,
}

impl Vm {
    fn has_exited(&self) -> bool {
        *self.exited.borrow()
    }

    /// Kills Firecracker, unless it exited already, and waits until it has.
    async fn stop(&self) {
        let kill = self.kill.lock().unwrap().take();
        if let Some(kill) = kill {
            let _ = kill.send(());
        }
        let mut exited = self.exited.clone();
        let _ = exited.wait_for(|&exited| exited).await;
    }
}

/// An invocation in flight on a VM: an idle VM is never stopped to make
/// room for another.
struct Busy(Arc<Vm>);

impl Busy {
    fn new(vm: Arc<Vm>) -> Busy {
        vm.in_flight.fetch_add(1, Ordering::SeqCst);
        Busy(vm)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *self.0.last_used.lock().unwrap() = Instant::now();
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.0.freed.notify_waiters();
    }
}

impl MicroVms {
    /// Creates `<data>/microvm/` and opens its `events.jsonl`.
    pub fn open(config: &MicrovmConfig, data: &Path) -> io::Result<MicroVms> {
        let dir = data.join("microvm");
        std::fs::create_dir_all(&dir)?;
        // A snapshot of an earlier server may hold another rootfs or
        // machine configuration: the first VM of this one takes its own.
        let snapshot = dir.join("snapshot");
        if snapshot.exists() {
            std::fs::remove_dir_all(&snapshot)?;
        }
        let events = File::options()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))?;
        Ok(MicroVms {
            inner: Arc::new(Inner {
                config: config.clone(),
                dir,
                events: Mutex::new(events),
                vms: tokio::sync::Mutex::default(),
                booted: AtomicU64::new(0),
                snapshotted: AtomicBool::new(false),
                freed: Arc::default(),
            }),
        })
    }

    /// Runs `request` on the VM of `version`, booting it with the current
    /// `secrets` of its project if it has none.
    pub async fn invoke(
        &self,
        secrets: &Secrets,
        version: Arc<Version>,
        invocation_id: &str,
        request: InvokeRequest,
    ) -> Invocation {
        if !kvm_available() {
            return Invocation::failed(InvokeError::MicrovmUnavailable(format!(
                "{} is not readable and writable",
                KVM.to_string_lossy()
            )));
        }
        let busy = match self.vm_for(&version, secrets).await {
            Ok(busy) => busy,
            Err(message) => return Invocation::failed(InvokeError::MicrovmUnavailable(message)),
        };
        let wait = Duration::from_millis(version.limits.wall_ms) + RESPONSE_MARGIN;
        let response =
            match tokio::time::timeout(wait, forward(&busy.0, invocation_id, request)).await {
                Ok(Ok(response)) => response,
                Ok(Err(message)) => {
                    self.discard(&busy.0).await;
                    let message = format!("{}: {message}", busy.0.name);
                    return Invocation::failed(InvokeError::MicrovmCrashed(message));
                }
                Err(_) => {
                    self.discard(&busy.0).await;
                    return Invocation::failed(InvokeError::Limit(Limit::WallClock));
                }
            };
        match respond(busy, response).await {
            Ok(invocation) => invocation,
            Err((vm, message)) => {
                self.discard(&vm).await;
                let message = format!("{}: {message}", vm.name);
                Invocation::failed(InvokeError::MicrovmCrashed(message))
            }
        }
    }

    /// Stops the VM of the drained version `key`, if it has one.
    pub fn drain(&self, key: &VersionKey) {
        let inner = self.inner.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let vm = inner.vms.lock().await.remove(&key);
            if let Some(vm) = vm {
                vm.stop().await;
                inner.freed.notify_waiters();
            }
        });
    }

    /// Stops the VMs of `project`, or of every project, and returns how
    /// many there were.
    pub async fn stop(&self, project: Option<&str>) -> usize {
        let stopped: Vec<Arc<Vm>> = {
            let mut vms = self.inner.vms.lock().await;
            let keys: Vec<VersionKey> = vms
                .keys()
                .filter(|key| project.is_none_or(|p| key.0 == p))
                .cloned()
                .collect();
            keys.iter().filter_map(|key| vms.remove(key)).collect()
        };
        for vm in &stopped {
            vm.stop().await;
        }
        self.inner.freed.notify_waiters();
        stopped.len()
    }

    /// The running VM of `version`, starting it if needed, with the
    /// invocation counted on it. With `max_vms` running and none idle, it
    /// waits until one is idle or gone.
    async fn vm_for(&self, version: &Version, secrets: &Secrets) -> Result<Busy, String> {
        let key = version.key();
        let mut vms = loop {
            let mut vms = self.inner.vms.lock().await;
            if let Some(vm) = vms.get(&key)
                && !vm.has_exited()
            {
                return Ok(Busy::new(vm.clone()));
            }
            vms.remove(&key);
            if vms.len() < self.inner.config.max_vms {
                break vms;
            }
            let idle = least_recently_used(vms.iter().map(|(key, vm)| {
                let last_used = *vm.last_used.lock().unwrap();
                (key, vm.in_flight.load(Ordering::SeqCst), last_used)
            }))
            .cloned();
            if let Some(idle) = idle {
                if let Some(vm) = vms.remove(&idle) {
                    vm.stop().await;
                }
                break vms;
            }
            // Registered before the map is released, so no wakeup is lost.
            let mut freed = std::pin::pin!(self.inner.freed.notified());
            freed.as_mut().enable();
            drop(vms);
            freed.await;
        };
        let vm = boot(&self.inner, version, secrets).await?;
        vms.insert(key, vm.clone());
        Ok(Busy::new(vm))
    }

    /// Forgets `vm`, if it is still the VM of its version, and stops it.
    async fn discard(&self, vm: &Arc<Vm>) {
        self.inner
            .vms
            .lock()
            .await
            .retain(|_, running| !Arc::ptr_eq(running, vm));
        vm.stop().await;
        self.inner.freed.notify_waiters();
    }
}

/// The key of the idle VM, of `(key, invocations in flight, last use)`,
/// used longest ago: the one to stop when `max_vms` are running.
fn least_recently_used<'a, K>(
    vms: impl IntoIterator<Item = (&'a K, usize, Instant)>,
) -> Option<&'a K> {
    vms.into_iter()
        .filter(|(_, in_flight, _)| *in_flight == 0)
        .min_by_key(|(_, _, last_used)| *last_used)
        .map(|(key, _, _)| key)
}

impl Inner {
    /// Appends `{"ts","vm","pid","event","ms"}` to `events.jsonl`.
    fn event(&self, vm: &Vm, event: &str, elapsed: Duration) {
        let line = json!({
            "ts": rfc3339(SystemTime::now()),
            "vm": vm.name,
            "pid": vm.pid,
            "event": event,
            "ms": (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0,
        });
        let mut events = self.events.lock().unwrap();
        if let Err(e) = events.write_all(format!("{line}\n").as_bytes()) {
            eprintln!("chispa: microvm events.jsonl: {e}");
        }
    }
}

fn kvm_available() -> bool {
    // SAFETY: `access` only reads the NUL-terminated path.
    unsafe { libc::access(KVM.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

/// Launches Firecracker for `version`, boots its VM (and snapshots it) or
/// restores the snapshot, waits for the guest and sends it the function.
async fn boot(inner: &Arc<Inner>, version: &Version, secrets: &Secrets) -> Result<Arc<Vm>, String> {
    let config = &inner.config;
    let name = format!("vm{}", inner.booted.fetch_add(1, Ordering::SeqCst) + 1);
    let dir = inner.dir.join(&name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let api = dir.join("api.sock");
    let vsock = dir.join("v.sock");
    for socket in [&api, &vsock] {
        if socket.as_os_str().len() > SUN_PATH_MAX {
            return Err(format!(
                "{} is longer than {SUN_PATH_MAX} bytes, the limit of a Unix socket path",
                socket.display()
            ));
        }
    }
    let log_path = dir.join("firecracker.log");
    let log = File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let mut command = Command::new(&config.firecracker_bin);
    command
        .arg("--api-sock")
        .arg(&api)
        .arg("--id")
        .arg(&name)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .kill_on_drop(true);
    // SAFETY: the closure only calls `prctl`, which is async-signal-safe.
    // Firecracker dies with chispa even if chispa is killed.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|e| format!("{}: {e}", config.firecracker_bin.display()))?;
    let booted = Instant::now();
    let (kill, killed) = oneshot::channel();
    let (exit, exited) = watch::channel(false);
    let vm = Arc::new(Vm {
        name,
        pid: child.id().unwrap_or(0),
        vsock,
        booted,
        in_flight: AtomicUsize::new(0),
        last_used: Mutex::new(booted),
        kill: Mutex::new(Some(kill)),
        exited,
        freed: inner.freed.clone(),
    });
    tokio::spawn(supervise(
        inner.clone(),
        vm.clone(),
        version.key(),
        child,
        killed,
        exit,
    ));

    let started = if inner.snapshotted.load(Ordering::SeqCst) {
        restore(inner, &vm, &api).await
    } else {
        start(inner, &vm, &api).await
    };
    let ready = match started {
        Ok(()) => {
            retry(&vm, "the guest agent", GUEST_TIMEOUT, || {
                vsock_connect(&vm.vsock)
            })
            .await
        }
        Err(message) => Err(message),
    };
    let sent = match ready {
        Ok(stream) => send_function(stream, version, secrets).await,
        Err(message) => Err(message),
    };
    match sent {
        Ok(()) => Ok(vm),
        Err(message) => {
            vm.stop().await;
            Err(format!(
                "{}: {message} (see {})",
                vm.name,
                log_path.display()
            ))
        }
    }
}

/// Configures and starts the VM of a launched Firecracker and, once its
/// guest listens, snapshots it: pause, `Full` snapshot, resume.
async fn start(inner: &Inner, vm: &Vm, api: &Path) -> Result<(), String> {
    retry(vm, "the Firecracker API socket", API_TIMEOUT, || {
        UnixStream::connect(api)
    })
    .await?;
    for (path, body) in api_calls(&inner.config, &vm.vsock) {
        api_request(api, Method::PUT, path, &body).await?;
    }
    // The guest listens once a connection gets through; the snapshot
    // resets every vsock connection anyway.
    let probe = retry(vm, "the guest agent", GUEST_TIMEOUT, || {
        vsock_connect(&vm.vsock)
    })
    .await?;
    drop(probe);
    inner.event(vm, "boot", vm.booted.elapsed());

    let snapshotting = Instant::now();
    let snapshot = inner.dir.join("snapshot");
    std::fs::create_dir_all(&snapshot).map_err(|e| format!("{}: {e}", snapshot.display()))?;
    let paused = json!({ "state": "Paused" });
    api_request(api, Method::PATCH, "/vm", &paused).await?;
    let created = api_request(
        api,
        Method::PUT,
        "/snapshot/create",
        &snapshot_create_body(&snapshot),
    )
    .await;
    // Resumed even if the snapshot failed, so the VM is not left paused.
    let resumed = json!({ "state": "Resumed" });
    api_request(api, Method::PATCH, "/vm", &resumed).await?;
    created?;
    inner.snapshotted.store(true, Ordering::SeqCst);
    inner.event(vm, "snapshot_created", snapshotting.elapsed());
    Ok(())
}

/// Loads the snapshot in a launched Firecracker and resumes its VM, with
/// its own vsock `uds_path`. `restored` counts from the launch of
/// Firecracker to the answer of `PUT /snapshot/load`.
///
/// Every restored VM loads the same memory file: Firecracker maps it
/// `MAP_PRIVATE`, so a VM's writes go to its own copy-on-write pages and
/// the file, which must stay unchanged, is only read
/// (`docs/snapshotting/snapshot-support.md` at v1.18.0). No copy per VM.
async fn restore(inner: &Inner, vm: &Vm, api: &Path) -> Result<(), String> {
    retry(vm, "the Firecracker API socket", API_TIMEOUT, || {
        UnixStream::connect(api)
    })
    .await?;
    let body = snapshot_load_body(&inner.dir.join("snapshot"), &vm.vsock);
    api_request(api, Method::PUT, "/snapshot/load", &body).await?;
    inner.event(vm, "restored", vm.booted.elapsed());
    Ok(())
}

/// Waits for Firecracker to exit, or kills it when asked, and records
/// which. A VM that exits on its own is `crashed` and leaves the map.
async fn supervise(
    inner: Arc<Inner>,
    vm: Arc<Vm>,
    key: VersionKey,
    mut child: Child,
    killed: oneshot::Receiver<()>,
    exit: watch::Sender<bool>,
) {
    let asked = tokio::select! {
        _ = child.wait() => false,
        _ = killed => true,
    };
    if asked {
        let stopping = Instant::now();
        let _ = child.kill().await;
        inner.event(&vm, "stopped", stopping.elapsed());
        let _ = exit.send(true);
        return;
    }
    inner.event(&vm, "crashed", vm.booted.elapsed());
    // Before taking the map, whose holder may be waiting for this exit.
    let _ = exit.send(true);
    let mut vms = inner.vms.lock().await;
    if vms
        .get(&key)
        .is_some_and(|running| Arc::ptr_eq(running, &vm))
    {
        vms.remove(&key);
    }
    drop(vms);
    inner.freed.notify_waiters();
}

/// Calls `attempt` every `RETRY` until it succeeds, Firecracker exits or
/// `timeout` passes.
async fn retry<T, E, F>(
    vm: &Vm,
    what: &str,
    timeout: Duration,
    mut attempt: impl FnMut() -> F,
) -> Result<T, String>
where
    E: std::fmt::Display,
    F: Future<Output = Result<T, E>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let error = match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if vm.has_exited() {
            return Err(format!("Firecracker exited while waiting for {what}"));
        }
        if Instant::now() > deadline {
            return Err(format!("{what} did not answer in {timeout:?}: {error}"));
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// The Firecracker API calls that configure and start a VM, in order:
/// `(path, JSON body)` of each `PUT`.
fn api_calls(config: &MicrovmConfig, vsock: &Path) -> Vec<(&'static str, Value)> {
    vec![
        (
            "/boot-source",
            json!({
                "kernel_image_path": config.kernel.to_string_lossy(),
                "boot_args": BOOT_ARGS,
            }),
        ),
        (
            "/drives/rootfs",
            json!({
                "drive_id": "rootfs",
                "path_on_host": config.rootfs.to_string_lossy(),
                "is_root_device": true,
                "is_read_only": true,
            }),
        ),
        (
            "/machine-config",
            json!({ "vcpu_count": config.vcpus, "mem_size_mib": config.mem_mib }),
        ),
        (
            "/vsock",
            json!({ "guest_cid": GUEST_CID, "uds_path": vsock.to_string_lossy() }),
        ),
        ("/actions", json!({ "action_type": "InstanceStart" })),
    ]
}

/// Body of `PUT /snapshot/create`: a `Full` snapshot in `dir`.
fn snapshot_create_body(dir: &Path) -> Value {
    json!({
        "snapshot_type": "Full",
        "snapshot_path": dir.join("vm.state").to_string_lossy(),
        "mem_file_path": dir.join("vm.mem").to_string_lossy(),
    })
}

/// Body of `PUT /snapshot/load`: the snapshot in `dir`, its memory from
/// the file, resumed at once and with the vsock device on `vsock`.
fn snapshot_load_body(dir: &Path, vsock: &Path) -> Value {
    json!({
        "snapshot_path": dir.join("vm.state").to_string_lossy(),
        "mem_backend": {
            "backend_type": "File",
            "backend_path": dir.join("vm.mem").to_string_lossy(),
        },
        "resume_vm": true,
        "vsock_override": { "uds_path": vsock.to_string_lossy() },
    })
}

/// `<method> <path>` with `body` on the API socket `api`; any status but
/// 2xx is an error with Firecracker's message.
async fn api_request(api: &Path, method: Method, path: &str, body: &Value) -> Result<(), String> {
    let stream = UnixStream::connect(api)
        .await
        .map_err(|e| format!("{}: {e}", api.display()))?;
    let request = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(hyper::header::HOST, "localhost")
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header(hyper::header::ACCEPT, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|e| e.to_string())?;
    let response = send(stream, request)
        .await
        .map_err(|e| format!("{method} {path}: {e}"))?;
    let status = response.status();
    let text = read_text(response).await;
    if !status.is_success() {
        return Err(format!("{method} {path}: {status} {text}"));
    }
    Ok(())
}

/// Opens a connection to the guest's port on the hybrid vsock `uds_path`.
async fn vsock_connect(uds_path: &Path) -> Result<UnixStream, String> {
    let mut stream = UnixStream::connect(uds_path)
        .await
        .map_err(|e| format!("{}: {e}", uds_path.display()))?;
    stream
        .write_all(format!("CONNECT {}\n", guest::PORT).as_bytes())
        .await
        .map_err(|e| format!("vsock CONNECT: {e}"))?;
    // One byte at a time: whatever follows the line is HTTP.
    let mut line = Vec::new();
    let mut byte = [0u8];
    while line.last() != Some(&b'\n') && line.len() < 64 {
        match stream.read(&mut byte).await {
            Ok(0) => break,
            Ok(_) => line.push(byte[0]),
            Err(e) => return Err(format!("vsock handshake: {e}")),
        }
    }
    let line = String::from_utf8_lossy(&line);
    match parse_handshake(&line) {
        Some(_) => Ok(stream),
        None => Err(format!("vsock handshake answered {line:?}")),
    }
}

/// The host-side port of `OK <port>\n`, Firecracker's answer to a
/// `CONNECT` that reached a listening guest port.
fn parse_handshake(line: &str) -> Option<u32> {
    line.strip_suffix('\n')?.strip_prefix("OK ")?.parse().ok()
}

/// `PUT /_guest/function` with the files of `version` and the secrets of
/// its project, on the vsock connection `stream`.
async fn send_function(
    stream: UnixStream,
    version: &Version,
    secrets: &Secrets,
) -> Result<(), String> {
    let files = read_files(&version.dir)?;
    let secrets = secrets.get(&version.project);
    let body = json!({
        "project": version.project,
        "function": version.function,
        "files": files,
        "secrets": secrets.values,
    });
    let request = Request::put(guest::FUNCTION_PATH)
        .header(hyper::header::HOST, "guest")
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|e| e.to_string())?;
    let response = send(stream, request)
        .await
        .map_err(|e| format!("PUT {}: {e}", guest::FUNCTION_PATH))?;
    let status = response.status();
    let text = read_text(response).await;
    if !status.is_success() {
        return Err(format!("PUT {}: {status} {text}", guest::FUNCTION_PATH));
    }
    Ok(())
}

/// Sends `request` to the guest of `vm` on a new vsock connection, with the
/// host's invocation id, and returns its response head.
async fn forward(
    vm: &Vm,
    invocation_id: &str,
    request: InvokeRequest,
) -> Result<Response<Incoming>, String> {
    let rest = request.url.strip_prefix("http://").unwrap_or(&request.url);
    let (host, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    let mut builder = Request::builder()
        .method(request.method.as_str())
        .uri(path)
        .header(hyper::header::HOST, host)
        .header("x-chispa-invocation-id", invocation_id);
    for (name, value) in &request.headers {
        if HOP_BY_HOP.contains(&name.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            builder = builder.header(name, value);
        }
    }
    let request = builder
        .body(Full::new(Bytes::from(request.body)))
        .map_err(|e| e.to_string())?;
    let stream = vsock_connect(&vm.vsock).await?;
    send(stream, request).await
}

/// The invocation of a guest response: its body whole if it has a length,
/// streamed otherwise, and its outcome from its `x-chispa-error`. A sized
/// body that fails is an error with its VM; a streamed one that is cut
/// ends the invocation with `microvm_crashed` if Firecracker exited and
/// with `function_error` if not.
async fn respond(
    busy: Busy,
    response: Response<Incoming>,
) -> Result<Invocation, (Arc<Vm>, String)> {
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.as_str().to_string(), value)
        })
        .collect();
    let result = match response
        .headers()
        .get("x-chispa-error")
        .and_then(|code| code.to_str().ok())
        .and_then(guest_error)
    {
        Some(error) => Err(error),
        None => Ok(()),
    };
    let sized = response
        .headers()
        .contains_key(hyper::header::CONTENT_LENGTH);
    let mut body = response.into_body();
    if sized {
        let body = match body.collect().await {
            Ok(body) => body.to_bytes().to_vec(),
            Err(e) => return Err((busy.0.clone(), format!("response body: {e}"))),
        };
        drop(busy);
        return Ok(Invocation {
            response: Some(InvokeResponse {
                status,
                headers,
                body,
                stream: None,
                socket: None,
            }),
            outcome: Box::pin(std::future::ready(Outcome {
                result,
                cpu_ms: 0.0,
                memory_bytes: 0,
            })),
        });
    }
    let (chunks, stream) = mpsc::channel(16);
    let outcome = Box::pin(async move {
        let cut = loop {
            match body.frame().await {
                None => {
                    let _ = chunks.send(None).await;
                    break None;
                }
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data()
                        && chunks.send(Some(data.to_vec())).await.is_err()
                    {
                        // The client went away.
                        break None;
                    }
                }
                Some(Err(e)) => break Some(e.to_string()),
            }
        };
        let result = match cut {
            None => result,
            Some(message) => {
                let mut exited = busy.0.exited.clone();
                let _ = tokio::time::timeout(EXIT_GRACE, exited.wait_for(|&e| e)).await;
                let message = format!("{}: the response was cut: {message}", busy.0.name);
                Err(if busy.0.has_exited() {
                    InvokeError::MicrovmCrashed(message)
                } else {
                    InvokeError::Function(message)
                })
            }
        };
        drop(busy);
        Outcome {
            result,
            cpu_ms: 0.0,
            memory_bytes: 0,
        }
    });
    Ok(Invocation {
        response: Some(InvokeResponse {
            status,
            headers,
            body: Vec::new(),
            stream: Some(stream),
            socket: None,
        }),
        outcome,
    })
}

/// The error of an `x-chispa-error` code that the guest answered with.
fn guest_error(code: &str) -> Option<InvokeError> {
    let message = || "in the microvm".to_string();
    match code {
        "boot_error" => Some(InvokeError::Boot(message())),
        "function_error" => Some(InvokeError::Function(message())),
        _ => [Limit::Cpu, Limit::Memory, Limit::WallClock]
            .into_iter()
            .find(|limit| limit.code() == code)
            .map(InvokeError::Limit),
    }
}

/// Sends one HTTP/1.1 request on `io` and returns the response head; the
/// connection runs in its own task until the body is read.
async fn send<I>(io: I, request: Request<Full<Bytes>>) -> Result<Response<Incoming>, String>
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| format!("HTTP handshake: {e}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())
}

async fn read_text(response: Response<Incoming>) -> String {
    match response.into_body().collect().await {
        Ok(body) => String::from_utf8_lossy(&body.to_bytes()).into_owned(),
        Err(e) => format!("(unreadable body: {e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_vsock_handshake() {
        assert_eq!(parse_handshake("OK 1073741824\n"), Some(1_073_741_824));
        assert_eq!(parse_handshake("OK 1073741824"), None);
        assert_eq!(parse_handshake("OK port\n"), None);
        assert_eq!(parse_handshake(""), None);
    }

    #[test]
    fn configures_firecracker_through_its_api() {
        let config = MicrovmConfig {
            firecracker_bin: "/deps/firecracker".into(),
            kernel: "/deps/vmlinux".into(),
            rootfs: "/image/rootfs.ext4".into(),
            max_vms: 3,
            mem_mib: 256,
            vcpus: 1,
        };
        let calls = api_calls(&config, Path::new("/data/microvm/vm1/v.sock"));
        let expected = vec![
            (
                "/boot-source",
                json!({
                    "kernel_image_path": "/deps/vmlinux",
                    "boot_args": "console=ttyS0 reboot=k panic=1 pci=off",
                }),
            ),
            (
                "/drives/rootfs",
                json!({
                    "drive_id": "rootfs",
                    "path_on_host": "/image/rootfs.ext4",
                    "is_root_device": true,
                    "is_read_only": true,
                }),
            ),
            (
                "/machine-config",
                json!({ "vcpu_count": 1, "mem_size_mib": 256 }),
            ),
            (
                "/vsock",
                json!({ "guest_cid": 3, "uds_path": "/data/microvm/vm1/v.sock" }),
            ),
            ("/actions", json!({ "action_type": "InstanceStart" })),
        ];
        assert_eq!(calls, expected);
    }

    #[test]
    fn snapshots_to_and_restores_from_files() {
        let dir = Path::new("/data/microvm/snapshot");
        assert_eq!(
            snapshot_create_body(dir),
            json!({
                "snapshot_type": "Full",
                "snapshot_path": "/data/microvm/snapshot/vm.state",
                "mem_file_path": "/data/microvm/snapshot/vm.mem",
            })
        );
        assert_eq!(
            snapshot_load_body(dir, Path::new("/data/microvm/vm2/v.sock")),
            json!({
                "snapshot_path": "/data/microvm/snapshot/vm.state",
                "mem_backend": {
                    "backend_type": "File",
                    "backend_path": "/data/microvm/snapshot/vm.mem",
                },
                "resume_vm": true,
                "vsock_override": { "uds_path": "/data/microvm/vm2/v.sock" },
            })
        );
    }

    #[test]
    fn maps_the_guest_error_header_to_its_error() {
        assert!(matches!(
            guest_error("boot_error"),
            Some(InvokeError::Boot(_))
        ));
        assert!(matches!(
            guest_error("function_error"),
            Some(InvokeError::Function(_))
        ));
        for limit in [Limit::Cpu, Limit::Memory, Limit::WallClock] {
            assert!(matches!(
                guest_error(limit.code()),
                Some(InvokeError::Limit(l)) if l == limit
            ));
        }
        assert!(guest_error("invalid_jwt").is_none());
        assert!(guest_error("").is_none());
    }

    #[test]
    fn stops_the_idle_vm_used_longest_ago() {
        let now = Instant::now();
        let ago = |ms| now - Duration::from_millis(ms);
        let (a, b, c) = ("a", "b", "c");
        let vms = [(&a, 0, ago(10)), (&b, 1, ago(30)), (&c, 0, ago(20))];
        assert_eq!(least_recently_used(vms), Some(&c));
        let busy = [(&a, 2, ago(10)), (&b, 1, ago(30))];
        assert_eq!(least_recently_used(busy), None);
    }
}
