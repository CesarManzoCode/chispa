"""cli.py: `chispa serve`, `chispa deploy` and `chispa logs` from the shell.

Runs `chispa serve` as a subprocess, deploys `cli_hello` (which logs
`console.log("hello from cli")`) with `chispa deploy`, invokes it once and
runs `chispa logs --data <dir> -n 10` until both lines of the invocation
are written (at most 5 s). Writes `target/acceptance/cli/cli.json` with
`{"commands": [{"argv","exit","stdout"}]}` and exits 0 only if `deploy`
printed `deployed cli/hello v1` and `logs` printed an invocation line that
matches the format of vault/CONTRACT.md §12 and a line
`console.log: hello from cli`.
"""

import re
import subprocess
import sys
import time

import harness

NAME = "cli"
INVOCATION_LINE = re.compile(r"^\S+ \S+/\S+ v\d+ \d{3} \w+ \d+ms id=[0-9a-f-]{36}$")
CONSOLE_SUFFIX = " console.log: hello from cli"


def run(argv):
    """Runs a CLI command and returns its `cli.json` entry."""
    argv = [str(arg) for arg in argv]
    done = subprocess.run(argv, capture_output=True, text=True, timeout=60)
    return {"argv": argv, "exit": done.returncode, "stdout": done.stdout}


def logs_ok(stdout):
    lines = stdout.splitlines()
    invocation = any(INVOCATION_LINE.match(line) for line in lines)
    console = any(line.endswith(CONSOLE_SUFFIX) for line in lines)
    return invocation, console


def main():
    binary = harness.ensure_binary()
    commands = []
    server = harness.Server(NAME)
    with server:
        deploy = run([
            binary, "deploy", "--admin", f"http://{server.admin}",
            "--project", "cli", "--function", "hello",
            harness.FUNCTIONS / "cli_hello",
        ])
        commands.append(deploy)
        status = server.request("GET", "/cli/hello").status

        # The invocation line is written once the invocation has ended.
        deadline = time.monotonic() + 5
        while True:
            logs = run([binary, "logs", "--data", server.data, "-n", "10"])
            if all(logs_ok(logs["stdout"])) or time.monotonic() > deadline:
                break
            time.sleep(0.1)
        commands.append(logs)
    commands.insert(0, {
        "argv": server.argv,
        "exit": server.process.returncode,
        "stdout": server.ready_line,
    })
    harness.write_json(harness.artifacts_dir(NAME) / "cli.json", {"commands": commands})

    deployed = deploy["exit"] == 0 and deploy["stdout"].strip() == "deployed cli/hello v1"
    invocation, console = logs_ok(logs["stdout"])
    ok = deployed and status == 200 and logs["exit"] == 0 and invocation and console
    print(
        f"{'ok  ' if ok else 'FAIL'} cli: deployed={deployed} status={status} "
        f"invocation_line={invocation} console_line={console}"
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
