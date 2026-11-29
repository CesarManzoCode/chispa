"""privileges.py: no criterion needs root, cgroups or a TAP device
(vault/CONTRACT.md sections 13 and 15).

Reads the text of every file under `acceptance/`, `scripts/` and `crates/`
(comments included, `__pycache__/` and this file excluded) and looks for
`sudo`, `TUNSETIFF`, `ip tuntap`, `ip link add` and `/sys/fs/cgroup`, the
last one being where a write to a cgroup would go. Writes `result.json`
with `{"files_checked", "matches": [{"file","line","pattern","text"}]}` and
exits 0 only if there are no matches.
"""

import sys
from pathlib import Path

import harness

NAME = "privileges"
DIRS = ("acceptance", "scripts", "crates")
PATTERNS = ("sudo", "TUNSETIFF", "ip tuntap", "ip link add", "/sys/fs/cgroup")
SELF = Path(__file__).resolve()


def main():
    files = sorted(
        path
        for top in DIRS
        for path in (harness.ROOT / top).rglob("*")
        if path.is_file() and "__pycache__" not in path.parts and path.resolve() != SELF
    )
    matches = []
    for path in files:
        text = path.read_bytes().decode("utf-8", errors="replace")
        for number, line in enumerate(text.splitlines(), start=1):
            for pattern in PATTERNS:
                if pattern in line:
                    matches.append(
                        {
                            "file": str(path.relative_to(harness.ROOT)),
                            "line": number,
                            "pattern": pattern,
                            "text": line.strip(),
                        }
                    )
    out = harness.artifacts_dir(NAME)
    harness.write_json(out / "result.json", {"files_checked": len(files), "matches": matches})
    for match in matches:
        print(f"FAIL {match['file']}:{match['line']}: {match['pattern']}")
    print(f"{NAME}: {len(files)} files, {len(matches)} matches")
    return 0 if not matches else 1


if __name__ == "__main__":
    sys.exit(main())
