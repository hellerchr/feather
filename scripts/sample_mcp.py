"""Small, dependency-free stdio MCP fixture shared by smoke tests and benchmarks."""

import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {
            "protocolVersion": request["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "sample", "version": "1"},
        }
    elif method == "tools/list":
        result = {"tools": [{"name": "values", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        assert request["params"]["name"] == "values"
        result = {"content": [], "structuredContent": {"items": [20, 22]}}
    else:
        raise ValueError(method)
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
