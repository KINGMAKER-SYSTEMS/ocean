#!/usr/bin/env python3
"""Real stdio JSON-RPC smoke test for the plugin executable, as the daemon speaks it."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).parent
with tempfile.TemporaryDirectory(prefix="odc-") as state:
    # Point at a socket that does not exist: the real pilot is never touched.
    env = dict(os.environ, DESKTOP_PILOT_SOCKET=os.path.join(state, "pilot.sock"))
    process = subprocess.Popen(
        [str(root / "ocean-desktop-control.py")],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    assert process.stdin is not None and process.stdout is not None

    def call(request):
        process.stdin.write(json.dumps(request) + "\n")
        process.stdin.flush()
        return json.loads(process.stdout.readline())

    response = call({"jsonrpc": "2.0", "id": 1, "method": "list_tools"})
    names = [tool["name"] for tool in response["result"]["tools"]]
    assert response["id"] == 1
    assert names == [
        "desktop_status",
        "desktop_tasks",
        "desktop_history",
        "desktop_wait",
        "desktop_task",
        "desktop_redirect",
        "desktop_stop",
    ], names

    response = call({"jsonrpc": "2.0", "id": 2, "method": "nope"})
    assert response["error"]["code"] == -32601

    response = call({"jsonrpc": "2.0", "id": 3, "method": "invoke_tool", "params": {"name": "desktop_status", "args": {}}})
    assert response["id"] == 3 and "not running" in response["result"], response

    response = call({"jsonrpc": "2.0", "id": 4, "method": "invoke_tool", "params": {"name": "desktop_task", "args": {"goal": ""}}})
    assert response["error"]["code"] == -32602, response

    process.stdin.close()
    assert process.wait(timeout=5) == 0
    process.stdout.close()
    process.stderr.close()

print("ocean-desktop-control wire: PASS")
