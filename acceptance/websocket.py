"""websocket.py: `Deno.upgradeWebSocket` on the server side.

`ws_echo` upgrades the request and answers each text message with
`echo:<message>`. The client of `harness.py` checks the handshake, sends
three messages, receives the three echoes in order and closes; the
invocation then ends and its `invocations.jsonl` line has status 101 and
outcome `ok`. Writes `target/acceptance/websocket/result.json` with
`{"expected","observed"}` and exits 0 only if they match exactly.
"""

import sys
import time

import harness

NAME = "websocket"
MESSAGES = ["uno", "dos", "tres"]


def main():
    with harness.Server(NAME) as server:
        server.deploy("ws", "ws_echo", "ws_echo")
        client = harness.WebSocketClient(server.public, "/ws/ws_echo")
        invocation_id = client.headers.get("x-chispa-invocation-id")
        received = []
        for message in MESSAGES:
            client.send_text(message)
        for _ in MESSAGES:
            kind, value = client.recv()
            received.append(value if kind == "text" else f"<{kind} {value}>")
        close_code = client.close()

        # The line is written once the invocation has ended.
        log = server.data / "logs" / "invocations.jsonl"
        line = None
        deadline = time.monotonic() + 5
        while line is None and time.monotonic() < deadline:
            rows = [r for r in harness.read_jsonl(log) if r["invocation_id"] == invocation_id]
            line = rows[0] if rows else None
            if line is None:
                time.sleep(0.05)

    expected = {
        "status": 101,
        "accept_ok": True,
        "echoes": [f"echo:{m}" for m in MESSAGES],
        "close_code": 1000,
        "logged": {"status": 101, "outcome": "ok"},
    }
    observed = {
        "status": client.status,
        "accept_ok": client.accept_ok,
        "echoes": received,
        "close_code": close_code,
        "logged": line and {"status": line["status"], "outcome": line["outcome"]},
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} websocket: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
