"""hot_deploy.py: hot deploys lose no request and every response comes from
the version live when it started.

Deploys `p/versioned` (answers `{"version": <n>}` from a constant in its own
code, which this script rewrites before each deploy, after about 50 ms).
Eight client threads request it nonstop; after 1 s of load, 5 deploys
500 ms apart, then 1 s of tail. Writes
`target/acceptance/hot_deploy/requests.jsonl`
(`{"t_send","t_recv","status","version","error"}`) and `deploys.jsonl`
(`{"version","t_start","t_ack"}`, version 1 included), and exits 0 only if
every request got 200 without error, the 5 deploys got consecutive
versions and each response of version `v` has `t_ack(v) <= t_recv` and no
`v' > v` with `t_ack(v') < t_send`.
"""

import http.client
import json
import re
import sys
import threading
import time

import harness

NAME = "hot_deploy"
CLIENTS = 8
DEPLOYS = 5
LOAD_S = 1.0
GAP_S = 0.5
TAIL_S = 1.0
SOURCE = harness.FUNCTIONS / "versioned"


def deploy(server, value):
    """Deploys `versioned` with `VERSION = value` and returns its row of
    `deploys.jsonl`."""
    index = (SOURCE / "index.js").read_text(encoding="utf-8")
    index = re.sub(r"const VERSION = \d+;", f"const VERSION = {value};", index)
    files = {
        "function.json": (SOURCE / "function.json").read_text(encoding="utf-8"),
        "index.js": index,
    }
    t_start = time.time()
    response = harness.http_request(
        f"http://{server.admin}/_chispa/v1/projects/p/functions/versioned",
        "PUT",
        json.dumps({"files": files}),
        {"content-type": "application/json"},
    )
    t_ack = time.time()
    if response.status != 200:
        raise RuntimeError(f"deploy {value}: {response.status} {response.text()}")
    version = response.json()["version"]
    if version != value:
        raise RuntimeError(f"deploy {value} got version {version}")
    return {"version": version, "t_start": t_start, "t_ack": t_ack}


def request(server):
    t_send = time.time()
    status, version, error = None, None, None
    try:
        response = server.request("GET", "/p/versioned")
        status = response.status
        if status == 200:
            version = response.json()["version"]
        else:
            error = f"status {status}: {response.text()}"
    except (OSError, http.client.HTTPException, ValueError, KeyError) as exc:
        error = f"{type(exc).__name__}: {exc}"
    return {
        "t_send": t_send,
        "t_recv": time.time(),
        "status": status,
        "version": version,
        "error": error,
    }


def main():
    rows = []
    deploys = []
    with harness.Server(NAME) as server:
        deploys.append(deploy(server, 1))
        stop = threading.Event()
        lock = threading.Lock()

        def client():
            while not stop.is_set():
                row = request(server)
                with lock:
                    rows.append(row)

        threads = [threading.Thread(target=client, daemon=True) for _ in range(CLIENTS)]
        for thread in threads:
            thread.start()
        time.sleep(LOAD_S)
        for index in range(DEPLOYS):
            if index:
                time.sleep(GAP_S)
            deploys.append(deploy(server, index + 2))
        time.sleep(TAIL_S)
        stop.set()
        for thread in threads:
            thread.join()

    rows.sort(key=lambda r: r["t_send"])
    out = harness.artifacts_dir(NAME)
    harness.write_jsonl(out / "requests.jsonl", rows)
    harness.write_jsonl(out / "deploys.jsonl", deploys)

    acks = {d["version"]: d["t_ack"] for d in deploys}
    hot = [d["version"] for d in deploys[1:]]
    failed = [r for r in rows if r["status"] != 200 or r["error"] is not None]
    stale = [
        r
        for r in rows
        if r["version"] not in acks
        or acks[r["version"]] > r["t_recv"]
        or any(v > r["version"] and t < r["t_send"] for v, t in acks.items())
    ]
    seen = sorted({r["version"] for r in rows if r["version"] is not None})
    checks = {
        "every request 200 without error": not failed,
        f"{DEPLOYS} consecutive versions": len(hot) == DEPLOYS
        and hot == list(range(hot[0], hot[0] + DEPLOYS)),
        "every response from the version live at its start": not stale,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    print(
        f"hot_deploy: {len(rows)} requests, {len(failed)} failed, "
        f"{len(stale)} out of window, versions seen {seen}, deploys {hot}"
    )
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
