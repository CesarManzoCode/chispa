"""wall_clock.py: 600 ms of I/O with `cpu_ms: 200` ends 200; a 3000 ms wait
with `wall_ms: 1500` gets 504 `wall_clock_exceeded`.

Writes `target/acceptance/wall_clock/requests.jsonl` and exits 0 only if
`io_wait` gets 200 and `overrun` gets 504 `wall_clock_exceeded` in less than
2.5 s.
"""

import sys

import harness

NAME = "wall_clock"


def main():
    with harness.Server(NAME) as server:
        server.deploy("limits", "io_wait", "io_wait")
        server.deploy("limits", "overrun", "overrun")
        io_wait = harness.timed_request(server, "io_wait", "/limits/io_wait")
        overrun = harness.timed_request(server, "overrun", "/limits/overrun")

    harness.write_jsonl(harness.artifacts_dir(NAME) / "requests.jsonl", [io_wait, overrun])

    elapsed = overrun["t_recv"] - overrun["t_send"]
    checks = {
        "io_wait 200": io_wait["status"] == 200,
        "overrun 504 wall_clock_exceeded": overrun["status"] == 504
        and overrun["error"] == "wall_clock_exceeded",
        "overrun < 2.5 s": elapsed < 2.5,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    print(f"wall_clock: overrun answered in {elapsed:.3f} s")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
