"""heap_limit.py: an unbounded allocation is cut with 546
`memory_limit_exceeded` and the server keeps its PID.

`hog` (`memory_mb: 64`) allocates arrays without end; then one request to
`after` (fixed text). Writes `target/acceptance/heap_limit/requests.jsonl`
and `pids.json`, and exits 0 only if `hog` gets 546
`memory_limit_exceeded`, `after` gets 200 and the PID did not change.
"""

import sys

import harness

NAME = "heap_limit"


def main():
    with harness.Server(NAME) as server:
        before = server.popen_pid()
        server.deploy("limits", "hog", "hog")
        server.deploy("limits", "after", "healthy")
        hog = harness.timed_request(server, "hog", "/limits/hog")
        after_row = harness.timed_request(server, "after", "/limits/after")
        after = server.popen_pid()

    out = harness.artifacts_dir(NAME)
    harness.write_jsonl(out / "requests.jsonl", [hog, after_row])
    harness.write_json(out / "pids.json", {"before": before, "after": after})

    checks = {
        "hog 546 memory_limit_exceeded": hog["status"] == 546
        and hog["error"] == "memory_limit_exceeded",
        "after 200": after_row["status"] == 200,
        "same pid": before is not None and before == after,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
