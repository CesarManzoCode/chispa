"""microvm_parity.py: the same function answers the same in an isolate and
in a Firecracker microVM (vault/CONTRACT.md sections 13 and 15).

Exits 77 if /dev/kvm is missing or not readable and writable. Otherwise it
fetches Firecracker and the guest kernel if missing, builds the guest image
in `target/acceptance/microvm_parity/image/`, starts the server with the
`microvm` configuration, deploys `acceptance/functions/parity/` as
`p/parity_isolate` and as `p/parity_vm` with `tier: "microvm"`, and sends
the same request to both. Writes `result.json` with
`{"isolate": {"status","body"}, "microvm": {"status","body"},
"restored": null}` and a copy of `events.jsonl`, and exits 0 only if both
answered 200 with the same body.
"""

import os
import shutil
import subprocess
import sys

import harness

NAME = "microvm_parity"
KVM = "/dev/kvm"
# Path, query and body of the request sent to both functions.
TAIL = "/echo/a/b?x=1&y=dos"
BODY = "cuerpo de prueba: ñandú 🦀\n" * 8


def main():
    if not os.path.exists(KVM) or not os.access(KVM, os.R_OK | os.W_OK):
        print(f"{NAME}: {KVM} is not readable and writable", file=sys.stderr)
        return 77
    firecracker = harness.ensure_dep("firecracker")
    kernel = harness.ensure_dep("vmlinux")
    binary = harness.ensure_binary()
    out = harness.artifacts_dir(NAME)
    image = out / "image"
    if image.exists():
        shutil.rmtree(image)
    subprocess.run(
        [binary, "microvm", "build-image", "--out", image], cwd=harness.ROOT, check=True
    )
    config = {
        "microvm": {
            "firecracker_bin": str(firecracker),
            "kernel": str(kernel),
            "rootfs": str(image / "rootfs.ext4"),
        }
    }
    results = {}
    with harness.Server(NAME, config) as server:
        server.deploy("p", "parity_isolate", "parity")
        server.deploy("p", "parity_vm", "parity", {"tier": "microvm"})
        headers = {"content-type": "text/plain; charset=utf-8"}
        for tier, function in (("isolate", "parity_isolate"), ("microvm", "parity_vm")):
            # The first microvm request boots the VM.
            response = server.request(
                "POST", f"/p/{function}{TAIL}", BODY, headers, timeout=120
            )
            results[tier] = {"status": response.status, "body": response.text()}
    events = server.data / "microvm" / "events.jsonl"
    if events.exists():
        shutil.copy(events, out / "events.jsonl")
    results["restored"] = None
    harness.write_json(out / "result.json", results)

    isolate, microvm = results["isolate"], results["microvm"]
    same = isolate["status"] == 200 and isolate == microvm
    if not same:
        print(f"FAIL isolate={isolate} microvm={microvm}", file=sys.stderr)
    print(f"{NAME}: {'same' if same else 'different'} response on both tiers")
    return 0 if same else 1


if __name__ == "__main__":
    sys.exit(main())
