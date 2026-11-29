"""auth.py: JWT verification with `verify_jwt: true` (vault/CONTRACT.md §10).

`jwt_claims` answers with the `sub` and `role` it receives in
`x-chispa-claims`. Tokens are signed here (HS256 with `hmac` and
`base64`) with the project secret `CHISPA_JWT_SECRET`: a valid one gets
200 with its claims; a wrong signature, an expired token and a missing
header get 401 `invalid_jwt`; and an `x-chispa-claims` forged by the
client next to a valid token does not reach the function. Writes
`target/acceptance/auth/result.json` with `{"expected","observed"}` and
exits 0 only if they match exactly.
"""

import base64
import hashlib
import hmac
import json
import sys
import time

import harness

NAME = "auth"


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def sign(claims, secret):
    header = b64url(json.dumps({"alg": "HS256", "typ": "JWT"}).encode())
    payload = b64url(json.dumps(claims).encode())
    message = f"{header}.{payload}"
    mac = hmac.new(secret.encode(), message.encode(), hashlib.sha256).digest()
    return f"{message}.{b64url(mac)}"


def answer(server, headers):
    response = server.request("GET", "/a/jwt_claims", headers=headers)
    observed = {"status": response.status}
    if response.status == 200:
        observed["claims"] = response.json()
    else:
        observed["error"] = response.headers.get("x-chispa-error")
        observed["body"] = response.json()
    return observed


def main():
    secret = harness.canary()
    now = int(time.time())
    claims = {"sub": "user-1", "role": "authenticated", "exp": now + 3600}
    valid = sign(claims, secret)
    bearer = {"authorization": f"Bearer {valid}"}
    forged_claims = json.dumps({"sub": "forged", "role": "service_role"})
    with harness.Server(NAME) as server:
        server.set_secrets("a", {"CHISPA_JWT_SECRET": secret})
        server.deploy("a", "jwt_claims", "jwt_claims")
        observed = {
            "valid": answer(server, bearer),
            "bad_signature": answer(
                server, {"authorization": f"Bearer {sign(claims, harness.canary())}"}
            ),
            "expired": answer(
                server,
                {"authorization": f"Bearer {sign({**claims, 'exp': now - 3600}, secret)}"},
            ),
            "missing": answer(server, {}),
            "forged_claims": answer(server, {**bearer, "x-chispa-claims": forged_claims}),
        }

    accepted = {"status": 200, "claims": {"sub": "user-1", "role": "authenticated"}}
    rejected = {"status": 401, "error": "invalid_jwt", "body": {"error": "invalid_jwt"}}
    expected = {
        "valid": accepted,
        "bad_signature": rejected,
        "expired": rejected,
        "missing": rejected,
        "forged_claims": accepted,
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} auth: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
