"""suite.py: the whole acceptance suite runs without an external network and
under the RSS cap (vault/CONTRACT.md section 15, D10 and D12).

Outside, it fetches the dependencies with `scripts/fetch-deps.sh` and builds
the release binary, because neither can be done without a network. Then it
runs itself again with `--inner` inside `unshare -rn` (with `lo` up) and,
inside that, a second `unshare --user` that maps the user back to its own
uid and gid, since Postgres does not start as root.

Inside, it checks that a `connect` to 1.1.1.1:443 fails and, if it does,
runs every `acceptance/*.py` except `harness.py` and this file one after
another, `secrets_scan.py` last so that it scans the artifacts of all the
others. A thread samples every 100 ms the sum of `VmRSS` of the whole
process tree of this script. The output of each script goes to
`target/acceptance/suite/<script>.log`. Writes `rss.json` with
`{"netns", "cap_bytes", "peak_bytes", "samples": [{"t","bytes","script"}],
"scripts": {name: exit code}}` (`null` if the script did not end within
`TIMEOUT_S`) and exits 0 only if `netns` is true, every script exited 0
(or 77 the `microvm_*` ones when `/dev/kvm` is missing) and the peak is
not above the cap.
"""

import os
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

import harness

NAME = "suite"
CAP_BYTES = 3 * 1024**3
SAMPLE_S = 0.1
TIMEOUT_S = 1800
KVM = "/dev/kvm"
SKIPPED = {"harness.py", "suite.py"}
LAST = "secrets_scan.py"


def outer():
    subprocess.run([harness.ROOT / "scripts" / "fetch-deps.sh"], cwd=harness.ROOT, check=True)
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--bin", "chispa"],
        cwd=harness.ROOT,
        check=True,
    )
    inner = (
        "ip link set lo up && exec unshare --user"
        f" --map-user={os.getuid()} --map-group={os.getgid()}"
        " python3 acceptance/suite.py --inner"
    )
    return subprocess.run(["unshare", "-rn", "sh", "-c", inner], cwd=harness.ROOT).returncode


def isolated():
    """True if a TCP connect to an external address fails."""
    try:
        with socket.create_connection(("1.1.1.1", 443), timeout=3):
            return False
    except OSError:
        return True


def tree_rss(root):
    """Sum of `VmRSS` in bytes of `root` and all its descendants."""
    children = {}
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            stat = Path(f"/proc/{entry}/stat").read_text()
        except OSError:
            continue
        # The command name may contain spaces and parentheses.
        ppid = int(stat[stat.rindex(")") + 2 :].split()[1])
        children.setdefault(ppid, []).append(int(entry))
    total = 0
    pending = [root]
    while pending:
        pid = pending.pop()
        pending.extend(children.get(pid, []))
        try:
            status = Path(f"/proc/{pid}/status").read_text()
        except OSError:
            continue
        for line in status.splitlines():
            if line.startswith("VmRSS:"):
                total += int(line.split()[1]) * 1024
    return total


def inner():
    out = harness.artifacts_dir(NAME)
    netns = isolated()
    scripts = sorted(
        path.name
        for path in (harness.ROOT / "acceptance").glob("*.py")
        if path.name not in SKIPPED
    )
    if LAST in scripts:
        scripts.remove(LAST)
        scripts.append(LAST)
    codes = {}
    samples = []
    current = [None]
    done = threading.Event()
    start = time.monotonic()

    def sample():
        while not done.is_set():
            samples.append(
                {
                    "t": round(time.monotonic() - start, 3),
                    "bytes": tree_rss(os.getpid()),
                    "script": current[0],
                }
            )
            done.wait(SAMPLE_S)

    sampler = threading.Thread(target=sample)
    sampler.start()
    if netns:
        for script in scripts:
            current[0] = script
            print(f"{NAME}: running {script}", flush=True)
            with open(out / f"{Path(script).stem}.log", "wb") as log:
                try:
                    codes[script] = subprocess.run(
                        [sys.executable, harness.ROOT / "acceptance" / script],
                        cwd=harness.ROOT,
                        stdout=log,
                        stderr=subprocess.STDOUT,
                        timeout=TIMEOUT_S,
                    ).returncode
                except subprocess.TimeoutExpired:
                    codes[script] = None
            print(f"{NAME}: {script} exited {codes[script]}", flush=True)
    done.set()
    sampler.join()

    peak = max((row["bytes"] for row in samples), default=0)
    harness.write_json(
        out / "rss.json",
        {
            "netns": netns,
            "cap_bytes": CAP_BYTES,
            "peak_bytes": peak,
            "samples": samples,
            "scripts": codes,
        },
    )
    kvm = os.path.exists(KVM) and os.access(KVM, os.R_OK | os.W_OK)

    def passed(script, code):
        return code == 0 or (code == 77 and script.startswith("microvm_") and not kvm)

    checks = {
        "no external network": netns,
        "every script passed": netns and all(passed(s, c) for s, c in codes.items()),
        f"peak {peak} <= cap {CAP_BYTES}": peak <= CAP_BYTES,
    }
    for script, code in codes.items():
        if not passed(script, code):
            print(f"FAIL {script} exited {code}")
    for check, ok in checks.items():
        print(f"{'ok  ' if ok else 'FAIL'} {check}")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(inner() if "--inner" in sys.argv[1:] else outer())
