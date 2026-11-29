"""example_ai.py: the local inference of `examples/ai-inference`.

Starts the system `llama-server` with SmolLM2-135M-Instruct Q8_0 through
the harness, sets the secret `AI_URL`, deploys the example from
`examples/` with its `egress` pointed at that server, and POSTs a prompt.
Expects 200, a non-empty `completion` and `completion_tokens >= 1`. Writes
the raw answer to `target/acceptance/example_ai/response.json` and
`result.json` with `{"expected","observed"}`, and exits 0 only if they
match exactly. Exits 1 with the reason if `llama-server` is not on the PATH.
"""

import json
import shutil
import sys

import harness

NAME = "example_ai"


def main():
    if shutil.which("llama-server") is None:
        print("FAIL example_ai: llama-server is not on the PATH")
        return 1
    with harness.LlamaServer(NAME) as llama, harness.Server(NAME) as server:
        server.set_secrets("ai", {"AI_URL": llama.url})
        server.deploy(
            "ai", "infer", harness.EXAMPLES / "ai-inference", {"egress": [llama.egress]}
        )
        response = server.request(
            "POST",
            "/ai/infer",
            json.dumps({"prompt": "Say hello in one short sentence."}),
            {"content-type": "application/json"},
            timeout=120,
        )
    artifacts = harness.artifacts_dir(NAME)
    (artifacts / "response.json").write_bytes(response.body)
    try:
        body = response.json()
    except ValueError:
        body = {}
    completion = body.get("completion")
    tokens = body.get("completion_tokens")
    observed = {
        "status": response.status,
        "non_empty": isinstance(completion, str) and completion.strip() != "",
        "tokens_ok": isinstance(tokens, int) and not isinstance(tokens, bool) and tokens >= 1,
    }
    expected = {"status": 200, "non_empty": True, "tokens_ok": True}
    harness.write_json(artifacts / "result.json", {"expected": expected, "observed": observed})
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} example_ai: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
