#!/usr/bin/env python3
import json
import sys

TOOLS = ["alpha_echo", "beta_time", "gamma_echo", "delta_inspect", "epsilon_check"]
COMMANDS = ["alpha:status", "beta:sync", "gamma:status", "delta:ping", "epsilon:check"]
ENTRIES = ["npm-alpha", "git-beta", "local-gamma", "loose-delta", "loose-epsilon"]

for metric in ('latency', 'memory', 'traffic', 'queue'):
    for operation in ('min', 'max', 'mean', 'median', 'range'):
        name = f'{metric}_{operation}'
        ENTRIES.append(name)
        TOOLS.append(name)
        COMMANDS.append(name + ':report')

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    request = json.loads(line)
    method = request.get("method", "get_state")
    result = {
        "ok": True,
        "deterministic": True,
        "method": method,
        "text": "fixture:" + str(method),
    }
    if method == "get_state":
        result["tools"] = TOOLS
        result["commands"] = COMMANDS
        result["entries"] = ENTRIES
    reply = {
        "jsonrpc": "2.0",
        "id": request.get("id"),
        "result": result,
    }
    sys.stdout.write(json.dumps(reply, sort_keys=True) + "\n")
    sys.stdout.flush()
