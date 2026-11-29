"""storage_realtime.py: Storage and Realtime of `chispa services` (§10).

`storage_roundtrip` uploads an object, lists it, downloads it, deletes it
and reads it again (404), reaching `chispa services` with `fetch` through
its `egress` list, and checks that a destination outside the list is a
`TypeError`. A WebSocket client subscribes to `room-1`; `broadcaster`
sends a broadcast to it and the client must get the exact frame. A Storage
call without the service key gets 401. Writes
`target/acceptance/storage_realtime/result.json` with
`{"expected","observed"}` and exits 0 only if they match exactly.
"""

import json
import sys

import harness

NAME = "storage_realtime"


def main():
    with harness.Services(NAME) as services, harness.Server(NAME) as server:
        server.set_secrets("s", {"STORAGE_URL": services.url(), "SERVICE_KEY": services.key})
        egress = {"egress": [services.addr]}
        server.deploy("s", "storage_roundtrip", "storage_roundtrip", egress)
        server.deploy("s", "broadcaster", "broadcaster", egress)

        storage = server.request("GET", "/s/storage_roundtrip")
        subscriber = harness.WebSocketClient(services.addr, "/realtime/v1/websocket?topic=room-1")
        broadcast = server.request("GET", "/s/broadcaster")
        frame = subscriber.recv()
        subscriber.close()
        without_key = harness.http_request(
            f"{services.url()}/storage/v1/object/media/x.txt", "POST", "x"
        )
        observed = {
            "storage": {"status": storage.status, "body": storage.json()},
            "broadcast": {"status": broadcast.status, "body": broadcast.json()},
            "frame": [frame[0], json.loads(frame[1]) if frame[0] == "text" else frame[1]],
            "frame_raw": frame[1],
            "without_key": without_key.status,
        }

    expected = {
        "storage": {
            "status": 200,
            "body": {
                "upload": {"status": 200, "body": {"Key": "media/notes/hola.txt"}},
                "list": {"status": 200, "body": [{"name": "hola.txt"}]},
                "download": {"status": 200, "body": "hola storage"},
                "remove": 200,
                "after_remove": 404,
                "blocked": "TypeError",
            },
        },
        "broadcast": {"status": 200, "body": {"status": 202}},
        "frame": ["text", {"topic": "room-1", "event": "greet", "payload": {"text": "hola"}}],
        "frame_raw": '{"topic":"room-1","event":"greet","payload":{"text":"hola"}}',
        "without_key": 401,
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} storage_realtime: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
