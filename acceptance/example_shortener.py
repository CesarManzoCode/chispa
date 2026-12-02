"""example_shortener.py: the URL shortener of `examples/url-shortener`.

Starts the harness Postgres, creates the table from the example's
`schema.sql`, sets `DATABASE_URL`, deploys the example from `examples/`
and the route `/s/:code`. A POST with a URL must answer 201 with a code;
`GET /<p>/s/<code>` must answer 302 with exactly that URL in `Location`,
and an unknown code 404. Writes
`target/acceptance/example_shortener/result.json` with
`{"expected","observed"}` and exits 0 only if they match exactly.
"""

import json
import sys

import harness

NAME = "example_shortener"
EXAMPLE = harness.EXAMPLES / "url-shortener"
TARGET = "https://example.com/docs/intro?lang=es#start"


def main():
    with harness.Postgres(NAME) as pg, harness.Server(NAME) as server:
        pg.psql((EXAMPLE / "schema.sql").read_text(encoding="utf-8"))
        server.set_secrets("links", {"DATABASE_URL": pg.url})
        server.deploy("links", "shortener", EXAMPLE)
        routes = harness.http_request(
            f"http://{server.admin}/_chispa/v1/projects/links/routes",
            "PUT",
            json.dumps({"routes": [{"pattern": "/s/:code", "function": "shortener"}]}),
            {"content-type": "application/json"},
        )
        created = server.request(
            "POST",
            "/links/shortener",
            json.dumps({"url": TARGET}),
            {"content-type": "application/json"},
        )
        code = created.json().get("code") if created.status == 201 else None
        redirect = server.request("GET", f"/links/s/{code}")
        unknown = server.request("GET", "/links/s/doesnotexist")
        observed = {
            "routes": routes.status,
            "create": {"status": created.status, "has_code": isinstance(code, str) and code != ""},
            "redirect": {"status": redirect.status, "location": redirect.headers.get("location")},
            "unknown": unknown.status,
        }

    expected = {
        "routes": 200,
        "create": {"status": 201, "has_code": True},
        "redirect": {"status": 302, "location": TARGET},
        "unknown": 404,
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} example_shortener: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
