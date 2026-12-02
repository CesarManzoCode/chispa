"""streaming.py: a streamed body arrives chunk by chunk with its exact
content, and the CPU limit stays in force while a stream is open.

`chunks` streams 5 chunks `chunk-<i>\\n`, one every 200 ms; the client reads
the raw socket and measures, from the moment it sends the request, when the
first chunk arrives (`first_chunk_ms`) and when the body ends (`total_ms`).
`spin_stream` (`cpu_ms: 200`) streams one chunk and then spins inside the
stream's `pull`. Writes `target/acceptance/streaming/chunks.json` and exits
0 only if `first_chunk_ms <= 400`, `total_ms >= 800`, the body is exact, the
spinning stream did not complete (no terminal chunk) and
`invocations.jsonl` records `spin_stream` with `cpu_time_exceeded`.
"""

import json
import socket
import sys
import time

import harness

NAME = "streaming"
EXPECTED_BODY = "".join(f"chunk-{i}\n" for i in range(5))


def decode_chunked(data):
    """Decodes as much of a chunked body as `data` holds; returns the body
    so far and whether the terminal chunk arrived."""
    body = b""
    while True:
        line_end = data.find(b"\r\n")
        if line_end < 0:
            return body, False
        size = int(data[:line_end].split(b";")[0] or b"0", 16)
        if size == 0:
            return body, data[line_end + 2:].startswith(b"\r\n")
        start = line_end + 2
        if len(data) < start + size + 2:
            return body, False
        body += data[start:start + size]
        data = data[start + size + 2:]


def stream_request(server, path, timeout=30):
    """GETs `path` over a raw socket and returns `(status, body,
    completed, first_chunk_ms, total_ms)`, times measured from the send."""
    host, port = server.public.rsplit(":", 1)
    with socket.create_connection((host, int(port)), timeout=timeout) as sock:
        request = f"GET {path} HTTP/1.1\r\nHost: {server.public}\r\nConnection: close\r\n\r\n"
        sent = time.monotonic()
        sock.sendall(request.encode())
        raw = b""
        first_chunk_ms = None
        completed = False
        status = None
        body = b""
        while True:
            try:
                data = sock.recv(65536)
            except OSError:
                break
            if not data:
                break
            raw += data
            head_end = raw.find(b"\r\n\r\n")
            if head_end < 0:
                continue
            head = raw[:head_end].decode("latin-1")
            status = int(head.split(" ", 2)[1])
            body, completed = decode_chunked(raw[head_end + 4:])
            if body and first_chunk_ms is None:
                first_chunk_ms = (time.monotonic() - sent) * 1000
            if completed:
                break
        total_ms = (time.monotonic() - sent) * 1000
        return status, body.decode("utf-8", errors="replace"), completed, first_chunk_ms, total_ms


def logged_outcomes(server, function, timeout=5):
    """Outcomes of `function` in `invocations.jsonl`, waiting up to
    `timeout` s for at least one: the line is written when the invocation
    ends, just after the connection closes."""
    path = server.data / "logs" / "invocations.jsonl"
    deadline = time.monotonic() + timeout
    while True:
        outcomes = []
        if path.exists():
            for line in path.read_text(encoding="utf-8").splitlines():
                row = json.loads(line)
                if row["function"] == function:
                    outcomes.append(row["outcome"])
        if outcomes or time.monotonic() > deadline:
            return outcomes
        time.sleep(0.05)


def main():
    with harness.Server(NAME) as server:
        server.deploy("stream", "chunks", "chunks")
        server.deploy("stream", "spin_stream", "spin_stream")
        _, body, _, first_chunk_ms, total_ms = stream_request(server, "/stream/chunks")
        cpu_status, _, cpu_completed, _, _ = stream_request(server, "/stream/spin_stream")
        spin_outcomes = logged_outcomes(server, "spin_stream")

    harness.write_json(
        harness.artifacts_dir(NAME) / "chunks.json",
        {
            "first_chunk_ms": first_chunk_ms,
            "total_ms": total_ms,
            "body": body,
            "expected_body": EXPECTED_BODY,
            "cpu_stream_status": cpu_status,
            "cpu_stream_completed": cpu_completed,
        },
    )

    checks = {
        "first_chunk_ms <= 400": first_chunk_ms is not None and first_chunk_ms <= 400,
        "total_ms >= 800": total_ms >= 800,
        "body == expected_body": body == EXPECTED_BODY,
        "cpu stream not completed": not cpu_completed,
        "spin_stream cpu_time_exceeded logged": "cpu_time_exceeded" in spin_outcomes,
    }
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    print(
        f"streaming: first_chunk_ms={first_chunk_ms} total_ms={total_ms:.1f} "
        f"cpu_stream_status={cpu_status} outcomes={spin_outcomes}"
    )
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
