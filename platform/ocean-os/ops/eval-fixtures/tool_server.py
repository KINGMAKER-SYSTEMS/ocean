"""A tool server for the cases of ocean_eval.py.

`tool_server.py apple*8 cherry` offers the tools apple_1 to apple_8 and cherry. None of
them needs an argument, and each answers "<name> ran". The tool `picture` answers with a
picture of noise, which no program can make smaller than its 100 KB.
"""

import base64
import json
import os
import struct
import sys
import zlib


def names_of(words):
    for word in words:
        name, _, count = word.partition("*")
        yield from (f"{name}_{n}" for n in range(1, int(count) + 1)) if count else [name]


def png(side=160):
    def part(name, data):
        return struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))

    rows = b"".join(b"\0" + os.urandom(3 * side) for _ in range(side))
    size = struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", size) + part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b"")


def answer(method, params):
    if method == "initialize":
        return {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "eval", "version": "1"}}
    if method == "tools/list":
        return {"tools": [{"name": name, "description": name, "inputSchema": {"type": "object"}}
                          for name in names_of(sys.argv[1:])]}
    if method == "tools/call" and params["name"] == "picture":
        return {"content": [{"type": "image", "mimeType": "image/png", "data": base64.b64encode(png()).decode()}]}
    if method == "tools/call":
        return {"content": [{"type": "text", "text": f"{params['name']} ran"}]}
    return {}


for line in sys.stdin:
    asked = json.loads(line)
    if "id" in asked:
        result = answer(asked["method"], asked.get("params", {}))
        print(json.dumps({"jsonrpc": "2.0", "id": asked["id"], "result": result}), flush=True)
