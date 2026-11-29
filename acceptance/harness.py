"""Common helper for the acceptance scripts (vault/CONTRACT.md section 15).

Python 3 standard library only. It builds the release binary if missing,
picks free ports, runs `chispa serve` with its data directory under
`target/acceptance/<name>/data/`, deploys functions through the admin API,
offers a small HTTP client and a minimal WebSocket client, writes JSONL
artifacts and stops the server on exit. It also runs the local
OpenTelemetry collector, fetched with `scripts/fetch-deps.sh` if missing, a
temporary Postgres on a Unix socket only, `chispa services` and the
system `llama-server` with the SmolLM2 model.
"""

import atexit
import base64
import hashlib
import http.client
import json
import os
import queue
import shutil
import socket
import struct
import subprocess
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = ROOT / "target" / "release" / "chispa"
FUNCTIONS = ROOT / "acceptance" / "functions"
READY_PREFIX = "chispa listening"
DEPS = ROOT / ".cache" / "deps"
EXAMPLES = ROOT / "examples"
MODEL = "SmolLM2-135M-Instruct-Q8_0.gguf"


def ensure_binary():
    """Builds `target/release/chispa` if it does not exist yet."""
    if not BINARY.exists():
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "--bin", "chispa"],
            cwd=ROOT,
            check=True,
        )
    return BINARY


def ensure_dep(name):
    """`.cache/deps/<name>`, running `scripts/fetch-deps.sh` if it is missing."""
    path = DEPS / name
    if not path.exists():
        subprocess.run([ROOT / "scripts" / "fetch-deps.sh"], cwd=ROOT, check=True)
    if not path.exists():
        raise RuntimeError(f"scripts/fetch-deps.sh did not leave {path}")
    return path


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


WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class WebSocketClient:
    """Minimal RFC 6455 client: the HTTP/1.1 upgrade handshake, masked text
    frames out, and text, ping and close frames in. `status` and `accept_ok`
    describe the handshake; a failed handshake raises RuntimeError."""

    def __init__(self, address, path, headers=None, timeout=10):
        host, port = address.rsplit(":", 1)
        self.sock = socket.create_connection((host, int(port)), timeout=timeout)
        self.buffer = b""
        key = base64.b64encode(os.urandom(16)).decode()
        lines = [
            f"GET {path} HTTP/1.1",
            f"Host: {address}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {key}",
            "Sec-WebSocket-Version: 13",
        ]
        lines += [f"{name}: {value}" for name, value in (headers or {}).items()]
        self.sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode())
        while b"\r\n\r\n" not in self.buffer:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("connection closed during the handshake")
            self.buffer += chunk
        head, self.buffer = self.buffer.split(b"\r\n\r\n", 1)
        status_line, *header_lines = head.decode("latin-1").split("\r\n")
        self.status = int(status_line.split()[1])
        self.headers = {}
        for line in header_lines:
            name, _, value = line.partition(":")
            self.headers[name.strip().lower()] = value.strip()
        expected = base64.b64encode(
            hashlib.sha1((key + WS_GUID).encode()).digest()
        ).decode()
        self.accept_ok = self.headers.get("sec-websocket-accept") == expected
        if self.status != 101:
            raise RuntimeError(f"handshake answered {self.status}")

    def _send_frame(self, opcode, payload):
        mask = os.urandom(4)
        length = len(payload)
        if length < 126:
            header = struct.pack("!BB", 0x80 | opcode, 0x80 | length)
        elif length < 1 << 16:
            header = struct.pack("!BBH", 0x80 | opcode, 0x80 | 126, length)
        else:
            header = struct.pack("!BBQ", 0x80 | opcode, 0x80 | 127, length)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(header + mask + masked)

    def _read(self, n):
        while len(self.buffer) < n:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("connection closed")
            self.buffer += chunk
        data, self.buffer = self.buffer[:n], self.buffer[n:]
        return data

    def _recv_frame(self):
        first, second = self._read(2)
        opcode = first & 0x0F
        length = second & 0x7F
        if length == 126:
            (length,) = struct.unpack("!H", self._read(2))
        elif length == 127:
            (length,) = struct.unpack("!Q", self._read(8))
        mask = self._read(4) if second & 0x80 else None
        payload = self._read(length)
        if mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        return opcode, payload

    def send_text(self, text):
        self._send_frame(0x1, text.encode("utf-8"))

    def recv(self):
        """Next text message as `("text", str)`, or `("close", code)`."""
        while True:
            opcode, payload = self._recv_frame()
            if opcode == 0x1:
                return "text", payload.decode("utf-8")
            if opcode == 0x8:
                code = struct.unpack("!H", payload[:2])[0] if len(payload) >= 2 else None
                return "close", code
            if opcode == 0x9:
                self._send_frame(0xA, payload)

    def close(self, code=1000):
        """Sends a close frame and returns the code of the server's close
        frame, or None if the connection ended without one."""
        self._send_frame(0x8, struct.pack("!H", code))
        try:
            while True:
                kind, value = self.recv()
                if kind == "close":
                    return value
        except (OSError, RuntimeError):
            return None
        finally:
            self.sock.close()


def read_jsonl(path):
    """Rows of a JSONL file; none if it does not exist yet."""
    if not Path(path).exists():
        return []
    with open(path, encoding="utf-8") as lines:
        return [json.loads(line) for line in lines if line.strip()]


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
    stopped when the interpreter exits. `args` go after the `serve`
    arguments; `argv` and `ready_line` are the command and the
    `chispa listening` line it printed, and `inspect` its `inspect=`
    address, if any.
    """

    def __init__(self, name, config=None, ready_timeout=120, args=()):
        self.name = name
        self.args = [str(arg) for arg in args]
        self.argv = None
        self.ready_line = None
        self.inspect = None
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
        self.argv = [
            str(binary), "serve", "--config", str(config_path), "--data", str(self.data),
            *self.args,
        ]
        self.process = subprocess.Popen(
            self.argv,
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
                self.ready_line = line.rstrip("\n")
                self.inspect = fields.get("inspect")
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

    def deploy(self, project, function, directory, manifest=None):
        """Uploads every file of `directory` (a path, or a name under
        `acceptance/functions/`) and returns the new version number. Keys of
        `manifest` replace those of its `function.json`."""
        directory = Path(directory)
        if not directory.is_absolute():
            directory = FUNCTIONS / directory
        files = {
            path.relative_to(directory).as_posix(): path.read_text(encoding="utf-8")
            for path in sorted(directory.rglob("*"))
            if path.is_file()
        }
        if manifest:
            files["function.json"] = json.dumps(
                {**json.loads(files["function.json"]), **manifest}
            )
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

    def set_secrets(self, project, values):
        """Adds or replaces secrets of `project` through the admin API."""
        response = http_request(
            f"http://{self.admin}/_chispa/v1/projects/{project}/secrets",
            "PUT",
            json.dumps(values),
            {"content-type": "application/json"},
        )
        if response.status != 204:
            raise RuntimeError(f"secrets {project} failed: {response.status} {response.text()}")


def canary():
    """A canary secret value: `chispa-canary-` and 16 hex digits."""
    return "chispa-canary-" + os.urandom(8).hex()


class Postgres:
    """A temporary PostgreSQL in `target/acceptance/<name>/pg/`: `initdb
    -U chispa --auth=trust` into `pg/data/`, started with `pg_ctl` without
    TCP (`listen_addresses=''`) and with its socket in `pg/` on a free port
    number. `url` is the `DATABASE_URL` of chispa; stopped on exit."""

    def __init__(self, name):
        self.dir = artifacts_dir(name) / "pg"
        self.data = self.dir / "data"
        self.port = None
        self.url = None
        self.started = False

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def start(self):
        if self.dir.exists():
            shutil.rmtree(self.dir)
        self.dir.mkdir(parents=True)
        log = self.dir / "initdb.log"
        with open(log, "wb") as out:
            subprocess.run(
                ["initdb", "-U", "chispa", "--auth=trust", "-D", self.data],
                stdout=out,
                stderr=subprocess.STDOUT,
                check=True,
            )
        self.port = free_port()
        options = f"-c listen_addresses='' -k {self.dir} -p {self.port}"
        subprocess.run(
            ["pg_ctl", "-D", self.data, "-l", self.dir / "postgres.log", "-w",
             "-o", options, "start"],
            stdout=subprocess.DEVNULL,
            check=True,
        )
        self.started = True
        atexit.register(self.stop)
        self.url = f"host={self.dir} port={self.port} user=chispa dbname=postgres"
        return self

    def psql(self, sql):
        """Runs `sql` with psql, stopping at the first error."""
        subprocess.run(
            ["psql", "-X", "-q", "-h", self.dir, "-p", str(self.port), "-U", "chispa",
             "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c", sql],
            stdout=subprocess.DEVNULL,
            check=True,
        )

    def stop(self):
        if self.started:
            self.started = False
            subprocess.run(
                ["pg_ctl", "-D", self.data, "-m", "fast", "-w", "stop"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )


class Services:
    """A `chispa services` process on a free port, with its data under
    `target/acceptance/<name>/services/` and a canary service key; `addr`
    is the `host:port` it printed when ready."""

    def __init__(self, name, ready_timeout=120):
        self.dir = artifacts_dir(name)
        self.data = self.dir / "services"
        self.key = canary()
        self.addr = None
        self.ready_timeout = ready_timeout
        self.process = None
        self._stderr = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def start(self):
        binary = ensure_binary()
        if self.data.exists():
            shutil.rmtree(self.data)
        self._stderr = open(self.dir / "services.stderr.log", "wb")
        self.process = subprocess.Popen(
            [binary, "services", "--listen", f"127.0.0.1:{free_port()}",
             "--data", self.data, "--service-key", self.key],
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
        prefix = "chispa services listening "
        try:
            line = lines.get(timeout=self.ready_timeout)
        except queue.Empty:
            line = None
        if line is None or not line.startswith(prefix):
            self.stop()
            raise RuntimeError(f"chispa services did not get ready: {line!r}")
        self.addr = line[len(prefix):].strip()
        return self

    def url(self):
        return f"http://{self.addr}"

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


COLLECTOR_CONFIG = """\
receivers:
  otlp:
    protocols:
      http:
        endpoint: 127.0.0.1:{port}
exporters:
  file:
    path: {output}
service:
  telemetry:
    metrics:
      level: none
  pipelines:
    traces:
      receivers: [otlp]
      exporters: [file]
    metrics:
      receivers: [otlp]
      exporters: [file]
"""


class Collector:
    """OpenTelemetry Collector Contrib with an `otlp` http receiver on a
    free port and a `file` exporter writing JSON lines to
    `target/acceptance/<name>/collector.jsonl`. `endpoint` is the value for
    the `otlp.endpoint` of the chispa configuration."""

    def __init__(self, name, ready_timeout=60):
        self.dir = artifacts_dir(name)
        self.output = self.dir / "collector.jsonl"
        self.port = None
        self.endpoint = None
        self.ready_timeout = ready_timeout
        self.process = None
        self._log = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def start(self):
        binary = ensure_dep("otelcol-contrib")
        self.output.unlink(missing_ok=True)
        self.port = free_port()
        self.endpoint = f"http://127.0.0.1:{self.port}"
        config_path = self.dir / "collector.yaml"
        config_path.write_text(
            COLLECTOR_CONFIG.format(port=self.port, output=json.dumps(str(self.output))),
            encoding="utf-8",
        )
        self._log = open(self.dir / "collector.log", "wb")
        self.process = subprocess.Popen(
            [binary, "--config", config_path],
            cwd=self.dir,
            stdout=self._log,
            stderr=subprocess.STDOUT,
        )
        atexit.register(self.stop)
        deadline = time.monotonic() + self.ready_timeout
        while True:
            if self.process.poll() is not None:
                self.stop()
                raise RuntimeError(
                    f"otelcol-contrib exited; see {self.dir / 'collector.log'}"
                )
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=1).close()
                return self
            except OSError:
                if time.monotonic() > deadline:
                    self.stop()
                    raise RuntimeError("otelcol-contrib did not get ready")
                time.sleep(0.1)

    def stop(self):
        """Stops the collector with SIGTERM, which lets it flush its file."""
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        if self._log is not None:
            self._log.close()
            self._log = None

    def lines(self):
        """The JSON lines the collector has written so far; a partly written
        last line is skipped."""
        rows = []
        if not self.output.exists():
            return rows
        with open(self.output, encoding="utf-8") as lines:
            for line in lines:
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
        return rows


class LlamaServer:
    """The system `llama-server` serving SmolLM2-135M-Instruct Q8_0 (fetched
    with `scripts/fetch-deps.sh` if missing) on 127.0.0.1 and a free port,
    with `-c 512 -t 2`; ready once `/health` answers 200. `url` is its base
    URL and `egress` its `host:port`. Raises RuntimeError if `llama-server`
    is not on the PATH."""

    def __init__(self, name, ready_timeout=120):
        self.dir = artifacts_dir(name)
        self.port = None
        self.url = None
        self.egress = None
        self.ready_timeout = ready_timeout
        self.process = None
        self._log = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def start(self):
        binary = shutil.which("llama-server")
        if binary is None:
            raise RuntimeError("llama-server is not on the PATH")
        model = ensure_dep(MODEL)
        self.port = free_port()
        self.egress = f"127.0.0.1:{self.port}"
        self.url = f"http://{self.egress}"
        self._log = open(self.dir / "llama-server.log", "wb")
        self.process = subprocess.Popen(
            [binary, "-m", model, "--host", "127.0.0.1", "--port", str(self.port),
             "-c", "512", "-t", "2"],
            cwd=self.dir,
            stdout=self._log,
            stderr=subprocess.STDOUT,
        )
        atexit.register(self.stop)
        deadline = time.monotonic() + self.ready_timeout
        while True:
            if self.process.poll() is not None:
                self.stop()
                raise RuntimeError(
                    f"llama-server exited; see {self.dir / 'llama-server.log'}"
                )
            try:
                # 503 while the model loads, 200 once it is ready.
                if http_request(f"{self.url}/health", timeout=2).status == 200:
                    return self
            except (OSError, http.client.HTTPException):
                pass
            if time.monotonic() > deadline:
                self.stop()
                raise RuntimeError("llama-server did not get ready")
            time.sleep(0.2)

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        if self._log is not None:
            self._log.close()
            self._log = None
