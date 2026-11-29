"""custom_routes.py: per-project routes `PUT /_chispa/v1/projects/{p}/routes`.

`route_echo` answers with its `NAME` and the parsed
`x-chispa-route-params`; it is deployed as `short_fn`, `api_fn` and
`hello_fn`. The routes `/s/:code`, `/api/special`, `/api/*`,
`/api/never` (shadowed by `/api/*`) and `/hello` check the parameters,
that the first matching route wins, that an `x-chispa-route-params` sent
by the client never reaches the function (neither through a route nor on
a direct call) and that a path without a match is 404
`function_not_found`. Writes `target/acceptance/custom_routes/result.json`
with `{"expected","observed"}` and exits 0 only if they match exactly.
"""

import json
import sys

import harness

NAME = "custom_routes"
FORGED = {"x-chispa-route-params": json.dumps({"forged": "1"})}
ROUTES = [
    {"pattern": "/s/:code", "function": "short_fn"},
    {"pattern": "/api/special", "function": "hello_fn"},
    {"pattern": "/api/*", "function": "api_fn"},
    {"pattern": "/api/never", "function": "hello_fn"},
    {"pattern": "/hello", "function": "hello_fn"},
]


def deploy_named(server, function):
    """Deploys `route_echo` as `function`, with `NAME` set to it."""
    directory = harness.FUNCTIONS / "route_echo"
    manifest = json.loads((directory / "function.json").read_text(encoding="utf-8"))
    manifest["env"] = {"NAME": function}
    files = {
        "function.json": json.dumps(manifest),
        "index.js": (directory / "index.js").read_text(encoding="utf-8"),
    }
    response = harness.http_request(
        f"http://{server.admin}/_chispa/v1/projects/r/functions/{function}",
        "PUT",
        json.dumps({"files": files}),
        {"content-type": "application/json"},
    )
    if response.status != 200:
        raise RuntimeError(f"deploy {function} failed: {response.status} {response.text()}")


def answer(server, path, headers=None):
    response = server.request("GET", path, headers=headers)
    if response.status != 200:
        return {"status": response.status, "error": response.headers.get("x-chispa-error")}
    return response.json()


def main():
    with harness.Server(NAME) as server:
        for function in ["short_fn", "api_fn", "hello_fn"]:
            deploy_named(server, function)
        put = harness.http_request(
            f"http://{server.admin}/_chispa/v1/projects/r/routes",
            "PUT",
            json.dumps({"routes": ROUTES}),
            {"content-type": "application/json"},
        )
        routes_file = server.data / "projects" / "r" / "routes.json"
        saved = json.loads(routes_file.read_text(encoding="utf-8")) if routes_file.exists() else None
        observed = {
            "put": {"status": put.status, "body": put.json()},
            "saved": saved,
            "param": answer(server, "/r/s/abc123?x=1"),
            "wildcard": answer(server, "/r/api/v1/users"),
            "literal_before_wildcard": answer(server, "/r/api/special"),
            "wildcard_before_literal": answer(server, "/r/api/never"),
            "forged_on_route": answer(server, "/r/hello", FORGED),
            "forged_on_function": answer(server, "/r/short_fn", FORGED),
            "no_match": answer(server, "/r/nope/x"),
        }

    expected = {
        "put": {"status": 200, "body": {"routes": len(ROUTES)}},
        "saved": {"routes": ROUTES},
        "param": {"fn": "short_fn", "params": {"code": "abc123"}},
        "wildcard": {"fn": "api_fn", "params": {"*": "v1/users"}},
        "literal_before_wildcard": {"fn": "hello_fn", "params": {}},
        "wildcard_before_literal": {"fn": "api_fn", "params": {"*": "never"}},
        "forged_on_route": {"fn": "hello_fn", "params": {}},
        "forged_on_function": {"fn": "short_fn", "params": None},
        "no_match": {"status": 404, "error": "function_not_found"},
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} custom_routes: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
