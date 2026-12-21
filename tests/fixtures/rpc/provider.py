#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

home = Path(os.environ["HOME"])
state = home / ".pi-fixture"
state.mkdir(parents=True, exist_ok=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    request = json.loads(line)
    with (state / "rpc.jsonl").open("a") as log:
        log.write(json.dumps(request, sort_keys=True) + "\n")
    method = request.get("method", "complete")
    reply = {
        "jsonrpc": "2.0",
        "id": request.get("id"),
        "result": {
            "ok": True,
            "deterministic": True,
            "method": method,
            "text": "fixture:" + str(method),
        },
    }
    sys.stdout.write(json.dumps(reply, sort_keys=True) + "\n")
    sys.stdout.flush()
