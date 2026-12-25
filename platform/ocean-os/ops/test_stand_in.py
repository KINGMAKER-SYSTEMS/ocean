"""The four protocols of the stand-in model, and how its scripts compare things."""

import http.client
import json
import unittest

import stand_in

CALL = {"name": "read", "arguments": {"path": "a.txt"}}
ARGUMENTS = json.dumps(CALL["arguments"])


def conversation(protocol):
    """One chat as each protocol writes it: a question, a call, its result and a note."""
    if protocol == "chat":
        return {"model": "m", "tools": [{"type": "function", "function": {"name": "read"}}], "messages": [
            {"role": "system", "content": "Rules."},
            {"role": "user", "content": [{"type": "text", "text": "Read it."}, {"type": "image_url"}]},
            {"role": "assistant", "content": "I look.", "tool_calls": [
                {"id": "1", "function": {"name": "read", "arguments": ARGUMENTS}}]},
            {"role": "tool", "tool_call_id": "1", "content": "inside"},
            {"role": "user", "content": "A note."},
        ]}
    if protocol == "claude":
        return {"model": "m", "tools": [{"name": "read"}], "system": [{"type": "text", "text": "Rules."}], "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Read it."}]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "I look."},
                {"type": "tool_use", "id": "1", "name": "read", "input": CALL["arguments"]}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "1", "content": [{"type": "text", "text": "inside"}]},
                {"type": "text", "text": "A note."}]},
        ]}
    if protocol == "gemini":
        return {
            "model": "m", "tools": [{"functionDeclarations": [{"name": "read"}]}],
            "systemInstruction": {"parts": [{"text": "Rules."}]}, "contents": [
                {"role": "user", "parts": [{"text": "Read it."}]},
                {"role": "model", "parts": [
                    {"text": "I look."}, {"functionCall": {"name": "read", "args": CALL["arguments"]}}]},
                {"role": "user", "parts": [
                    {"functionResponse": {"name": "read", "response": {"output": "inside"}}}]},
                {"role": "user", "parts": [{"text": "A note."}]},
            ],
        }
    return {"model": "m", "tools": [{"type": "function", "name": "read"}], "input": [
        {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "Rules."}]},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Read it."}]},
        {"type": "reasoning", "encrypted_content": "x"},
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "I look."}]},
        {"type": "function_call", "call_id": "1", "name": "read", "arguments": ARGUMENTS},
        {"type": "function_call_output", "call_id": "1", "output": "inside"},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "A note."}]},
    ]}


def view(protocol, body, starts):
    return stand_in.view(stand_in.Request(protocol, "glm", "glm", body, 9, None), starts)


class StandInTest(unittest.TestCase):
    def test_a_chat_reads_the_same_in_each_protocol(self):
        for protocol in stand_in.PATHS:
            with self.subTest(protocol):
                seen = view(protocol, conversation(protocol), {})
                self.assertEqual((seen["system"], seen["tools"], seen["new"]), ("Rules.", ["read"], "inside\nA note."))
                self.assertEqual(seen["body"], conversation(protocol))
                self.assertEqual(seen["messages"], [
                    {"role": "user", "text": "Read it.", "calls": []},
                    {"role": "assistant", "text": "I look.", "calls": [CALL]},
                    {"role": "tool", "text": "inside", "calls": []},
                    {"role": "user", "text": "A note.", "calls": []},
                ])

    def test_a_changed_start_is_named(self):
        for protocol, history in (("chat", "messages"), ("claude", "messages"), ("gemini", "contents"), ("codex", "input")):
            with self.subTest(protocol):
                starts = {}
                self.assertEqual(view(protocol, conversation(protocol), starts)["start"], "nothing before it")
                longer = conversation(protocol)
                longer[history].append(longer[history][1])
                self.assertEqual(view(protocol, longer, starts)["start"], "unchanged")
                # One message less than the request before it.
                self.assertRegex(view(protocol, conversation(protocol), starts)["start"], rf"^{history}\.\d+ changed$")
                other = {**conversation(protocol), "tools": []}
                self.assertEqual(view(protocol, other, starts)["start"], "tools changed")

    def test_the_marks_of_claudes_cache_are_no_change(self):
        starts, marked = {}, conversation("claude")
        marked["messages"][-1]["content"][-1]["cache_control"] = {"type": "ephemeral"}
        view("claude", marked, starts)
        self.assertEqual(view("claude", conversation("claude"), starts)["start"], "unchanged")

    def test_a_mismatch_names_the_place_and_what_is_there(self):
        data = {"tools": ["bash", "read"], "bytes": 90, "messages": [{"role": "user"}, {"role": "tool", "text": "exit 0"}]}
        for expect in (
            {"tools": {"has": "bash", "lacks": ["write", "edit"]}, "bytes": {"min": 90, "max": 90}},
            {"messages.-1.text": {"has": ["exit", "0"]}, "messages.0": {"role": "user"}, "messages.-2.role": "user"},
            {"messages.2": None, "messages.-3": None},
        ):
            self.assertIsNone(stand_in.mismatch(data, expect))
        for expect, message in (
            ({"tools": {"has": ["bash", "write"]}}, 'tools is ["bash", "read"], which fails has "write"'),
            ({"messages.-1.text": {"lacks": "exit"}}, 'messages.-1.text is "exit 0", which fails lacks "exit"'),
            ({"bytes": {"max": 89}}, "bytes is 90, which fails max 89"),
            ({"messages.1.role": "user"}, 'messages.1.role is "tool", not "user"'),
            ({"wrong.name": {"lacks": "x"}}, 'wrong.name is null, which fails lacks "x"'),
        ):
            self.assertEqual(stand_in.mismatch(data, expect), message)

    def ask(self, reply, path="/anthropic/v1/messages", headers=None):
        """What the stand-in sends for `reply`, and the request that it took."""
        taken = []

        def receive(request):
            taken.append(request)
            request.reply.put(reply)

        with stand_in.StandIn(["anthropic", "anthropic#2", "google"], receive) as model:
            connection = http.client.HTTPConnection(model.address.removeprefix("http://"), timeout=10)
            connection.request("POST", path, json.dumps({"model": "m"}), headers or {})
            response = connection.getresponse()
            result = response.status, dict(response.getheaders()), response.read().decode()
            connection.close()
        return result, taken

    def test_a_request_shows_its_provider_and_its_login(self):
        for path, headers, provider, login in (
            ("/anthropic/v1/messages", {"x-api-key": stand_in.secret("anthropic#2")}, "anthropic", "anthropic#2"),
            ("/glm/chat/completions", {"Authorization": "Bearer unknown"}, "glm", None),
            (f"/google/v1beta/models/gemini-9:streamGenerateContent?alt=sse&key={stand_in.secret('google')}", {},
             "google", "google"),
        ):
            with self.subTest(path):
                [request] = self.ask({"text": "x"}, path, headers)[1]
                self.assertEqual((request.provider, request.login), (provider, login))
        self.assertEqual(request.body["model"], "gemini-9")
        for path in ("/anthropic/v1/models", "/elsewhere/v1/messages"):
            (status, _, _), taken = self.ask({"text": "x"}, path)
            self.assertEqual((status, taken), (404, []))

    def test_a_refusal_an_error_and_a_cut(self):
        (status, headers, body), _ = self.ask({"status": 429, "headers": {"Retry-After": "7"}, "body": {"error": 1}})
        self.assertEqual((status, headers["Retry-After"], json.loads(body)), (429, "7", {"error": 1}))
        for end, last in ((None, "message_stop"), ("cut", "content_block_stop"), ({"type": "busy"}, "error")):
            reply = {"text": "half", **({"end": end} if end else {})}
            frames = [json.loads(line[6:]) for line in self.ask(reply)[0][2].splitlines() if line]
            self.assertEqual(frames[-1]["type"], last)
        self.assertEqual(frames[-1]["error"], {"type": "busy"})

    def test_what_ocean_should_never_have_to_read(self):
        reply = {"frames": [{"type": "ping"}, "not JSON"], "calls": [{"name": "read", "arguments": '{"path": "a.'}]}
        lines = [line[6:] for line in self.ask(reply)[0][2].splitlines() if line]
        self.assertEqual(lines[:2], ['{"type": "ping"}', "not JSON"])
        [delta] = [frame["delta"] for frame in map(json.loads, lines[2:]) if frame["type"] == "content_block_delta"]
        self.assertEqual(delta["partial_json"], '{"path": "a.')

    def test_what_no_provider_says(self):
        for reply in ("x", {}, {"calls": [CALL], "delay": 1}, {"end": "hold"}, {"end": {"code": 503}}, {"status": 500}):
            self.assertTrue(stand_in.can_say(reply), reply)
        for reply in ({"status": 500, "text": "x"}, {"end": "never"}, {"words": "x"}, {"calls": [{"name": "read"}]}):
            self.assertFalse(stand_in.can_say(reply), reply)


if __name__ == "__main__":
    unittest.main()
