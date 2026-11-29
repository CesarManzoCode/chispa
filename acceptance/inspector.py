"""inspector.py: a DevTools (CDP) client sets a breakpoint and gets
`Debugger.paused`.

Starts `chispa serve --inspect` for `cdp/paused`, deploys `breakpoint`,
reads `/json/list` and connects to its `webSocketDebuggerUrl` with the
WebSocket client of `harness.py`. Sends `Runtime.enable`, `Debugger.enable`
and `Debugger.setBreakpointByUrl` on the line of `const greeting` of the
handler, invokes the function from another thread, waits for
`Debugger.paused` with a non-empty `hitBreakpoints`, sends
`Debugger.resume` and checks that the invocation ends with 200 and body
`resumed`. Every message received is saved raw in
`target/acceptance/inspector/cdp.jsonl`. Exits 0 only if all of that
happened.
"""

import json
import sys
import threading
import time

import harness

NAME = "inspector"
PROJECT, FUNCTION = "cdp", "paused"
SCRIPT_URL = f"file:///{PROJECT}/{FUNCTION}/index.js"
TIMEOUT = 30


class Cdp:
    """A CDP session over the harness WebSocket client that keeps every
    received message, raw."""

    def __init__(self, address, path):
        self.ws = harness.WebSocketClient(address, path, timeout=TIMEOUT)
        self.received = []
        self.next_id = 0

    def recv(self):
        kind, value = self.ws.recv()
        if kind != "text":
            raise RuntimeError(f"inspector WebSocket closed with {value}")
        self.received.append(value)
        return json.loads(value)

    def send(self, method, params=None):
        self.next_id += 1
        self.ws.send_text(json.dumps({"id": self.next_id, "method": method, "params": params or {}}))
        return self.next_id

    def call(self, method, params=None):
        """Sends a command and returns its reply."""
        id_ = self.send(method, params)
        while True:
            message = self.recv()
            if message.get("id") == id_:
                return message

    def wait_for(self, method):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            message = self.recv()
            if message.get("method") == method:
                return message
        raise RuntimeError(f"no {method} within {TIMEOUT} s")


def main():
    source = (harness.FUNCTIONS / "breakpoint" / "index.js").read_text(encoding="utf-8")
    line = next(i for i, text in enumerate(source.splitlines()) if "const greeting" in text)
    port = harness.free_port()
    server = harness.Server(
        NAME,
        args=["--inspect", f"127.0.0.1:{port}", "--inspect-function", f"{PROJECT}/{FUNCTION}"],
    )
    result = {}
    cdp = None
    try:
        with server:
            server.deploy(PROJECT, FUNCTION, "breakpoint")
            targets = harness.http_request(f"http://{server.inspect}/json/list").json()
            ws_url = targets[0]["webSocketDebuggerUrl"]
            address, _, path = ws_url[len("ws://"):].partition("/")
            cdp = Cdp(address, "/" + path)
            cdp.call("Runtime.enable")
            cdp.call("Debugger.enable")
            breakpoint = cdp.call(
                "Debugger.setBreakpointByUrl",
                {"url": SCRIPT_URL, "lineNumber": line, "columnNumber": 0},
            )
            result["breakpoint_id"] = breakpoint.get("result", {}).get("breakpointId")

            invocation = {}

            def invoke():
                try:
                    response = server.request("GET", f"/{PROJECT}/{FUNCTION}", timeout=TIMEOUT * 2)
                    invocation["status"] = response.status
                    invocation["body"] = response.text()
                except Exception as exc:  # recorded, the check below fails
                    invocation["error"] = f"{type(exc).__name__}: {exc}"

            thread = threading.Thread(target=invoke)
            thread.start()
            paused = cdp.wait_for("Debugger.paused")
            result["hit_breakpoints"] = paused["params"].get("hitBreakpoints", [])
            cdp.call("Debugger.resume")
            thread.join(TIMEOUT)
            result["invocation"] = invocation
            cdp.ws.close()
    except Exception as exc:
        result["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        out = harness.artifacts_dir(NAME) / "cdp.jsonl"
        with open(out, "w", encoding="utf-8") as lines:
            for message in cdp.received if cdp else []:
                lines.write(message + "\n")

    ok = (
        "error" not in result
        and bool(result.get("hit_breakpoints"))
        and result.get("invocation", {}).get("status") == 200
        and result["invocation"].get("body") == "resumed"
    )
    print(f"{'ok  ' if ok else 'FAIL'} inspector: {result}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
