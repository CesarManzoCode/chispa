"""cpu_limit.py: an infinite loop is cut with 546 `cpu_time_exceeded` while
another function stays healthy during and after the cut.

`spin` (`while(true){}`, `cpu_ms: 200`) runs while a thread requests
`healthy` nonstop; after the cut, 5 more `healthy` requests. Writes
`target/acceptance/cpu_limit/requests.jsonl` and `pids.json`, and exits 0
only if `spin` gets 546 `cpu_time_exceeded`, every `healthy` gets 200, at
least 20 `healthy` were sent inside the `spin` window and 5 after it, and
the server PID did not change.
"""

import sys
import threading

import harness

NAME = "cpu_limit"


def main():
    rows = []
    with harness.Server(NAME) as server:
        before = server.popen_pid()
        server.deploy("limits", "spin", "spin")
        server.deploy("limits", "healthy", "healthy")
        # Warm the healthy isolate before the cut.
        rows.append(harness.timed_request(server, "healthy", "/limits/healthy"))

        spin_done = threading.Event()
        during = []

        def hammer():
            while not spin_done.is_set():
                during.append(harness.timed_request(server, "healthy", "/limits/healthy"))

        thread = threading.Thread(target=hammer)
        thread.start()
        spin = harness.timed_request(server, "spin", "/limits/spin")
        spin_done.set()
        thread.join()
        rows.append(spin)
        rows.extend(during)
        for _ in range(5):
            rows.append(harness.timed_request(server, "healthy", "/limits/healthy"))
        after = server.popen_pid()

    out = harness.artifacts_dir(NAME)
    harness.write_jsonl(out / "requests.jsonl", rows)
    harness.write_json(out / "pids.json", {"before": before, "after": after})

    healthy = [r for r in rows if r["fn"] == "healthy"]
    inside = [r for r in healthy if spin["t_send"] <= r["t_send"] <= spin["t_recv"]]
    later = [r for r in healthy if r["t_send"] > spin["t_recv"]]
    checks = {
        "spin 546 cpu_time_exceeded": spin["status"] == 546
        and spin["error"] == "cpu_time_exceeded",
        "every healthy 200": all(r["status"] == 200 for r in healthy),
        ">= 20 healthy inside the spin window": len(inside) >= 20,
        ">= 5 healthy after": len(later) >= 5,
        "same pid": before is not None and before == after,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    print(f"cpu_limit: spin {spin['status']} {spin['error']}, healthy inside={len(inside)} after={len(later)}")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
