"""microvm_memory.py: a microVM function that allocates without end is cut
with 546 `memory_limit_exceeded` and touches neither the host nor the VM of
another function (vault/CONTRACT.md section 13).

Exits 77 if /dev/kvm is missing or not readable and writable. Otherwise it
builds the guest image, starts the server with the `microvm` configuration
and deploys two `tier: "microvm"` functions, each in its own VM: `hog`
(`memory_mb: 64`, allocates without end) and `steady` (fixed text). It
takes the PID of the host `Popen` and the Firecracker PID of the VM of
`steady` (from `events.jsonl`, checked in `/proc/<pid>/cmdline`) before and
after; while `hog` is in flight a thread requests `steady` without pause,
and then 5 more requests follow. Writes `result.json` with
`{"hog_status","hog_error","steady_all_200","steady_count"}`, `pids.json`
with `{"host_before","host_after","vm_b_before","vm_b_after"}` and a copy of
`events.jsonl`, and exits 0 only if `hog` got 546 `memory_limit_exceeded`,
every `steady` request (at least 10) got 200 and no PID changed.
"""

import os
import shutil
import subprocess
import sys
import threading
from pathlib import Path

import harness

NAME = "microvm_memory"
KVM = "/dev/kvm"
MICROVM = {"tier": "microvm"}


def firecracker_pid(events, vm):
    """PID of the Firecracker of `vm` if `events.jsonl` has it started and
    not stopped or crashed, and `/proc/<pid>/cmdline` is Firecracker's."""
    pid = None
    for row in harness.read_jsonl(events):
        if row.get("vm") != vm:
            continue
        if row.get("event") in ("boot", "restored"):
            pid = row.get("pid")
        elif row.get("event") in ("stopped", "crashed"):
            pid = None
    if pid is None:
        return None
    try:
        cmdline = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return None
    return pid if b"firecracker" in cmdline else None


def main():
    if not os.path.exists(KVM) or not os.access(KVM, os.R_OK | os.W_OK):
        print(f"{NAME}: {KVM} is not readable and writable", file=sys.stderr)
        return 77
    firecracker = harness.ensure_dep("firecracker")
    kernel = harness.ensure_dep("vmlinux")
    binary = harness.ensure_binary()
    out = harness.artifacts_dir(NAME)
    image = out / "image"
    if image.exists():
        shutil.rmtree(image)
    subprocess.run(
        [binary, "microvm", "build-image", "--out", image], cwd=harness.ROOT, check=True
    )
    config = {
        "microvm": {
            "firecracker_bin": str(firecracker),
            "kernel": str(kernel),
            "rootfs": str(image / "rootfs.ext4"),
        }
    }
    steady_rows = []
    with harness.Server(NAME, config) as server:
        events = server.data / "microvm" / "events.jsonl"
        server.deploy("mem", "hog", "hog", MICROVM)
        server.deploy("mem", "steady", "healthy", MICROVM)
        # The first request starts the VM of `steady`: the last VM started.
        steady_rows.append(harness.timed_request(server, "steady", "/mem/steady", 120))
        started = [
            row
            for row in harness.read_jsonl(events)
            if row.get("event") in ("boot", "restored")
        ]
        vm_b = started[-1]["vm"] if started else None
        host_before = server.popen_pid()
        vm_b_before = firecracker_pid(events, vm_b)

        done = threading.Event()

        def hammer():
            while not done.is_set():
                steady_rows.append(
                    harness.timed_request(server, "steady", "/mem/steady")
                )

        thread = threading.Thread(target=hammer)
        thread.start()
        hog = harness.timed_request(server, "hog", "/mem/hog", 120)
        done.set()
        thread.join()
        for _ in range(5):
            steady_rows.append(harness.timed_request(server, "steady", "/mem/steady"))
        host_after = server.popen_pid()
        vm_b_after = firecracker_pid(events, vm_b)
        if events.exists():
            shutil.copy(events, out / "events.jsonl")

    steady_all_200 = all(row["status"] == 200 for row in steady_rows)
    result = {
        "hog_status": hog["status"],
        "hog_error": hog["error"],
        "steady_all_200": steady_all_200,
        "steady_count": len(steady_rows),
    }
    pids = {
        "host_before": host_before,
        "host_after": host_after,
        "vm_b_before": vm_b_before,
        "vm_b_after": vm_b_after,
    }
    harness.write_json(out / "result.json", result)
    harness.write_json(out / "pids.json", pids)
    harness.write_jsonl(out / "requests.jsonl", [hog, *steady_rows])

    checks = {
        "hog 546 memory_limit_exceeded": hog["status"] == 546
        and hog["error"] == "memory_limit_exceeded",
        "steady all 200, at least 10": steady_all_200 and len(steady_rows) >= 10,
        "same host pid": host_before is not None and host_before == host_after,
        "same steady vm pid": vm_b_before is not None and vm_b_before == vm_b_after,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
