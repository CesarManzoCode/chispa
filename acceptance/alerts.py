"""alerts.py: an injected fault fires the alert (vault/CONTRACT.md section 9).

Runs a server with the two rules of the contract (`high_error_rate` above
0.5 and `high_latency` above 300 ms, both over 5000 ms with at least 4
invocations) and a function that throws on `?fail=1` and waits `delay` ms.
Injects errors first and latency afterwards, waits for the evaluation and
copies `alerts.jsonl` to `target/acceptance/alerts/alerts.jsonl`, next to
`expected.json` (`{"rules": ["high_error_rate", "high_latency"]}`). Exits 0
if both rules have a `firing` line.
"""

import shutil
import sys
import time

import harness

NAME = "alerts"
RULES = ["high_error_rate", "high_latency"]
CONFIG = {
    "alerts": [
        {
            "name": "high_error_rate",
            "kind": "error_rate",
            "threshold": 0.5,
            "window_ms": 5000,
            "min_invocations": 4,
        },
        {
            "name": "high_latency",
            "kind": "p95_latency_ms",
            "threshold": 300,
            "window_ms": 5000,
            "min_invocations": 4,
        },
    ]
}


def fired(path):
    return {row["rule"] for row in harness.read_jsonl(path) if row.get("state") == "firing"}


def main():
    problems = []
    out = harness.artifacts_dir(NAME)
    harness.write_json(out / "expected.json", {"rules": RULES})
    (out / "alerts.jsonl").unlink(missing_ok=True)
    with harness.Server(NAME, CONFIG) as server:
        server.deploy("ops", "faulty", "faulty")
        log = server.data / "logs" / "alerts.jsonl"
        for _ in range(6):
            response = server.request("GET", "/ops/faulty?fail=1")
            if response.status != 500:
                problems.append(f"fail=1 answered {response.status}")
        for _ in range(6):
            response = server.request("GET", "/ops/faulty?delay=500")
            if response.status != 200:
                problems.append(f"delay=500 answered {response.status}")
        # Evaluation runs every second; give it a few.
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not set(RULES) <= fired(log):
            time.sleep(0.2)
    if log.exists():
        shutil.copyfile(log, out / "alerts.jsonl")
    else:
        problems.append("no alerts.jsonl was written")
    missing = set(RULES) - fired(out / "alerts.jsonl")
    for rule in sorted(missing):
        problems.append(f"no firing line for {rule}")
    for problem in problems:
        print(f"FAIL {problem}", file=sys.stderr)
    print(f"alerts: fired {sorted(fired(out / 'alerts.jsonl'))}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
