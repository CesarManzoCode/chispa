//! `chispa guest` (vault/CONTRACT.md §13): the agent inside a microVM, run
//! as its init. It mounts `proc`, `devtmpfs` on `/dev`, `sysfs` and a
//! `tmpfs` on `/tmp` (the root drive is read-only), reaps orphaned
//! processes, and runs the isolate tier with one worker on HTTP over vsock
//! port 5000 (src/server.rs, `Guest`).
//!
//! The host sends the function once the guest listens: `PUT
//! /_guest/function` with `{"project","function","files","secrets"}`. Its
//! `function.json` is rewritten to run here as `tier: "isolate"`, without
//! `schedule` (the host fires the runs) and with `limits.memory_mb` capped
//! at 128 MiB. Every other request is an invocation of that function, with
//! the same routing, limits and errors as on the host.
//!
//! The data directory is `/tmp/data/`; its `invocations.jsonl` and
//! `console.jsonl` are links to `/dev/console`, so the guest's logs, still
//! redacted with the project secrets, go to the serial console, which the
//! host keeps in the VM's `firecracker.log`.

use std::ffi::CStr;
use std::path::Path;

use serde_json::Value;
use tokio::signal::unix::SignalKind;
use tokio::signal::unix::signal;
use tokio_vsock::VMADDR_CID_ANY;
use tokio_vsock::VsockAddr;
use tokio_vsock::VsockListener;

use crate::config::Config;
use crate::config::PoolConfig;
use crate::limits::Limits;
use crate::server::Guest;

/// Guest vsock port of the agent.
pub const PORT: u32 = 5000;
/// Where the host sends the function.
pub const FUNCTION_PATH: &str = "/_guest/function";
/// Largest heap of a function inside a microVM.
pub const MAX_MEMORY_MB: u64 = 128;
const DATA: &str = "/tmp/data";
const CONSOLE: &str = "/dev/console";

/// Runs the agent until the process ends; as PID 1 it never returns
/// unless setting up fails.
pub fn run() -> Result<(), String> {
    let init = std::process::id() == 1;
    mount_filesystems();
    if init {
        reopen_console();
    }
    let logs = Path::new(DATA).join("logs");
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    for log in ["invocations.jsonl", "console.jsonl"] {
        let link = logs.join(log);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(CONSOLE, &link)
            .map_err(|e| format!("{}: {e}", link.display()))?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(serve())
}

/// Serves the host on vsock until the process ends.
async fn serve() -> Result<(), String> {
    tokio::spawn(reap_orphans());
    let guest =
        Guest::open(&config(), Path::new(DATA)).map_err(|e| format!("guest runtime: {e}"))?;
    let listener = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, PORT))
        .map_err(|e| format!("vsock port {PORT}: {e}"))?;
    println!("chispa guest listening vsock port {PORT}");
    loop {
        match listener.accept().await {
            Ok((stream, _)) => guest.serve(stream),
            Err(e) => eprintln!("chispa guest: accept: {e}"),
        }
    }
}

/// The isolate tier inside a VM: one worker, one isolate per function at a
/// time and no blank pool, so a VM of 256 MiB holds a 128 MiB heap.
fn config() -> Config {
    Config {
        workers: 1,
        max_isolates_per_function: 1,
        pool: PoolConfig {
            blank_per_worker: 0,
            ..PoolConfig::default()
        },
        ..Config::default()
    }
}

/// `function.json` as it runs inside the VM.
pub fn manifest(text: &str) -> Result<String, String> {
    let mut manifest: Value =
        serde_json::from_str(text).map_err(|e| format!("function.json: {e}"))?;
    let object = manifest
        .as_object_mut()
        .ok_or("function.json is not an object")?;
    object.insert("tier".into(), "isolate".into());
    object.insert("schedule".into(), Value::Null);
    let limits = object
        .entry("limits")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .ok_or("function.json: limits is not an object")?;
    let memory_mb = limits
        .get("memory_mb")
        .and_then(Value::as_u64)
        .unwrap_or(Limits::default().memory_mb);
    limits.insert("memory_mb".into(), memory_mb.min(MAX_MEMORY_MB).into());
    Ok(manifest.to_string())
}

fn mount_filesystems() {
    let mounts: [(&CStr, &CStr, &CStr, libc::c_ulong, &CStr); 4] = [
        (
            c"proc",
            c"/proc",
            c"proc",
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            c"",
        ),
        (
            c"devtmpfs",
            c"/dev",
            c"devtmpfs",
            libc::MS_NOSUID,
            c"mode=0755",
        ),
        (
            c"sysfs",
            c"/sys",
            c"sysfs",
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            c"",
        ),
        (
            c"tmpfs",
            c"/tmp",
            c"tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=1777",
        ),
    ];
    for (source, target, fstype, flags, data) in mounts {
        // SAFETY: every pointer is a NUL-terminated string that outlives the
        // call.
        let mounted = unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                fstype.as_ptr(),
                flags,
                data.as_ptr().cast(),
            )
        };
        if mounted != 0 {
            eprintln!(
                "chispa guest: mount {}: {}",
                target.to_string_lossy(),
                std::io::Error::last_os_error()
            );
        }
    }
}

/// Points stdin, stdout and stderr at `/dev/console`, the serial console,
/// in case the kernel could not open it for init.
fn reopen_console() {
    // SAFETY: plain syscalls on a NUL-terminated path and on descriptors
    // this process owns.
    unsafe {
        let console = libc::open(c"/dev/console".as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if console < 0 {
            return;
        }
        for fd in 0..3 {
            libc::dup2(console, fd);
        }
        if console > 2 {
            libc::close(console);
        }
    }
}

/// As PID 1, reaps every child that exits, its own or orphaned.
async fn reap_orphans() {
    let Ok(mut children) = signal(SignalKind::child()) else {
        return;
    };
    while children.recv().await.is_some() {
        // SAFETY: `waitpid` with a null status pointer only reaps.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_the_function_as_an_isolate_with_a_capped_heap() {
        let manifest = manifest(
            r#"{"entrypoint":"index.ts","tier":"microvm","limits":{"memory_mb":256,"cpu_ms":50},"schedule":{"interval_ms":100}}"#,
        )
        .unwrap();
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(
            manifest,
            serde_json::json!({
                "entrypoint": "index.ts",
                "tier": "isolate",
                "limits": { "memory_mb": 128, "cpu_ms": 50 },
                "schedule": null,
            })
        );
    }
}
