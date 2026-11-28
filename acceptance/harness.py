"""Common helper for the acceptance scripts (vault/CONTRACT.md section 15).

Python 3 standard library only. It builds the release binary if missing,
picks free ports, runs `chispa serve` with its data directory under
`target/acceptance/<name>/data/`, deploys functions through the admin API,
offers a small HTTP client, writes JSONL artifacts and stops the server on
exit.
"""

import atexit
import http.client
import json
import queue
import shutil
import socket
import subprocess
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = ROOT / "target" / "release" / "chispa"
FUNCTIONS = ROOT / "acceptance" / "functions"
READY_PREFIX = "chispa listening"


def ensure_binary():
    """Builds `target/release/chispa` if it does not exist yet."""
    if not BINARY.exists():
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "--bin", "chispa"],
            cwd=ROOT,
            check=True,
        )
    return BINARY


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def artifacts_dir(name):
    """`target/acceptance/<name>/`, created if needed."""
    path = ROOT / "target" / "acceptance" / name
    path.mkdir(parents=True, exist_ok=True)
    return path


def write_jsonl(path, rows):
    with open(path, "w", encoding="utf-8") as out:
        for row in rows:
            out.write(json.dumps(row, ensure_ascii=False) + "\n")


def write_json(path, value):
    with open(path, "w", encoding="utf-8") as out:
        json.dump(value, out, ensure_ascii=False, indent=2)
        out.write("\n")


class Response:
    def __init__(self, status, headers, body):
        self.status = status
        # Lower-case names; repeated headers are joined with ", ".
        self.headers = headers
        self.body = body

    def text(self):
        return self.body.decode("utf-8", errors="replace")

    def json(self):
        return json.loads(self.body)


def http_request(url, method="GET", body=None, headers=None, timeout=30):
    """Sends one request and returns a Response for any status code."""
    if not url.startswith("http://"):
        raise ValueError(f"only http:// URLs are supported: {url}")
    rest = url[len("http://"):]
    host, slash, path = rest.partition("/")
    if isinstance(body, str):
        body = body.encode("utf-8")
    conn = http.client.HTTPConnection(host, timeout=timeout)
    try:
        conn.request(method, slash + path, body=body, headers=headers or {})
        raw = conn.getresponse()
        data = raw.read()
        merged = {}
        for name, value in raw.getheaders():
            name = name.lower()
            merged[name] = f"{merged[name]}, {value}" if name in merged else value
        return Response(raw.status, merged, data)
    finally:
        conn.close()


def timed_request(server, fn, path, timeout=30):
    """GETs `path` and returns the `requests.jsonl` row of the limit scripts:
    `{"fn","t_send","t_recv","status","error","body"}`, with client
    `time.time()` stamps and `error` taken from `x-chispa-error`. A failed
    connection has `status` null and the exception as `body`."""
    t_send = time.time()
    try:
        response = server.request("GET", path, timeout=timeout)
        status = response.status
        error = response.headers.get("x-chispa-error")
        body = response.text()
    except (OSError, http.client.HTTPException) as exc:
        status, error, body = None, None, f"{type(exc).__name__}: {exc}"
    return {
        "fn": fn,
        "t_send": t_send,
        "t_recv": time.time(),
        "status": status,
        "error": error,
        "body": body,
    }


class Server:
    """A `chispa serve` process with its own ports, config and data dir.

    Use it as a context manager or call `start()` and `stop()`; it is also
    stopped when the interpreter exits.
    """

    def __init__(self, name, config=None, ready_timeout=120):
        self.name = name
        self.dir = artifacts_dir(name)
        self.data = self.dir / "data"
        self.config = dict(config or {})
        self.ready_timeout = ready_timeout
        self.process = None
        self.public = None
        self.admin = None
        self.pid = None
        self._stderr = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def start(self):
        binary = ensure_binary()
        if self.data.exists():
            shutil.rmtree(self.data)
        self.data.mkdir(parents=True)
        config = {
            "listen": f"127.0.0.1:{free_port()}",
            "admin_listen": f"127.0.0.1:{free_port()}",
            **self.config,
        }
        config_path = self.dir / "chispa.json"
        write_json(config_path, config)

        self._stderr = open(self.dir / "server.stderr.log", "wb")
        self.process = subprocess.Popen(
            [binary, "serve", "--config", config_path, "--data", self.data],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
            text=True,
        )
        atexit.register(self.stop)

        lines = queue.Queue()

        def drain():
            for line in self.process.stdout:
                lines.put(line)
            lines.put(None)

        threading.Thread(target=drain, daemon=True).start()
        deadline = time.monotonic() + self.ready_timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                self.stop()
                raise RuntimeError(f"{self.name}: chispa serve did not get ready")
            try:
                line = lines.get(timeout=remaining)
            except queue.Empty:
                continue
            if line is None:
                self.stop()
                raise RuntimeError(
                    f"{self.name}: chispa serve exited before getting ready; "
                    f"see {self.dir / 'server.stderr.log'}"
                )
            if line.startswith(READY_PREFIX):
                fields = dict(f.split("=", 1) for f in line.split()[2:])
                self.public = fields["public"]
                self.admin = fields["admin"]
                self.pid = int(fields["pid"])
                return self

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        if self._stderr is not None:
            self._stderr.close()
            self._stderr = None

    def popen_pid(self):
        """PID of the `Popen`, or None if the process is no longer running."""
        if self.process is None or self.process.poll() is not None:
            return None
        return self.process.pid

    def url(self, path):
        return f"http://{self.public}{path}"

    def request(self, method, path, body=None, headers=None, timeout=30):
        return http_request(self.url(path), method, body, headers, timeout)

    def deploy(self, project, function, directory):
        """Uploads every file of `directory` (a path, or a name under
        `acceptance/functions/`) and returns the new version number."""
        directory = Path(directory)
        if not directory.is_absolute():
            directory = FUNCTIONS / directory
        files = {
            path.relative_to(directory).as_posix(): path.read_text(encoding="utf-8")
            for path in sorted(directory.rglob("*"))
            if path.is_file()
        }
        response = http_request(
            f"http://{self.admin}/_chispa/v1/projects/{project}/functions/{function}",
            "PUT",
            json.dumps({"files": files}),
            {"content-type": "application/json"},
        )
        if response.status != 200:
            raise RuntimeError(
                f"deploy {project}/{function} failed: {response.status} {response.text()}"
            )
        return response.json()["version"]
