"""scheduled.py: `schedule.interval_ms` invokes the function on a timer.

`schedule_counter` has `interval_ms: 300` and counts, in a module
variable, the invocations that carry `x-chispa-trigger: schedule`; a plain
`GET` answers that count. One worker and `max_isolates_per_function` 1
keep every invocation on the same isolate. About 1.6 s after the deploy
the count must be between 4 and 6, and `invocations.jsonl` must hold at
least that many other invocations of the function, all with status 200
and outcome `ok`. Writes `target/acceptance/scheduled/result.json` with
`{"expected","observed"}` and exits 0 only if they match exactly.
"""

import sys
import time

import harness

NAME = "scheduled"
CONFIG = {"workers": 1, "max_isolates_per_function": 1}


def main():
    with harness.Server(NAME, CONFIG) as server:
        server.deploy("sched", "schedule_counter", "schedule_counter")
        deployed = time.monotonic()
        time.sleep(max(0.0, deployed + 1.6 - time.monotonic()))
        response = server.request("GET", "/sched/schedule_counter")
        count = response.json()["count"]
        get_id = response.headers.get("x-chispa-invocation-id")

        # Lines are written when each invocation ends; give the last ones
        # a moment.
        log = server.data / "logs" / "invocations.jsonl"
        scheduled = []
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            scheduled = [
                row
                for row in harness.read_jsonl(log)
                if row["function"] == "schedule_counter" and row["invocation_id"] != get_id
            ]
            if len(scheduled) >= count:
                break
            time.sleep(0.05)
    harness.write_jsonl(harness.artifacts_dir(NAME) / "scheduled.jsonl", scheduled)

    expected = {"count_in_range": True, "all_200": True}
    observed = {
        "count_in_range": 4 <= count <= 6,
        "all_200": len(scheduled) >= count > 0
        and all(row["status"] == 200 and row["outcome"] == "ok" for row in scheduled),
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(
        f"{'ok  ' if ok else 'FAIL'} scheduled: count={count} "
        f"logged={len(scheduled)} observed={observed}"
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
