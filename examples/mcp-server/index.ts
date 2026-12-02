// Stateless MCP server, revision 2026-07-28, over Streamable HTTP: one
// JSON-RPC 2.0 request per POST, answered with a single application/json
// object. There is no `initialize` and no session; every request carries its
// protocol version in `params._meta` and in the `MCP-Protocol-Version`
// header, which must match.

const PROTOCOL_VERSION = "2026-07-28";
const SERVER_INFO = { name: "chispa-mcp-example", version: "1.0.0" };
const HEADER_MISMATCH = -32020;
const UNSUPPORTED_PROTOCOL_VERSION = -32022;

const ADD_TOOL = {
  name: "add",
  title: "Add",
  description: "Adds two numbers and returns the sum as text.",
  inputSchema: {
    type: "object",
    properties: {
      a: { type: "number", description: "First addend" },
      b: { type: "number", description: "Second addend" },
    },
    required: ["a", "b"],
  },
};

type Id = string | number;

function reply(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function error(status: number, id: Id | undefined, code: number, message: string, data?: unknown) {
  const err: Record<string, unknown> = { code, message };
  if (data !== undefined) err.data = data;
  return reply(status, id === undefined ? { jsonrpc: "2.0", error: err } : { jsonrpc: "2.0", id, error: err });
}

function result(id: Id, value: Record<string, unknown>): Response {
  return reply(200, {
    jsonrpc: "2.0",
    id,
    result: {
      resultType: "complete",
      ...value,
      _meta: { "io.modelcontextprotocol/serverInfo": SERVER_INFO },
    },
  });
}

// `Mcp-Name` may carry `=?base64?<utf-8 as base64>?=`.
function decodeHeader(value: string): string {
  const match = /^=\?base64\?(.*)\?=$/.exec(value);
  if (!match) return value;
  const bytes = Uint8Array.from(atob(match[1]), (c) => c.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}

function callTool(id: Id, params: Record<string, unknown>): Response {
  if (params.name !== ADD_TOOL.name) {
    return error(200, id, -32602, `Unknown tool: ${String(params.name)}`);
  }
  const args = (params.arguments ?? {}) as Record<string, unknown>;
  if (typeof args.a !== "number" || typeof args.b !== "number") {
    return result(id, {
      content: [{ type: "text", text: "Arguments a and b must be numbers." }],
      isError: true,
    });
  }
  return result(id, { content: [{ type: "text", text: String(args.a + args.b) }] });
}

Deno.serve(async (req) => {
  if (req.method !== "POST") {
    return new Response(null, { status: 405, headers: { allow: "POST" } });
  }
  // DNS rebinding guard: a browser origin must be this same host.
  const origin = req.headers.get("origin");
  if (origin !== null) {
    let host: string | null = null;
    try {
      host = new URL(origin).host;
    } catch {
      // An unparseable origin is invalid.
    }
    if (host !== new URL(req.url).host) return error(403, undefined, -32600, "Invalid Origin");
  }

  let message;
  try {
    message = JSON.parse(await req.text());
  } catch {
    return error(400, undefined, -32700, "Parse error");
  }
  if (
    message === null || typeof message !== "object" || Array.isArray(message) ||
    message.jsonrpc !== "2.0" || typeof message.method !== "string"
  ) {
    return error(400, undefined, -32600, "Invalid Request");
  }
  // A notification has no id: accepted with 202 and no body.
  if (!("id" in message)) return new Response(null, { status: 202 });
  const id: Id = message.id;
  const method: string = message.method;
  const params = (message.params ?? {}) as Record<string, unknown>;
  const meta = (params._meta ?? {}) as Record<string, unknown>;

  const versionHeader = req.headers.get("mcp-protocol-version");
  const methodHeader = req.headers.get("mcp-method");
  if (versionHeader === null) return error(400, id, HEADER_MISMATCH, "Missing MCP-Protocol-Version header");
  if (methodHeader === null) return error(400, id, HEADER_MISMATCH, "Missing Mcp-Method header");
  const requested = meta["io.modelcontextprotocol/protocolVersion"];
  if (versionHeader !== requested) {
    return error(400, id, HEADER_MISMATCH, "MCP-Protocol-Version header does not match _meta");
  }
  if (methodHeader !== method) {
    return error(400, id, HEADER_MISMATCH, "Mcp-Method header does not match method");
  }
  if (requested !== PROTOCOL_VERSION) {
    return error(400, id, UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version", {
      supported: [PROTOCOL_VERSION],
      requested,
    });
  }
  if (method === "tools/call") {
    const nameHeader = req.headers.get("mcp-name");
    if (nameHeader === null) return error(400, id, HEADER_MISMATCH, "Missing Mcp-Name header");
    if (decodeHeader(nameHeader) !== params.name) {
      return error(400, id, HEADER_MISMATCH, "Mcp-Name header does not match params.name");
    }
  }

  switch (method) {
    case "server/discover":
      return result(id, {
        supportedVersions: [PROTOCOL_VERSION],
        capabilities: { tools: {} },
        ttlMs: 60000,
        cacheScope: "public",
      });
    case "tools/list":
      return result(id, { tools: [ADD_TOOL], ttlMs: 60000, cacheScope: "public" });
    case "tools/call":
      return callTool(id, params);
    default:
      return error(404, id, -32601, "Method not found");
  }
});
