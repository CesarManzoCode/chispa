"""example_site.py: the static site of `examples/static-site` end to end.

Deploys the example from `examples/` and requests `/`, `/style.css` and a
path that does not exist, comparing status, `Content-Type` and body with
the files of the example (`404.html` for the missing path). Then repeats
`/` with `If-None-Match` set to the `ETag` it received and expects 304, the
same `ETag` and an empty body. Writes
`target/acceptance/example_site/result.json` with `{"expected","observed"}`
and exits 0 only if they match exactly.
"""

import sys

import harness

NAME = "example_site"
SITE = harness.EXAMPLES / "static-site"
HTML = "text/html; charset=utf-8"


def fetch(server, path, headers=None):
    response = server.request("GET", f"/web/site{path}", headers=headers)
    return response, {
        "status": response.status,
        "content_type": response.headers.get("content-type"),
        "body": response.text(),
    }


def main():
    with harness.Server(NAME) as server:
        server.deploy("web", "site", SITE)
        index, index_seen = fetch(server, "/")
        _, style_seen = fetch(server, "/style.css")
        _, missing_seen = fetch(server, "/no-such-page")
        etag = index.headers.get("etag")
        cached, _ = fetch(server, "/", {"if-none-match": etag or '"none"'})
        observed = {
            "index": index_seen,
            "style": style_seen,
            "missing": missing_seen,
            "has_etag": etag is not None,
            "revalidate": {
                "status": cached.status,
                "same_etag": cached.headers.get("etag") == etag,
                "body": cached.text(),
            },
        }

    def page(name):
        return (SITE / name).read_text(encoding="utf-8")

    expected = {
        "index": {"status": 200, "content_type": HTML, "body": page("index.html")},
        "style": {
            "status": 200,
            "content_type": "text/css; charset=utf-8",
            "body": page("style.css"),
        },
        "missing": {"status": 404, "content_type": HTML, "body": page("404.html")},
        "has_etag": True,
        "revalidate": {"status": 304, "same_etag": True, "body": ""},
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} example_site: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
