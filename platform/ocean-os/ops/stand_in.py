"""A model that plays a written conversation, for the cases of ocean_eval.py.

It answers on loopback in the four protocols that Ocean speaks. A request becomes one
`view` and a reply is written one way, whatever the protocol.
"""

import contextlib
import http.server
import itertools
import json
import queue
import re
import select
import socket
import threading
import time


# Provider -> the setting that says where it is. Ocean asks it at /<provider>.
ADDRESSES = {
    "openai-compatible": "OCEAN_OPENAI_BASE_URL",
    "glm": "OCEAN_GLM_BASE_URL",
    "minimax": "OCEAN_MINIMAX_BASE_URL",
    "xai": "OCEAN_XAI_BASE_URL",
    "deepseek": "OCEAN_DEEPSEEK_BASE_URL",
    "anthropic": "OCEAN_ANTHROPIC_BASE_URL",
    "kimi-coding": "OCEAN_KIMI_CODING_BASE_URL",
    "google": "OCEAN_GOOGLE_BASE_URL",
    "openai-codex": "OCEAN_CODEX_BASE_URL",
}
PATHS = {
    "chat": re.compile(r"/([a-z-]+)/chat/completions"),
    "claude": re.compile(r"/([a-z-]+)/v1/messages"),
    "gemini": re.compile(r"/([a-z-]+)/v1beta/models/([^:]+):streamGenerateContent"),
    "codex": re.compile(r"/([a-z-]+)/responses"),
}
CHECKS = {
    "has": lambda value, wanted: wanted in value,
    "lacks": lambda value, wanted: wanted not in value,
    "max": lambda value, wanted: value <= wanted,
    "min": lambda value, wanted: value >= wanted,
}


def secret(login):
    """What a request of `login`, such as `glm` or `glm#2`, carries as its key."""
    return "login-of-" + login.replace("#", "-")


def look_up(data, path):
    """The value at a dotted path; None when there is none. A list takes an index."""
    for part in path.split("."):
        if isinstance(data, dict):
            data = data.get(part)
        elif isinstance(data, list) and re.fullmatch(r"-?\d+", part):
            data = data[int(part)] if -len(data) <= int(part) < len(data) else None
        else:
            return None
    return data


def shown(value):
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= 600 else f"{text[:300]} ... {text[-300:]}"


def mismatch(data, expect):
    """What `data` has other than `expect` says, or None."""
    for path, wanted in expect.items():
        value = look_up(data, path)
        if not (isinstance(wanted, dict) and wanted and set(wanted) <= set(CHECKS)):
            if value != wanted:
                return f"{path} is {shown(value)}, not {shown(wanted)}"
            continue
        for check, values in wanted.items():
            for one in values if isinstance(values, list) else [values]:
                if value is None or not CHECKS[check](value, one):
                    return f"{path} is {shown(value)}, which fails {check} {shown(one)}"
    return None


def text_of(content):
    """The words of a message's content, which is a string or a list of parts."""
    if isinstance(content, str):
        return content
    return "\n".join(part["text"] for part in content or [] if isinstance(part.get("text"), str))


def chat_messages(body):
    for message in body["messages"]:
        yield message["role"], text_of(message.get("content")), [
            (call["function"]["name"], json.loads(call["function"]["arguments"]))
            for call in message.get("tool_calls") or []
        ]


def claude_messages(body):
    yield "system", text_of(body.get("system")), []
    for message in body["messages"]:
        for part in message["content"]:
            if part["type"] == "tool_result":
                yield "tool", text_of(part.get("content")), []
        text = text_of(message["content"])
        calls = [(part["name"], part["input"]) for part in message["content"] if part["type"] == "tool_use"]
        if text or calls:
            yield message["role"], text, calls


def gemini_messages(body):
    yield "system", text_of(body.get("systemInstruction", {}).get("parts")), []
    for message in body["contents"]:
        results = [part["functionResponse"] for part in message["parts"] if "functionResponse" in part]
        for result in results:
            yield "tool", result["response"]["output"], []
        calls = [part["functionCall"] for part in message["parts"] if "functionCall" in part]
        text = text_of(message["parts"])
        if text or calls:
            role = "assistant" if message["role"] == "model" else message["role"]
            yield role, text, [(call["name"], call["args"]) for call in calls]


def codex_messages(body):
    for item in body["input"]:
        if item["type"] == "message":
            yield item["role"], text_of(item["content"]), []
        elif item["type"] == "function_call":
            yield "assistant", "", [(item["name"], json.loads(item["arguments"]))]
        elif item["type"] == "function_call_output":
            yield "tool", text_of(item["output"]), []


# Protocol -> how to read its messages, and the parts of a request that a provider's
# cache reads, in its order.
READERS = {
    "chat": (chat_messages, ("tools", "messages")),
    "claude": (claude_messages, ("tools", "system", "messages")),
    "gemini": (gemini_messages, ("tools", "systemInstruction", "contents")),
    "codex": (codex_messages, ("tools", "input")),
}


def tool_names(protocol, body):
    tools = body.get("tools") or []
    if protocol == "gemini":
        tools = [one for group in tools for one in group["functionDeclarations"]]
    return [tool["function"]["name"] if protocol == "chat" else tool["name"] for tool in tools]


def start_of(protocol, body):
    """The parts of a request in the order in which a provider's cache reads them."""
    def drop_marks(value):
        if isinstance(value, dict):
            return {key: drop_marks(one) for key, one in value.items() if key != "cache_control"}
        return [drop_marks(one) for one in value] if isinstance(value, list) else value

    *whole, messages = READERS[protocol][1]
    parts = [(name, drop_marks(body.get(name))) for name in whole]
    parts += [(f"{messages}.{n}", drop_marks(one)) for n, one in enumerate(body[messages])]
    return [(name, json.dumps(part)) for name, part in parts]


def changed_start(now, before):
    """How the request `now` starts against the one `before` it, which a cache may hold."""
    if before is None:
        return "nothing before it"
    for n, (name, part) in enumerate(before):
        if now[n:n + 1] != [(name, part)]:
            return f"{name} changed"
    return "unchanged"


def view(request, starts):
    """What a request says, the same for each protocol.

    `system` is what stands before the chat, `messages` the chat, `new` the text that
    came after the model's last answer, `text` all of it and `body` the request as it was
    sent. `starts` remembers the last request of each provider.
    """
    protocol, body, provider = request.protocol, request.body, request.provider
    system, messages = [], []
    for role, text, calls in READERS[protocol][0](body):
        role = "system" if role == "developer" else role
        calls = [{"name": name, "arguments": arguments} for name, arguments in calls]
        if role == "system" and not messages:
            system.append(text)
        elif role == "assistant" and messages and messages[-1]["role"] == role:
            messages[-1]["text"] += text
            messages[-1]["calls"] += calls
        else:
            messages.append({"role": role, "text": text, "calls": calls})
    answered = max((n for n, one in enumerate(messages, 1) if one["role"] == "assistant"), default=0)
    system = "\n".join(system)
    said = [one["text"] + "".join(json.dumps(call) for call in one["calls"]) for one in messages]
    before, starts[provider] = starts.get(provider), start_of(protocol, body)
    return {
        "provider": provider,
        "login": request.login,
        "model": body["model"],
        "bytes": request.size,
        "start": changed_start(starts[provider], before),
        "tools": tool_names(protocol, body),
        "system": system,
        "messages": messages,
        "new": "\n".join(one["text"] for one in messages[answered:]),
        "text": "\n".join([system, *said]),
        "body": body,
    }


def chat_frames(model, text, calls, used):
    def chunk(delta, reason=None):
        return {"model": model, "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}

    begin = [chunk({"content": text})] if text else []
    begin += [chunk({"tool_calls": [{
        "index": n, "id": key, "type": "function",
        "function": {"name": name, "arguments": arguments},
    }]}) for n, (key, name, arguments) in enumerate(calls)]
    done = chunk({}, "tool_calls" if calls else "stop")
    done["usage"] = {"prompt_tokens": used[0], "completion_tokens": used[1], "total_tokens": sum(used)}
    return begin, [done, "[DONE]"]


def claude_frames(model, text, calls, used):
    begin = [{"type": "message_start", "message": {
        "role": "assistant", "model": model, "usage": {"input_tokens": used[0], "output_tokens": 0},
    }}]
    blocks = [({"type": "text", "text": ""}, {"type": "text_delta", "text": text})] if text else []
    blocks += [({"type": "tool_use", "id": key, "name": name, "input": {}},
                {"type": "input_json_delta", "partial_json": arguments}) for key, name, arguments in calls]
    for index, (block, delta) in enumerate(blocks):
        begin += [
            {"type": "content_block_start", "index": index, "content_block": block},
            {"type": "content_block_delta", "index": index, "delta": delta},
            {"type": "content_block_stop", "index": index},
        ]
    reason = "tool_use" if calls else "end_turn"
    return begin, [
        {"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": used[1]}},
        {"type": "message_stop"},
    ]


def gemini_frames(model, text, calls, used):
    parts = [{"text": text}] if text else []
    parts += [{"functionCall": {"id": key, "name": name, "args": json.loads(arguments)}}
              for key, name, arguments in calls]
    begin = [{"modelVersion": model, "candidates": [{"content": {"role": "model", "parts": parts}}]}]
    return begin if parts else [], [{
        "candidates": [{"content": {"role": "model", "parts": []}, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": used[0], "candidatesTokenCount": used[1], "totalTokenCount": sum(used),
        },
    }]


def codex_frames(_model, text, calls, used):
    begin = [{"type": "response.output_text.delta", "delta": text}] if text else []
    begin += [{"type": "response.output_item.done", "item": {
        "type": "function_call", "id": f"fc_{key}", "call_id": key, "name": name, "arguments": arguments,
    }} for key, name, arguments in calls]
    return begin, [{"type": "response.completed", "response": {"usage": {
        "input_tokens": used[0], "output_tokens": used[1], "total_tokens": sum(used),
    }}}]


FRAMES = {"chat": chat_frames, "claude": claude_frames, "gemini": gemini_frames, "codex": codex_frames}


def error_frame(protocol, error):
    if protocol == "codex":
        return {"type": "response.failed", "response": {"error": error}}
    return {"error": error, **({"type": "error"} if protocol == "claude" else {})}


ANSWER = {"text", "calls", "end", "delay", "frames"}
REFUSAL = {"status", "headers", "body", "delay"}


def can_say(reply):
    """Whether `reply` is a text, an answer or a refusal.

    An answer ends as it should, or with `end`: "cut", "hold" (it never ends) or the
    error that the provider sends inside its stream. `frames` go out before the rest, as
    they are written.
    """
    if isinstance(reply, str):
        return True
    if "status" in reply:
        return set(reply) <= REFUSAL
    calls = [set(call) == {"name", "arguments"} for call in reply.get("calls", [])]
    end = reply.get("end", {})
    return set(reply) <= ANSWER and all(calls) and (isinstance(end, dict) or end in ("cut", "hold"))


def written(value):
    """`value` as JSON. A text is sent as it is, so that it can be broken JSON."""
    return value if isinstance(value, str) else json.dumps(value)


def stream(protocol, model, reply, number, size):
    """The body of a streamed `reply`. `number` keeps the ids of its calls apart."""
    calls = [(f"call_{number}_{n}", call["name"], written(call["arguments"]))
             for n, call in enumerate(reply.get("calls", []))]
    text = reply.get("text", "")
    # Four bytes to a token, close enough for whoever reads the usage.
    used = size // 4, (len(text) + sum(len(call[2]) for call in calls)) // 4 + 1
    begin, done = FRAMES[protocol](model, text, calls, used)
    frames = reply.get("frames", []) + begin
    end = reply.get("end")
    if end is None:
        frames += done
    elif isinstance(end, dict):
        frames.append(error_frame(protocol, end))
    return "".join(f"data: {written(frame)}\n\n" for frame in frames).encode()


class Request:
    """One request of the daemon. It waits until the script gives it a `reply`."""

    def __init__(self, protocol, provider, login, body, size, connection):
        self.protocol, self.provider, self.login = protocol, provider, login
        self.body, self.size, self.connection = body, size, connection
        self.reply = queue.SimpleQueue()

    def gone(self):
        """Whether the daemon hung up and wants no answer any more."""
        try:
            readable = select.select([self.connection], [], [], 0)[0]
            return bool(readable) and not self.connection.recv(1, socket.MSG_PEEK)
        except (OSError, ValueError):
            return True


class StandIn:
    """The provider. It hands every `Request` to `receive`, from many threads."""

    def __init__(self, logins, receive):
        names = {secret(login): login for login in logins}
        numbers = itertools.count()

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                size = int(self.headers.get("Content-Length", 0))
                body = self.rfile.read(size)
                path, _, query = self.path.partition("?")
                for protocol, pattern in PATHS.items():
                    asked = pattern.fullmatch(path)
                    if asked and asked[1] in ADDRESSES:
                        break
                else:
                    self.send_error(404)
                    return
                body = json.loads(body)
                if protocol == "gemini":
                    body["model"] = asked[2]
                in_query = re.search(r"\bkey=([^&]*)", query)
                key = in_query[1] if in_query else self.headers.get("x-api-key") or (
                    self.headers.get("Authorization", "").removeprefix("Bearer "))
                request = Request(protocol, asked[1], names.get(key), body, size, self.connection)
                receive(request)
                with contextlib.suppress(OSError):
                    self.answer(request, request.reply.get())

            def answer(self, request, reply):
                time.sleep(reply.get("delay", 0))
                self.send_response(reply.get("status", 200))
                for name, value in reply.get("headers", {}).items():
                    self.send_header(name, value)
                if "status" in reply:
                    kind, body = "application/json", json.dumps(reply.get("body", {})).encode()
                else:
                    kind = "text/event-stream"
                    model = request.body["model"]
                    body = stream(request.protocol, model, reply, next(numbers), request.size)
                self.send_header("Content-Type", kind)
                self.end_headers()
                self.wfile.write(body)
                if reply.get("end") == "hold":
                    self.connection.recv(1)

            def log_message(self, *_args):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.address = f"http://127.0.0.1:{self.server.server_port}"

    def __enter__(self):
        threading.Thread(target=self.server.serve_forever, args=(0.05,), daemon=True).start()
        return self

    def __exit__(self, *_error):
        self.server.shutdown()
        self.server.server_close()
