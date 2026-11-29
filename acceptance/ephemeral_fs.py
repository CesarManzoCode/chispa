"""ephemeral_fs.py: `Chispa.tmp` keeps files per isolate under `/tmp/`,
rejects other paths and loses its files when the isolate is destroyed.

`tmp_fs` writes and reads `/tmp/note.txt` and tries `/etc/passwd` and
`/tmp/../x` (both must throw `TypeError`); the file is still there on the
next request to the same warm isolate (one worker,
`max_isolates_per_function` 1); after `POST /_chispa/v1/pool/recycle` the
new isolate does not see it and `<data>/tmp/` holds no directory. Writes
`target/acceptance/ephemeral_fs/result.json` with `{"expected","observed"}`
and exits 0 only if they match exactly.
"""

import sys

import harness

NAME = "ephemeral_fs"
CONFIG = {"workers": 1, "max_isolates_per_function": 1}


def main():
    with harness.Server(NAME, CONFIG) as server:
        server.deploy("fs", "tmp_fs", "tmp_fs")
        written = server.request("GET", "/fs/tmp_fs?step=write").json()
        before = server.request("GET", "/fs/tmp_fs?step=check").json()
        recycled = harness.http_request(
            f"http://{server.admin}/_chispa/v1/pool/recycle", "POST"
        ).json()
        after = server.request("GET", "/fs/tmp_fs?step=check").json()
        tmp_root = server.data / "tmp"
        leftovers = sorted(p.name for p in tmp_root.iterdir()) if tmp_root.exists() else []

    expected = {
        "read": "hola-tmp",
        "etc_passwd": "TypeError",
        "dotdot": "TypeError",
        "exists_before_recycle": True,
        "recycled_some": True,
        "exists_after_recycle": False,
        "tmp_dirs_after_recycle": [],
    }
    observed = {
        "read": written.get("read"),
        "etc_passwd": written.get("etc_passwd"),
        "dotdot": written.get("dotdot"),
        "exists_before_recycle": before.get("exists"),
        "recycled_some": recycled.get("destroyed", 0) > 0,
        "exists_after_recycle": after.get("exists"),
        "tmp_dirs_after_recycle": leftovers,
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} ephemeral_fs: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
