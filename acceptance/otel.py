"""otel.py: exactly one span and one metric point per invocation, with all
the attributes (vault/CONTRACT.md section 9).

Starts the local collector, then a server whose `otlp.endpoint` points to
it, and makes 12 invocations of four functions: a healthy one, one that
throws on `?fail=1`, one that the CPU limit cuts and one that prints a
canary secret and throws it on `?throw=1`. Saves the
`x-chispa-invocation-id` of each in
`target/acceptance/otel/invocations.json` (`{"ids": [...]}`), stops the
server with SIGTERM (which sends the pending batch), waits for the
collector to write `target/acceptance/otel/collector.jsonl` and stops it.
Exits 0 if that file has exactly one `invoke` span and one
`chispa.invocation` point per id, each with the eight attributes.
"""

import json
import secrets
import sys
import time

import harness

NAME = "otel"
ATTRIBUTES = {
    "chispa.project",
    "chispa.function",
    "chispa.version",
    "chispa.invocation_id",
    "chispa.duration_ms",
    "chispa.cpu_ms",
    "chispa.memory_bytes",
    "chispa.outcome",
}
CANARY = "chispa-canary-" + secrets.token_hex(8)
# (path, expected status)
CALLS = [
    ("/obs/healthy", 200),
    ("/obs/healthy", 200),
    ("/obs/healthy", 200),
    ("/obs/faulty", 200),
    ("/obs/faulty?delay=50", 200),
    ("/obs/faulty?fail=1", 500),
    ("/obs/faulty?fail=1", 500),
    ("/obs/spin", 546),
    ("/obs/leak", 200),
    ("/obs/leak", 200),
    ("/obs/leak?throw=1", 500),
    ("/obs/leak?throw=1", 500),
]


def attributes(item):
    return {kv["key"]: kv.get("value") for kv in item.get("attributes", [])}


def service_name(resource):
    value = attributes(resource).get("service.name") or {}
    return value.get("stringValue")


def collect(rows):
    """Spans and points by invocation id: `{id: [attributes, ...]}` each."""
    spans, points = {}, {}
    for row in rows:
        for rs in row.get("resourceSpans", []):
            if service_name(rs.get("resource", {})) != "chispa":
                continue
            for ss in rs.get("scopeSpans", []):
                for span in ss.get("spans", []):
                    if span.get("name") != "invoke":
                        continue
                    attrs = attributes(span)
                    key = (attrs.get("chispa.invocation_id") or {}).get("stringValue")
                    spans.setdefault(key, []).append(attrs)
        for rm in row.get("resourceMetrics", []):
            if service_name(rm.get("resource", {})) != "chispa":
                continue
            for sm in rm.get("scopeMetrics", []):
                for metric in sm.get("metrics", []):
                    if metric.get("name") != "chispa.invocation":
                        continue
                    for point in metric.get("gauge", {}).get("dataPoints", []):
                        attrs = attributes(point)
                        key = (attrs.get("chispa.invocation_id") or {}).get("stringValue")
                        points.setdefault(key, []).append(attrs)
    return spans, points


def complete(rows, ids):
    spans, points = collect(rows)
    return all(i in spans and i in points for i in ids)


def main():
    problems = []
    ids = []
    with harness.Collector(NAME) as collector:
        server = harness.Server(NAME, {"otlp": {"endpoint": collector.endpoint}})
        with server:
            secret = harness.http_request(
                f"http://{server.admin}/_chispa/v1/projects/obs/secrets",
                "PUT",
                json.dumps({"LEAK_SECRET": CANARY}),
                {"content-type": "application/json"},
            )
            if secret.status != 204:
                problems.append(f"secrets PUT answered {secret.status}")
            server.deploy("obs", "healthy", "healthy")
            server.deploy("obs", "faulty", "faulty")
            server.deploy("obs", "spin", "spin")
            server.deploy("obs", "leak", "canary_leak")
            for path, expected in CALLS:
                response = server.request("GET", path)
                if response.status != expected:
                    problems.append(f"{path} answered {response.status}, expected {expected}")
                invocation_id = response.headers.get("x-chispa-invocation-id")
                if invocation_id:
                    ids.append(invocation_id)
                else:
                    problems.append(f"{path} without x-chispa-invocation-id")
        # Leaving the block stopped the server with SIGTERM.
        harness.write_json(collector.dir / "invocations.json", {"ids": ids})
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and not complete(collector.lines(), ids):
            time.sleep(0.2)
    # The collector is stopped: its file is complete.
    spans, points = collect(collector.lines())
    for kind, found in (("span", spans), ("point", points)):
        for invocation_id in ids:
            entries = found.get(invocation_id, [])
            if len(entries) != 1:
                problems.append(f"{len(entries)} {kind}s for {invocation_id}")
                continue
            missing = ATTRIBUTES - entries[0].keys()
            if missing:
                problems.append(f"{kind} of {invocation_id} lacks {sorted(missing)}")
    for problem in problems:
        print(f"FAIL {problem}", file=sys.stderr)
    print(f"otel: {len(ids)} invocations, {len(spans)} span ids, {len(points)} point ids")
    return 1 if problems or len(ids) < 10 else 0


if __name__ == "__main__":
    sys.exit(main())
