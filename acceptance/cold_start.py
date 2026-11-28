"""cold_start.py: the blank pool from the snapshot cuts the cold start at
least in half.

Starts the server twice. Cold: `pool.enabled=false` and
`snapshot.enabled=false`. Warm: both enabled, and waits 1 s for the blank
pool to fill. In each mode deploys 20 functions with the same minimal code
(`healthy`, no `limits`, so they use the blank pool) and different names,
and times on the client the first request of each one. Writes
`target/acceptance/cold_start/samples.json` and exits 0 only if
median(cold) / median(warm) >= 2.0.
"""

import statistics
import sys
import time

import harness

NAME = "cold_start"
FUNCTIONS = 20
MIN_RATIO = 2.0


def first_requests(config, wait_s):
    """Latencies in ms of the first request of each new function."""
    samples = []
    with harness.Server(NAME, config) as server:
        time.sleep(wait_s)
        for index in range(FUNCTIONS):
            function = f"fn{index:02d}"
            server.deploy("cold", function, "healthy")
            start = time.perf_counter()
            response = server.request("GET", f"/cold/{function}")
            elapsed = (time.perf_counter() - start) * 1000.0
            if response.status != 200:
                raise RuntimeError(f"{function}: {response.status} {response.text()}")
            samples.append(round(elapsed, 3))
    return samples


def main():
    cold = first_requests({"pool": {"enabled": False}, "snapshot": {"enabled": False}}, 0)
    warm = first_requests({"pool": {"enabled": True}, "snapshot": {"enabled": True}}, 1.0)
    harness.write_json(
        harness.artifacts_dir(NAME) / "samples.json", {"cold_ms": cold, "warm_ms": warm}
    )

    cold_median = statistics.median(cold)
    warm_median = statistics.median(warm)
    ratio = cold_median / warm_median if warm_median > 0 else 0.0
    ok = ratio >= MIN_RATIO
    print(
        f"{'ok  ' if ok else 'FAIL'} median cold {cold_median:.3f} ms / "
        f"warm {warm_median:.3f} ms = {ratio:.2f} (>= {MIN_RATIO})"
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
