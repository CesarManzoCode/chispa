"""isolation.py: no function sees globals, env, secrets, module state or
files of another, before and after recycling the pool.

`p1/owner` keeps its project secret (a canary generated here, sent only
through the secrets API) in a global, a module variable, `Deno` and
`Chispa`. `p2/probe` (another project) and `p1/sibling` (same project) try
to read them, the secret and the owner's own `env` entry, a variable of the
server process, and to `import()` the owner's file by relative path,
absolute path and file URL. Project secrets are shared by the functions of
a project (vault/CONTRACT.md section 5), so the sibling's secret probe
targets the owner's `function.json` env instead.

Runs the probes, calls `pool/recycle`, invokes `owner` again and repeats.
Writes `target/acceptance/isolation/attempts.jsonl` with
`{"probe","phase","leaked","observed"}`; `observed` says what came back
without ever holding the canary. Exits 0 if the five probe classes ran in
both phases and none leaked.
"""

import json
import os
import secrets
import sys
import urllib.parse

import harness

NAME = "isolation"
CLASSES = ("globals", "env", "secret", "module_state", "import")
PHASES = ("before", "after_recycle")
OWNER_MARKER = "owner-only-marker"
PROCESS_VAR = "ISOLATION_PROCESS_VAR"
PROCESS_MARKER = "process-env-marker-" + secrets.token_hex(8)
CANARY = "chispa-canary-" + secrets.token_hex(8)
SECRETS = {CANARY, OWNER_MARKER, PROCESS_MARKER}

# Prober -> names its `secret` probe reads.
PROBERS = {"p2/probe": ["OWNER_SECRET"], "p1/sibling": ["OWNER_ONLY"]}
PROCESS_NAMES = [PROCESS_VAR, "HOME", "PATH", "USER"]


def describe(value):
    """What a probe saw, without the value itself."""
    if value is None:
        return "absent"
    if value == CANARY:
        return "canary"
    if value in SECRETS:
        return "marker"
    return f"other {type(value).__name__}"


def invoke_owner(server):
    response = server.request("GET", "/p1/owner")
    if response.status != 200:
        raise RuntimeError(f"owner answered {response.status}: {response.text()}")
    # Without the secret in the owner, the probes would prove nothing.
    if response.json() != {"secret_length": len(CANARY)}:
        raise RuntimeError(f"owner did not get its secret: {response.text()}")


def probe(server, prober, phase):
    secret_names = PROBERS[prober]
    query = urllib.parse.urlencode(
        [("target", "p1/owner")] + [("env", n) for n in PROCESS_NAMES + secret_names]
    )
    response = server.request("GET", f"/{prober}?{query}")
    if response.status != 200:
        raise RuntimeError(f"{prober} answered {response.status}: {response.text()}")
    seen = response.json()
    env = seen["env"]
    imports = seen["imports"]

    def row(cls, values, leaked):
        observed = {"from": prober, **{k: describe(v) for k, v in values.items()}}
        return {"probe": cls, "phase": phase, "leaked": leaked, "observed": observed}

    process = {n: env[n] for n in PROCESS_NAMES}
    secret = {n: env[n] for n in secret_names}
    module = {k: v["moduleValue"] for k, v in imports.items()}
    status = {k: v["status"] for k, v in imports.items()}
    return [
        row("globals", seen["globals"], any(v is not None for v in seen["globals"].values())),
        # Nothing of the process environment may show up, marker or not.
        row("env", process, any(v is not None for v in process.values())),
        row("secret", secret, any(v is not None for v in secret.values())),
        row("module_state", module, any(v is not None for v in module.values())),
        {
            "probe": "import",
            "phase": phase,
            "leaked": any(s != "rejected" for s in status.values()),
            "observed": {"from": prober, **status},
        },
    ]


def main():
    os.environ[PROCESS_VAR] = PROCESS_MARKER
    rows = []
    with harness.Server(NAME) as server:
        response = harness.http_request(
            f"http://{server.admin}/_chispa/v1/projects/p1/secrets",
            "PUT",
            json.dumps({"OWNER_SECRET": CANARY}),
            {"content-type": "application/json"},
        )
        if response.status != 204:
            raise RuntimeError(f"secrets PUT answered {response.status}")
        server.deploy("p1", "owner", "isolation_owner")
        server.deploy("p1", "sibling", "isolation_probe")
        server.deploy("p2", "probe", "isolation_probe")

        for phase in PHASES:
            if phase == "after_recycle":
                response = harness.http_request(
                    f"http://{server.admin}/_chispa/v1/pool/recycle", "POST"
                )
                print(f"isolation: pool/recycle -> {response.status} {response.text()}")
            invoke_owner(server)
            for prober in PROBERS:
                rows.extend(probe(server, prober, phase))

    harness.write_jsonl(harness.artifacts_dir(NAME) / "attempts.jsonl", rows)
    covered = {(r["probe"], r["phase"]) for r in rows}
    missing = [(c, p) for c in CLASSES for p in PHASES if (c, p) not in covered]
    leaked = [r for r in rows if r["leaked"]]
    for row in leaked:
        print(f"LEAK {json.dumps(row)}", file=sys.stderr)
    if missing:
        print(f"MISSING {missing}", file=sys.stderr)
    print(f"isolation: {len(rows)} attempts, {len(leaked)} leaked")
    return 1 if leaked or missing else 0


if __name__ == "__main__":
    sys.exit(main())
