"""routing.py: a request to /<project>/<function> returns the exact response.

Deploys two functions in two projects and checks status and body of each
request, including 404 `function_not_found`. Writes
`target/acceptance/routing/responses.jsonl` and exits 0 only if every
response matches.
"""

import json
import sys

import harness

NOT_FOUND = '{"error":"function_not_found"}'


def echo(method, path, query):
    return json.dumps(
        {"method": method, "path": path, "query": query}, separators=(",", ":")
    )


CASES = [
    ("GET", "/alpha/echo", 200, echo("GET", "/alpha/echo", "")),
    (
        "POST",
        "/alpha/echo/extra/path?x=1&y=two",
        200,
        echo("POST", "/alpha/echo/extra/path", "?x=1&y=two"),
    ),
    ("GET", "/beta/create", 201, "created"),
    ("PUT", "/beta/create/sub", 201, "created"),
    ("GET", "/beta/echo", 404, NOT_FOUND),
    ("GET", "/alpha/missing", 404, NOT_FOUND),
    ("GET", "/nothing", 404, NOT_FOUND),
]


def main():
    rows = []
    with harness.Server("routing") as server:
        server.deploy("alpha", "echo", "echo_json")
        server.deploy("beta", "create", "created_text")
        for method, path, expected_status, expected_body in CASES:
            body = "payload" if method in ("POST", "PUT") else None
            response = server.request(method, path, body)
            rows.append(
                {
                    "path": path,
                    "expected_status": expected_status,
                    "status": response.status,
                    "expected_body": expected_body,
                    "body": response.text(),
                }
            )
    harness.write_jsonl(harness.artifacts_dir("routing") / "responses.jsonl", rows)
    failed = [
        r
        for r in rows
        if r["status"] != r["expected_status"] or r["body"] != r["expected_body"]
    ]
    for row in failed:
        print(f"FAIL {json.dumps(row)}", file=sys.stderr)
    print(f"routing: {len(rows) - len(failed)}/{len(rows)} responses match")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
