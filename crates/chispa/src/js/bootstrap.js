// chispa bootstrap: runs once while the base snapshot is built.
//
// It loads the deno_web scripts, defines the web globals plus Headers,
// Request and Response, and leaves `globalThis.__chispaFinalize`, which the
// host calls on every new runtime: it installs `Deno`, `EdgeRuntime` and
// `Chispa` (`tmp` and `pg`) and
// removes `Deno.core` and `__bootstrap` from the global scope. That step
// cannot happen here because deno_core reads `Deno.core` callbacks when a
// runtime is created from the snapshot.
//
// Extension sources must be 7-bit ASCII.

import { core } from "ext:core/mod.js";
import {
  op_chispa_console,
  op_chispa_env_get,
  op_chispa_fetch,
  op_chispa_fetch_close,
  op_chispa_fetch_read,
  op_chispa_pg_query,
  op_chispa_random_uuid,
  op_chispa_serve,
  op_chispa_stream_abort,
  op_chispa_stream_end,
  op_chispa_stream_write,
  op_chispa_tmp_read,
  op_chispa_tmp_remove,
  op_chispa_tmp_write,
  op_chispa_ws_close,
  op_chispa_ws_next,
  op_chispa_ws_send_binary,
  op_chispa_ws_send_text,
} from "ext:core/ops";

const { URL, URLSearchParams } = core.loadExtScript("ext:deno_web/00_url.js");
const { URLPattern } = core.loadExtScript("ext:deno_web/01_urlpattern.js");
const { Console } = core.loadExtScript("ext:deno_web/01_console.js");
const { DOMException } = core.loadExtScript(
  "ext:deno_web/01_dom_exception.js",
);
const {
  CloseEvent,
  CustomEvent,
  defineEventHandler,
  ErrorEvent,
  Event,
  EventTarget,
  MessageEvent,
} = core.loadExtScript("ext:deno_web/02_event.js");
const { structuredClone } = core.loadExtScript(
  "ext:deno_web/02_structured_clone.js",
);
const { clearInterval, clearTimeout, setInterval, setTimeout } = core
  .loadExtScript("ext:deno_web/02_timers.js");
const { AbortController, AbortSignal } = core.loadExtScript(
  "ext:deno_web/03_abort_signal.js",
);
const { atob, btoa } = core.loadExtScript("ext:deno_web/05_base64.js");
const {
  ByteLengthQueuingStrategy,
  CountQueuingStrategy,
  isReadableStreamDisturbed,
  isReadableStreamLocked,
  ReadableByteStreamController,
  ReadableStream,
  ReadableStreamBYOBReader,
  ReadableStreamBYOBRequest,
  readableStreamCollectIntoUint8Array,
  ReadableStreamDefaultController,
  ReadableStreamDefaultReader,
  TransformStream,
  TransformStreamDefaultController,
  WritableStream,
  WritableStreamDefaultController,
  WritableStreamDefaultWriter,
} = core.loadExtScript("ext:deno_web/06_streams.js");
const { TextDecoder, TextDecoderStream, TextEncoder, TextEncoderStream } = core
  .loadExtScript("ext:deno_web/08_text_encoding.js");
const { Blob, File } = core.loadExtScript("ext:deno_web/09_file.js");

const encoder = new TextEncoder();
const decoder = new TextDecoder();

// --- Headers ---------------------------------------------------------------

const HEADER_NAME = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const HTTP_WHITESPACE_EDGES = /^[\t\n\r ]+|[\t\n\r ]+$/g;
const INVALID_HEADER_VALUE = /[\0\r\n]|[^\x00-\xff]/;

function headerName(name) {
  name = String(name);
  if (!HEADER_NAME.test(name)) {
    throw new TypeError(`Invalid header name: "${name}"`);
  }
  return name.toLowerCase();
}

function headerValue(value) {
  value = String(value).replace(HTTP_WHITESPACE_EDGES, "");
  if (INVALID_HEADER_VALUE.test(value)) {
    throw new TypeError(`Invalid header value: "${value}"`);
  }
  return value;
}

/** Raw `[name, value]` list of a Headers object, in insertion order. */
let headerList;

class Headers {
  #list = [];

  static {
    headerList = (headers) => headers.#list;
  }

  constructor(init = undefined) {
    if (init === undefined || init === null) {
      return;
    }
    if (init instanceof Headers) {
      this.#list = init.#list.map(([name, value]) => [name, value]);
      return;
    }
    if (typeof init !== "object" && typeof init !== "function") {
      throw new TypeError("Headers init must be an object or an iterable");
    }
    if (typeof init[Symbol.iterator] === "function") {
      for (const pair of init) {
        const entry = [...pair];
        if (entry.length !== 2) {
          throw new TypeError("Each header pair must have exactly 2 items");
        }
        this.append(entry[0], entry[1]);
      }
      return;
    }
    for (const name of Object.keys(init)) {
      this.append(name, init[name]);
    }
  }

  append(name, value) {
    this.#list.push([headerName(name), headerValue(value)]);
  }

  delete(name) {
    name = headerName(name);
    this.#list = this.#list.filter((entry) => entry[0] !== name);
  }

  get(name) {
    name = headerName(name);
    const values = this.#list.filter((e) => e[0] === name).map((e) => e[1]);
    return values.length === 0 ? null : values.join(", ");
  }

  getSetCookie() {
    return this.#list.filter((e) => e[0] === "set-cookie").map((e) => e[1]);
  }

  has(name) {
    name = headerName(name);
    return this.#list.some((entry) => entry[0] === name);
  }

  set(name, value) {
    name = headerName(name);
    value = headerValue(value);
    const index = this.#list.findIndex((entry) => entry[0] === name);
    if (index === -1) {
      this.#list.push([name, value]);
      return;
    }
    this.#list[index] = [name, value];
    this.#list = this.#list.filter((e, i) => i <= index || e[0] !== name);
  }

  // Sorted and combined, as the Fetch standard iterates headers.
  *entries() {
    const names = [...new Set(this.#list.map((entry) => entry[0]))].sort();
    for (const name of names) {
      if (name === "set-cookie") {
        for (const value of this.getSetCookie()) {
          yield [name, value];
        }
      } else {
        yield [name, this.get(name)];
      }
    }
  }

  *keys() {
    for (const [name] of this.entries()) {
      yield name;
    }
  }

  *values() {
    for (const [, value] of this.entries()) {
      yield value;
    }
  }

  forEach(callback, thisArg = undefined) {
    for (const [name, value] of this.entries()) {
      callback.call(thisArg, value, name, this);
    }
  }

  [Symbol.iterator]() {
    return this.entries();
  }

  get [Symbol.toStringTag]() {
    return "Headers";
  }
}

// --- Bodies ----------------------------------------------------------------

/**
 * Body state of each Request and Response: `bytes` (a Uint8Array not yet
 * exposed as a stream) or `stream`, or neither for a null body.
 */
const bodies = new WeakMap();

function copyBytes(view) {
  if (view instanceof ArrayBuffer) {
    return new Uint8Array(view.slice(0));
  }
  return new Uint8Array(
    view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength),
  );
}

/** Returns `[state, contentType]` for a BodyInit. */
function extractBody(init) {
  if (init === undefined || init === null) {
    return [{ bytes: null, stream: null, used: false }, null];
  }
  let bytes = null;
  let stream = null;
  let contentType = null;
  if (init instanceof ReadableStream) {
    if (isReadableStreamDisturbed(init) || isReadableStreamLocked(init)) {
      throw new TypeError("ReadableStream body is locked or disturbed");
    }
    stream = init;
  } else if (init instanceof ArrayBuffer || ArrayBuffer.isView(init)) {
    bytes = copyBytes(init);
  } else if (init instanceof Blob) {
    stream = init.stream();
    contentType = init.type || null;
  } else if (init instanceof URLSearchParams) {
    bytes = encoder.encode(init.toString());
    contentType = "application/x-www-form-urlencoded;charset=UTF-8";
  } else {
    bytes = encoder.encode(String(init));
    contentType = "text/plain;charset=UTF-8";
  }
  return [{ bytes, stream, used: false }, contentType];
}

function bodyStream(state) {
  if (state.stream === null && state.bytes !== null) {
    const bytes = state.bytes;
    state.bytes = null;
    state.stream = new ReadableStream({
      start(controller) {
        if (bytes.byteLength > 0) {
          controller.enqueue(bytes);
        }
        controller.close();
      },
    });
  }
  return state.stream;
}

function bodyUsed(state) {
  return state.used ||
    (state.stream !== null && isReadableStreamDisturbed(state.stream));
}

async function consumeBody(owner) {
  const state = bodies.get(owner);
  if (state === undefined) {
    throw new TypeError("Illegal invocation");
  }
  if (bodyUsed(state)) {
    throw new TypeError("Body already consumed");
  }
  state.used = true;
  if (state.bytes !== null) {
    const bytes = state.bytes;
    state.bytes = null;
    return bytes;
  }
  if (state.stream === null) {
    return new Uint8Array(0);
  }
  if (isReadableStreamLocked(state.stream)) {
    throw new TypeError("Body stream is locked");
  }
  return await readableStreamCollectIntoUint8Array(state.stream);
}

function cloneBody(state) {
  if (bodyUsed(state) || (state.stream && isReadableStreamLocked(state.stream))) {
    throw new TypeError("Cannot clone a consumed body");
  }
  if (state.stream === null) {
    return { bytes: state.bytes, stream: null, used: false };
  }
  const [first, second] = state.stream.tee();
  state.stream = first;
  return { bytes: null, stream: second, used: false };
}

function mixinBody(Class) {
  const methods = {
    get body() {
      return bodyStream(bodies.get(this));
    },
    get bodyUsed() {
      return bodyUsed(bodies.get(this));
    },
    async arrayBuffer() {
      const bytes = await consumeBody(this);
      return bytes.byteLength === bytes.buffer.byteLength
        ? bytes.buffer
        : bytes.slice().buffer;
    },
    async bytes() {
      return await consumeBody(this);
    },
    async text() {
      return decoder.decode(await consumeBody(this));
    },
    async json() {
      return JSON.parse(decoder.decode(await consumeBody(this)));
    },
    async blob() {
      const type = this.headers.get("content-type") ?? "";
      return new Blob([await consumeBody(this)], { type });
    },
  };
  Object.defineProperties(
    Class.prototype,
    Object.getOwnPropertyDescriptors(methods),
  );
}

// --- Request ---------------------------------------------------------------

const NORMALIZED_METHODS = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"];
const METHOD_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

function normalizeMethod(method) {
  method = String(method);
  if (!METHOD_TOKEN.test(method)) {
    throw new TypeError(`Invalid method: "${method}"`);
  }
  const upper = method.toUpperCase();
  if (upper === "CONNECT" || upper === "TRACE" || upper === "TRACK") {
    throw new TypeError(`Forbidden method: "${method}"`);
  }
  return NORMALIZED_METHODS.includes(upper) ? upper : method;
}

class Request {
  #method;
  #url;
  #headers;
  #signal;

  constructor(input, init = {}) {
    init ??= {};
    let source = null;
    if (input instanceof Request) {
      source = input;
      this.#url = input.#url;
    } else {
      this.#url = new URL(String(input)).href;
    }
    this.#method = normalizeMethod(init.method ?? source?.#method ?? "GET");
    this.#headers = new Headers(init.headers ?? source?.#headers);
    this.#signal = init.signal ?? source?.#signal ?? null;

    let state;
    if (init.body !== undefined && init.body !== null) {
      if (this.#method === "GET" || this.#method === "HEAD") {
        throw new TypeError("Request with GET/HEAD method cannot have body");
      }
      let contentType;
      [state, contentType] = extractBody(init.body);
      if (contentType !== null && !this.#headers.has("content-type")) {
        this.#headers.append("content-type", contentType);
      }
    } else if (source !== null) {
      // The body moves to the new request and the source counts as used.
      const sourceState = bodies.get(source);
      if (bodyUsed(sourceState)) {
        throw new TypeError("Request body already consumed");
      }
      state = { ...sourceState, used: false };
      sourceState.used = state.bytes !== null || state.stream !== null;
    } else {
      [state] = extractBody(null);
    }
    bodies.set(this, state);
  }

  get method() {
    return this.#method;
  }

  get url() {
    return this.#url;
  }

  get headers() {
    return this.#headers;
  }

  get signal() {
    this.#signal ??= new AbortController().signal;
    return this.#signal;
  }

  clone() {
    const clone = new Request(this.#url, {
      method: this.#method,
      headers: this.#headers,
      signal: this.#signal,
    });
    bodies.set(clone, cloneBody(bodies.get(this)));
    return clone;
  }

  get [Symbol.toStringTag]() {
    return "Request";
  }
}
mixinBody(Request);

// --- Response --------------------------------------------------------------

const NULL_BODY_STATUS = [101, 103, 204, 205, 304];
const REDIRECT_STATUS = [301, 302, 303, 307, 308];

/** Makes the 101 response of `Deno.upgradeWebSocket`. */
let upgradeResponse;

class Response {
  #status;
  #statusText;
  #headers;

  static {
    upgradeResponse = () => {
      const response = new Response(null);
      response.#status = 101;
      return response;
    };
  }

  constructor(body = null, init = {}) {
    init ??= {};
    const status = init.status === undefined ? 200 : Number(init.status);
    if (!Number.isInteger(status) || status < 200 || status > 599) {
      throw new RangeError(`Invalid response status: ${init.status}`);
    }
    const statusText = String(init.statusText ?? "");
    if (/[^\t\x20-\x7e\x80-\xff]/.test(statusText)) {
      throw new TypeError("Invalid response status text");
    }
    this.#status = status;
    this.#statusText = statusText;
    this.#headers = new Headers(init.headers);

    const [state, contentType] = extractBody(body);
    if (body !== null && body !== undefined) {
      if (NULL_BODY_STATUS.includes(status)) {
        throw new TypeError(`Response with status ${status} cannot have body`);
      }
      if (contentType !== null && !this.#headers.has("content-type")) {
        this.#headers.append("content-type", contentType);
      }
    }
    bodies.set(this, state);
  }

  static json(data, init = {}) {
    const text = JSON.stringify(data);
    if (text === undefined) {
      throw new TypeError("Value is not JSON serializable");
    }
    // A content-type given in init wins, as in the Fetch standard.
    const headers = new Headers(init?.headers);
    if (!headers.has("content-type")) {
      headers.set("content-type", "application/json");
    }
    return new Response(text, { ...init, headers });
  }

  static redirect(url, status = 302) {
    if (!REDIRECT_STATUS.includes(status)) {
      throw new RangeError(`Invalid redirect status: ${status}`);
    }
    const location = new URL(String(url)).href;
    return new Response(null, { status, headers: { location } });
  }

  get status() {
    return this.#status;
  }

  get statusText() {
    return this.#statusText;
  }

  get ok() {
    return this.#status >= 200 && this.#status <= 299;
  }

  get headers() {
    return this.#headers;
  }

  get type() {
    return "default";
  }

  get url() {
    return "";
  }

  get redirected() {
    return false;
  }

  clone() {
    const clone = new Response(null, {
      status: this.#status,
      statusText: this.#statusText,
      headers: this.#headers,
    });
    bodies.set(clone, cloneBody(bodies.get(this)));
    return clone;
  }

  get [Symbol.toStringTag]() {
    return "Response";
  }
}
mixinBody(Response);

// --- fetch -------------------------------------------------------------------

/**
 * Outbound fetch through the host, which only connects to the `egress` of
 * the function and rejects anything else with a TypeError. The request
 * body is sent whole; the response body is a ReadableStream read from the
 * host chunk by chunk. Redirects are not followed.
 */
async function fetch(input, init = undefined) {
  const request = new Request(input, init);
  const body = request.method === "GET" || request.method === "HEAD"
    ? new Uint8Array(0)
    : await consumeBody(request);
  const head = await op_chispa_fetch(
    request.method,
    request.url,
    headerList(request.headers).map(([name, value]) => [name, value]),
    body,
  );
  const id = head.id;
  let stream = null;
  if (request.method === "HEAD" || NULL_BODY_STATUS.includes(head.status)) {
    op_chispa_fetch_close(id);
  } else {
    stream = new ReadableStream({
      async pull(controller) {
        const chunk = await op_chispa_fetch_read(id);
        if (chunk === null) {
          controller.close();
        } else {
          controller.enqueue(chunk);
        }
      },
      cancel() {
        op_chispa_fetch_close(id);
      },
    });
  }
  return new Response(stream, {
    status: head.status,
    statusText: head.statusText,
    headers: head.headers,
  });
}

// --- Chispa.pg ---------------------------------------------------------------

/** A parameter as the host takes it: JSON values, Dates as ISO strings. */
function pgParam(value) {
  if (value === undefined || value === null) {
    return null;
  }
  if (value instanceof Date) {
    return value.toISOString();
  }
  if (typeof value === "bigint") {
    return value.toString();
  }
  return value;
}

const pg = {
  // Resolves to `{ rows, rowCount }`; a Postgres error rejects with it.
  async query(sql, params = []) {
    if (!Array.isArray(params)) {
      throw new TypeError("Chispa.pg.query params must be an array");
    }
    return await op_chispa_pg_query(String(sql), params.map(pgParam));
  },
};

// --- WebSocket ---------------------------------------------------------------

/** The socket of each response made by `Deno.upgradeWebSocket`. */
const upgrades = new WeakMap();

/** Socket of the current response, until `finish` runs it. */
let upgradedSocket = null;

const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;

/**
 * Server side of a WebSocket. The host does the handshake and moves the
 * frames; this object turns them into `open`, `message` and `close` events
 * while `finish` runs it.
 */
class WebSocket extends EventTarget {
  #readyState = CONNECTING;
  #url;

  constructor(url) {
    super();
    this.#url = url;
  }

  get url() {
    return this.#url;
  }

  get readyState() {
    return this.#readyState;
  }

  get protocol() {
    return "";
  }

  get extensions() {
    return "";
  }

  get bufferedAmount() {
    return 0;
  }

  get binaryType() {
    return "arraybuffer";
  }

  send(data) {
    if (this.#readyState === CONNECTING) {
      throw new DOMException("WebSocket is not open", "InvalidStateError");
    }
    if (this.#readyState !== OPEN) {
      return;
    }
    if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) {
      op_chispa_ws_send_binary(copyBytes(data));
    } else {
      op_chispa_ws_send_text(String(data));
    }
  }

  close(code = undefined, reason = undefined) {
    if (code !== undefined) {
      code = Number(code);
      if (code !== 1000 && !(code >= 3000 && code <= 4999)) {
        throw new DOMException(
          "The close code must be either 1000 or in the range of 3000 to 4999",
          "InvalidAccessError",
        );
      }
    }
    reason = reason === undefined ? "" : String(reason);
    if (encoder.encode(reason).byteLength > 123) {
      throw new DOMException(
        "The close reason may not be longer than 123 bytes",
        "SyntaxError",
      );
    }
    if (this.#readyState === CLOSING || this.#readyState === CLOSED) {
      return;
    }
    this.#readyState = CLOSING;
    op_chispa_ws_close(code ?? 1000, reason);
  }

  /** Delivers the host's events until the socket closes. */
  async run() {
    while (true) {
      const event = await op_chispa_ws_next();
      if (event.kind === "open") {
        this.#readyState = OPEN;
        this.dispatchEvent(new Event("open"));
      } else if (event.kind === "text") {
        this.dispatchEvent(new MessageEvent("message", { data: event.text }));
      } else if (event.kind === "binary") {
        const data = event.binary.buffer.slice(
          event.binary.byteOffset,
          event.binary.byteOffset + event.binary.byteLength,
        );
        this.dispatchEvent(new MessageEvent("message", { data }));
      } else {
        this.#readyState = CLOSED;
        this.dispatchEvent(
          new CloseEvent("close", {
            wasClean: event.code !== 1006,
            code: event.code,
            reason: event.reason,
          }),
        );
        return;
      }
    }
  }

  get [Symbol.toStringTag]() {
    return "WebSocket";
  }
}
for (const [name, value] of Object.entries({ CONNECTING, OPEN, CLOSING, CLOSED })) {
  Object.defineProperty(WebSocket, name, { value, enumerable: true });
  Object.defineProperty(WebSocket.prototype, name, { value, enumerable: true });
}
for (const name of ["open", "message", "close", "error"]) {
  defineEventHandler(WebSocket.prototype, name);
}

function upgradeWebSocket(request) {
  if (!(request instanceof Request)) {
    throw new TypeError("Deno.upgradeWebSocket requires a Request");
  }
  const upgrade = request.headers.get("upgrade") ?? "";
  if (upgrade.toLowerCase() !== "websocket") {
    throw new TypeError(
      "Invalid Header: 'upgrade' header must contain 'websocket'",
    );
  }
  const connection = request.headers.get("connection") ?? "";
  if (!connection.toLowerCase().split(",").some((t) => t.trim() === "upgrade")) {
    throw new TypeError(
      "Invalid Header: 'connection' header must contain 'Upgrade'",
    );
  }
  if (!request.headers.has("sec-websocket-key")) {
    throw new TypeError("Invalid Header: 'sec-websocket-key' header must be set");
  }
  const url = new URL(request.url);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const socket = new WebSocket(url.href);
  const response = upgradeResponse();
  upgrades.set(response, socket);
  return { socket, response };
}

// --- Deno.serve and the host entry point -----------------------------------

let serveHandler = null;
const serveInfo = Object.freeze({});

/** Reader of the streamed body of the current response, until `finish`. */
let streamReader = null;

/** Pending `EdgeRuntime.waitUntil` promises; each removes itself. */
const background = new Set();

function track(promise) {
  const settled = Promise.resolve(promise)
    .catch((error) =>
      console.error("EdgeRuntime.waitUntil promise rejected:", error)
    )
    .finally(() => background.delete(settled));
  background.add(settled);
}

/**
 * Called by the host for each invocation with
 * `{ method, url, headers: [[name, value]], body: Uint8Array | null }`.
 * Resolves to `{ status, headers: [[name, value]], body, streaming,
 * websocket }`: `body` is a Uint8Array, or null if `streaming`, when
 * `finish` sends it; with `websocket` the host upgrades the connection and
 * `finish` runs the socket.
 */
async function dispatch(raw) {
  const hasBody = raw.body !== null && raw.method !== "GET" &&
    raw.method !== "HEAD";
  const request = new Request(raw.url, {
    method: raw.method,
    headers: raw.headers,
    body: hasBody ? raw.body : null,
  });
  const response = await serveHandler(request, serveInfo);
  if (!(response instanceof Response)) {
    throw new TypeError(
      "Return value from serve handler must be a response or a promise resolving to a response",
    );
  }
  const head = {
    status: response.status,
    headers: headerList(response.headers).map(([name, value]) => [name, value]),
    body: null,
    streaming: false,
    websocket: false,
  };
  const socket = upgrades.get(response);
  if (socket !== undefined) {
    upgrades.delete(response);
    upgradedSocket = socket;
    head.websocket = true;
    return head;
  }
  const state = bodies.get(response);
  if (state.stream === null) {
    head.body = await consumeBody(response);
    return head;
  }
  if (bodyUsed(state) || isReadableStreamLocked(state.stream)) {
    throw new TypeError("Response body is already used");
  }
  state.used = true;
  streamReader = state.stream.getReader();
  head.streaming = true;
  return head;
}

/** Writes the streamed body chunk by chunk, as the host takes them. */
async function pump(reader) {
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (!(value instanceof Uint8Array)) {
        throw new TypeError("Response body chunks must be Uint8Array");
      }
      if (value.byteLength > 0 && !(await op_chispa_stream_write(value))) {
        // The client went away.
        await reader.cancel();
        return;
      }
    }
    await op_chispa_stream_end();
  } catch (error) {
    op_chispa_stream_abort();
    throw error;
  }
}

/**
 * Called by the host after the response head: sends the streamed body or
 * runs the WebSocket, if any, and resolves once that and every `waitUntil`
 * promise have settled. A failing stream rejects.
 */
async function finish() {
  const reader = streamReader;
  streamReader = null;
  const socket = upgradedSocket;
  upgradedSocket = null;
  const streamed = reader === null ? null : pump(reader);
  if (streamed !== null) {
    // Observed here; awaited below for its error.
    streamed.catch(() => {});
  }
  if (socket !== null) {
    // Its handlers may call `waitUntil` until it closes.
    await socket.run();
  }
  while (background.size > 0) {
    await Promise.allSettled([...background]);
  }
  await streamed;
}

function serve(optionsOrHandler, maybeHandler = undefined) {
  let handler = null;
  if (typeof optionsOrHandler === "function") {
    handler = optionsOrHandler;
  } else if (typeof maybeHandler === "function") {
    handler = maybeHandler;
  } else if (typeof optionsOrHandler?.handler === "function") {
    handler = optionsOrHandler.handler;
  }
  if (handler === null) {
    throw new TypeError("Deno.serve requires a handler function");
  }
  // The host counts calls, so a second call is a boot error even if the
  // TypeError below is caught.
  op_chispa_serve(dispatch, finish);
  if (serveHandler !== null) {
    throw new TypeError("Deno.serve can only be called once");
  }
  serveHandler = handler;
}

const env = {
  get(name) {
    return op_chispa_env_get(String(name)) ?? undefined;
  },
};

// Console output goes to the host, which redacts it and writes it to
// console.jsonl. deno_web prints log and info with the same level, so each
// method records its own name while it runs.
const PRINT_LEVELS = ["debug", "log", "warn", "error", "error"];
let consoleLevel = null;
const console = new Console((message, level) =>
  op_chispa_console(consoleLevel ?? PRINT_LEVELS[level] ?? "log", message)
);
for (const name of ["debug", "log", "info", "warn", "error"]) {
  const print = console[name];
  console[name] = (...args) => {
    const outer = consoleLevel;
    consoleLevel = name;
    try {
      print(...args);
    } finally {
      consoleLevel = outer;
    }
  };
}

const crypto = {
  randomUUID() {
    return op_chispa_random_uuid();
  },
};

const edgeRuntime = {
  // The invocation, and its isolate, last until the promise settles.
  waitUntil(promise) {
    track(promise);
  },
};

// Ephemeral files under a virtual /tmp/ of the isolate; the host checks
// the paths and the quota.
const tmp = {
  async writeTextFile(path, text) {
    op_chispa_tmp_write(String(path), String(text));
  },
  async readTextFile(path) {
    return op_chispa_tmp_read(String(path));
  },
  async remove(path) {
    op_chispa_tmp_remove(String(path));
  },
};

// --- Globals ---------------------------------------------------------------

function defineGlobal(name, value) {
  Object.defineProperty(globalThis, name, {
    value,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

const globals = {
  AbortController,
  AbortSignal,
  Blob,
  ByteLengthQueuingStrategy,
  CloseEvent,
  CountQueuingStrategy,
  CustomEvent,
  DOMException,
  ErrorEvent,
  Event,
  EventTarget,
  File,
  Headers,
  MessageEvent,
  ReadableByteStreamController,
  ReadableStream,
  ReadableStreamBYOBReader,
  ReadableStreamBYOBRequest,
  ReadableStreamDefaultController,
  ReadableStreamDefaultReader,
  Request,
  Response,
  TextDecoder,
  TextDecoderStream,
  TextEncoder,
  TextEncoderStream,
  TransformStream,
  TransformStreamDefaultController,
  URL,
  URLPattern,
  URLSearchParams,
  WebSocket,
  WritableStream,
  WritableStreamDefaultController,
  WritableStreamDefaultWriter,
  atob,
  btoa,
  clearInterval,
  clearTimeout,
  console,
  crypto,
  fetch,
  setInterval,
  setTimeout,
  structuredClone,
};
for (const name of Object.keys(globals)) {
  defineGlobal(name, globals[name]);
}

defineGlobal("__chispaFinalize", () => {
  delete globalThis.__chispaFinalize;
  delete globalThis.__bootstrap;
  defineGlobal("Deno", { serve, env, upgradeWebSocket });
  defineGlobal("EdgeRuntime", edgeRuntime);
  defineGlobal("Chispa", { tmp, pg });
});
