"""example_mcp.py: the MCP server of `examples/mcp-server` end to end.

Deploys the example from `examples/` and sends, as Streamable HTTP POSTs
with the transport headers (`Accept`, `MCP-Protocol-Version`, `Mcp-Method`
and `Mcp-Name`), `server/discover`, `tools/list`, `tools/call add {a:2,b:3}`
and an unknown method. Compares the fields fixed by the 2026-07-28
specification: supported versions, tool name, `resultType`, the text "5",
the cacheable fields and the 404 `-32601` of the unknown method. Writes
`target/acceptance/example_mcp/result.json` with `{"expected","observed"}`
and exits 0 only if they match exactly.
"""

import json
import sys

import harness

NAME = "example_mcp"
VERSION = "2026-07-28"
META = {
    "io.modelcontextprotocol/protocolVersion": VERSION,
    "io.modelcontextprotocol/clientInfo": {"name": "example_mcp", "version": "1.0.0"},
    "io.modelcontextprotocol/clientCapabilities": {},
}


def rpc(server, request_id, method, params=None):
    params = {**(params or {}), "_meta": META}
    headers = {
        "content-type": "application/json",
        "accept": "application/json, text/event-stream",
        "mcp-protocol-version": VERSION,
        "mcp-method": method,
    }
    if method == "tools/call":
        headers["mcp-name"] = params["name"]
    body = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
    response = server.request("POST", "/mcp/server", json.dumps(body), headers)
    return response.status, response.headers.get("content-type"), response.json()


def main():
    with harness.Server(NAME) as server:
        server.deploy("mcp", "server", harness.EXAMPLES / "mcp-server")
        status, ctype, discover = rpc(server, 1, "server/discover")
        observed = {
            "discover": {
                "status": status,
                "content_type": ctype,
                "id": discover.get("id"),
                "resultType": discover["result"].get("resultType"),
                "supportedVersions": discover["result"].get("supportedVersions"),
                "tools_capability": "tools" in discover["result"].get("capabilities", {}),
                "cacheable": {"ttlMs", "cacheScope"} <= discover["result"].keys(),
            }
        }
        status, ctype, listed = rpc(server, 2, "tools/list")
        tools = listed["result"].get("tools", [])
        observed["list"] = {
            "status": status,
            "content_type": ctype,
            "resultType": listed["result"].get("resultType"),
            "tools": [tool.get("name") for tool in tools],
            "input_type": tools[0].get("inputSchema", {}).get("type") if tools else None,
            "cacheable": {"ttlMs", "cacheScope"} <= listed["result"].keys(),
        }
        status, ctype, called = rpc(
            server, 3, "tools/call", {"name": "add", "arguments": {"a": 2, "b": 3}}
        )
        observed["call"] = {
            "status": status,
            "content_type": ctype,
            "resultType": called["result"].get("resultType"),
            "content": called["result"].get("content"),
        }
        status, ctype, unknown = rpc(server, 4, "nope/missing")
        observed["unknown"] = {
            "status": status,
            "content_type": ctype,
            "id": unknown.get("id"),
            "code": unknown.get("error", {}).get("code"),
        }

    expected = {
        "discover": {
            "status": 200,
            "content_type": "application/json",
            "id": 1,
            "resultType": "complete",
            "supportedVersions": [VERSION],
            "tools_capability": True,
            "cacheable": True,
        },
        "list": {
            "status": 200,
            "content_type": "application/json",
            "resultType": "complete",
            "tools": ["add"],
            "input_type": "object",
            "cacheable": True,
        },
        "call": {
            "status": 200,
            "content_type": "application/json",
            "resultType": "complete",
            "content": [{"type": "text", "text": "5"}],
        },
        "unknown": {
            "status": 404,
            "content_type": "application/json",
            "id": 4,
            "code": -32601,
        },
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} example_mcp: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
