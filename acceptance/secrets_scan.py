"""secrets_scan.py: no canary value in logs, metrics, traces, alerts or the
snapshot.

Sets a canary secret (generated here) with `chispa secrets set`, deploys a
function that prints it with every console level, throws it in an error and
puts it in its response, and invokes it several times. The response body is
checked in memory and never written. Then it stops the server and searches
every file under `target/acceptance/` (except `*/secrets.json`) and every
`target/release/build/chispa-*/out/CHISPA_SNAPSHOT.bin` for
`chispa-canary-[0-9a-f]{16}`. Writes
`target/acceptance/secrets_scan/scanned.json` (`{"files", "hits"}`, a hit
being a file and an offset, never the value) and exits 0 if nothing matched
and the snapshot was among the scanned files.
"""

import re
import secrets
import subprocess
import sys

import harness

NAME = "secrets_scan"
PATTERN = re.compile(rb"chispa-canary-[0-9a-f]{16}")
CANARY = "chispa-canary-" + secrets.token_hex(8)


def exercise():
    """Runs the leaky function; returns a list of problems."""
    problems = []
    with harness.Server(NAME) as server:
        cli = subprocess.run(
            [
                harness.ensure_binary(),
                "secrets",
                "set",
                "--admin",
                f"http://{server.admin}",
                "--project",
                "scan",
                f"LEAK_SECRET={CANARY}",
            ],
            capture_output=True,
            text=True,
        )
        if cli.returncode != 0 or cli.stdout != "secrets set scan: LEAK_SECRET\n":
            # Its output is not echoed: it could hold the value.
            problems.append(f"chispa secrets set: exit {cli.returncode}, unexpected stdout")
        server.deploy("scan", "leak", "canary_leak")
        for _ in range(3):
            ok = server.request("GET", "/scan/leak")
            # The function must really hold the secret for the scan to mean
            # anything.
            if ok.status != 200 or ok.text() != f"value={CANARY}":
                problems.append(f"leak answered {ok.status} without the secret")
            thrown = server.request("GET", "/scan/leak?throw=1")
            if thrown.status != 500:
                problems.append(f"leak?throw=1 answered {thrown.status}")
    return problems


def scan():
    root = harness.ROOT / "target"
    files = [
        p
        for p in sorted((root / "acceptance").rglob("*"))
        if p.is_file() and p.name != "secrets.json"
    ]
    snapshots = sorted((root / "release" / "build").glob("chispa-*/out/CHISPA_SNAPSHOT.bin"))
    files.extend(snapshots)
    hits = []
    for path in files:
        data = path.read_bytes()
        for match in PATTERN.finditer(data):
            hits.append({"file": str(path.relative_to(harness.ROOT)), "offset": match.start()})
    names = [str(p.relative_to(harness.ROOT)) for p in files]
    return names, hits, bool(snapshots)


def main():
    problems = exercise()
    files, hits, snapshot_scanned = scan()
    harness.write_json(
        harness.artifacts_dir(NAME) / "scanned.json", {"files": files, "hits": hits}
    )
    if not snapshot_scanned:
        problems.append("no CHISPA_SNAPSHOT.bin under target/release/build/")
    for hit in hits:
        problems.append(f"canary in {hit['file']} at {hit['offset']}")
    for problem in problems:
        print(f"FAIL {problem}", file=sys.stderr)
    print(f"secrets_scan: {len(files)} files, {len(hits)} hits")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
