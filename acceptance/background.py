"""background.py: `EdgeRuntime.waitUntil` work runs after the response.

`background_marker` answers `?write=<marker>` at once and, with `waitUntil`,
writes the marker to `Chispa.tmp` 300 ms later. A second request to the
same function, on the same warm isolate (one worker and
`max_isolates_per_function` 1), reads it back. Writes
`target/acceptance/background/result.json` with `{"expected","observed"}`
and exits 0 only if they match exactly.
"""

import sys
import time

import harness

NAME = "background"
MARKER = "background-done"
CONFIG = {"workers": 1, "max_isolates_per_function": 1}


def main():
    with harness.Server(NAME, CONFIG) as server:
        server.deploy("bg", "background_marker", "background_marker")
        sent = time.monotonic()
        first = server.request("GET", f"/bg/background_marker?write={MARKER}")
        first_ms = (time.monotonic() - sent) * 1000
        second = server.request("GET", "/bg/background_marker?read")

    expected = {
        "first_status": 200,
        "first_body": "scheduled",
        "answered_before_task": True,
        "second_status": 200,
        "marker": MARKER,
    }
    observed = {
        "first_status": first.status,
        "first_body": first.text(),
        # The background task waits 300 ms before writing.
        "answered_before_task": first_ms < 300,
        "second_status": second.status,
        "marker": second.text(),
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} background: first answered in {first_ms:.1f} ms, observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
