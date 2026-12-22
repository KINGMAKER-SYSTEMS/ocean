import json
import os
import re
import statistics
import sys
import threading
import time
import unittest

from pilot.tests.helpers import (Harness, elements, find, frontmost, goal_text, has_image, is_merge,
                                 last_user_text, reply, chunks)

UNIT = {"KB": 1, "MB": 1000, "GB": 1000000}


def _largest(body, n=3):
    rows = []
    for e in elements(body):
        if e["role"] == "row":
            m = re.match(r"(\S+)\s+([\d.]+) (KB|MB|GB)", e["label"])
            if m:
                rows.append((float(m.group(2)) * UNIT[m.group(3)], m.group(1)))
    rows.sort(reverse=True)
    return [r[1] for r in rows[:n]]


def files_to_editor_rule(body, idx, srv):
    st = srv.state
    app = frontmost(body)
    if app == "Files":
        st.setdefault("names", _largest(body))
        return reply({"say": "Found them; opening the editor.", "plan": ["read sizes", "write note"],
                      "actions": [{"do": "activate", "app": "Editor"}]})
    if app == "Editor":
        names = st["names"]
        ta = [e for e in elements(body) if e["role"] == "textarea"][0]
        if all(n in ta["value"] for n in names):
            return reply({"actions": [{"do": "done", "summary": "Wrote " + ", ".join(names)}]})
        return reply({"actions": [{"do": "type", "target": ta["idx"], "text": "\n".join(names)}]})
    return reply({"actions": [{"do": "ask", "question": "where am I?"}]})


class LoopTests(unittest.TestCase):
    def setUp(self):
        self.h = None

    def tearDown(self):
        if self.h:
            self.h.close()

    def test_multi_step_cross_window_goal(self):
        self.h = h = Harness(files_to_editor_rule)
        r = h.pilot.say("find the three largest files in this folder and put their names in a note")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertEqual(w["front"], "Editor")
        self.assertEqual(w["editor_text"].split("\n"), ["video.mov", "archive.zip", "photo.jpg"])
        self.assertIsNotNone(done["first_action_ms"])
        steps = [e for e in h.events if e["event"] == "step"]
        self.assertGreaterEqual(len(steps), 2)
        for s in steps:
            self.assertEqual(set(s["ms"]), {"observe", "plan", "ground", "act", "settle", "total"})
            self.assertEqual(s["task_id"], r["task_id"])
        self.assertTrue(any(e["event"] == "plan" for e in h.events))
        # overlay was driven
        ov = [o["method"] for o in h.fake("_fake.overlay")["overlay"]]
        self.assertIn("overlay.status", ov)
        self.assertNotIn("overlay.highlight", ov)
        # every event carries ts; task events carry task_id
        for e in h.events:
            self.assertIn("ts", e)
        # prompt prefix is byte-stable across steps of the task
        reqs = [q["body"]["messages"][:2] for q in h.model.requests]
        self.assertTrue(all(json.dumps(m) == json.dumps(reqs[0]) for m in reqs))
        print("\n[timing] cross-window task: first_action_ms=%s total_ms=%s ack_ms=%s overhead/cycle(median)=%sms"
              % (done["first_action_ms"], done["ms"], done.get("ack_ms"), done.get("overhead_ms_per_cycle")))

    def test_first_action_runs_before_stream_finishes(self):
        def rule(body, idx, srv):
            if frontmost(body) == "Files" and srv.state.get("n", 0) == 0:
                srv.state["n"] = 1
                head = '{"actions":[{"do":"press","target":%d}' % find(body, "Sort by Size")
                # the second action arrives 1.2 s later, then a long tail
                return chunks(head, 8) + [(',{"do":"wait","ms":10}]}', 1.2)] + \
                    [(" trailing explanation", 0.3)] * 4
            return reply({"actions": [{"do": "done", "summary": "sorted"}]})
        self.h = h = Harness(rule)
        t0 = time.time()
        r = h.pilot.say("sort by size")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        log = [x for x in h.input_log() if x["status"] == "ok"]
        first_req = h.model.requests[0]
        self.assertEqual(log[0]["method"], "ax_press")
        # the press happened well before the second action was even sent
        self.assertLess(log[0]["t"] - first_req["t"], 0.8)
        # and the stream was cut as soon as the top-level object closed
        self.assertLess(time.time() - t0, 2.5 + 0.5)
        self.assertEqual(h.world()["sort"], "size")

    def test_user_input_mid_plan_drops_stale_action(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return {"delay": 0.5, "chunks": reply({"actions": [{"do": "press", "target": find(body, "Sort by Size")}]})}
            if h.world()["sort"] != "size":
                return reply({"actions": [{"do": "press", "target": find(body, "Sort by Size")}]})
            return reply({"actions": [{"do": "done", "summary": "ok"}]})
        self.h = h = Harness(rule)
        r = h.pilot.say("sort by size")
        time.sleep(0.15)
        h.fake("_fake.user_input", {"kind": "mouse"})
        t_user = time.time()
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        ok = [x for x in h.input_log() if x["status"] == "ok"]
        # nothing was posted under the old epoch: the first input comes after the quiet period
        self.assertGreater(ok[0]["t"], t_user + h.cfg.resume_after_idle_ms / 1000.0 - 0.05)
        self.assertTrue(any(e["event"] == "interrupted" and e["by"] == "user_input" for e in h.events))
        self.assertTrue(any(e["event"] == "state" and e["state"] == "paused" for e in h.events))
        self.assertEqual(len(ok), 1)

    def test_user_active_error_pauses_and_replans(self):
        calls = {"n": 0}

        def rule(body, idx, srv):
            if h.world()["sort"] == "size":
                return reply({"actions": [{"do": "done", "summary": "ok"}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Sort by Size")}]})
        self.h = h = Harness(rule)
        h.fake("_fake.fail_next", {"method": "ax_press", "code": "user_active"})
        r = h.pilot.say("sort by size")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        self.assertTrue(any(e["event"] == "state" and e["state"] == "paused" for e in h.events))

    def test_stop_latch_blocks_all_input_until_resume(self):
        def rule(body, idx, srv):
            return {"delay": 0.3, "chunks": reply({"actions": [{"do": "press", "target": find(body, "Sort by Name")}]})}
        self.h = h = Harness(rule)
        r = h.pilot.say("keep pressing sort by name")
        time.sleep(0.1)
        res = h.pilot.stop()
        t_stop = time.time()
        self.assertEqual(res, {"state": "stopped", "already": False})
        self.assertEqual(h.pilot.stop(), {"state": "stopped", "already": True})
        time.sleep(1.0)
        after = [x for x in h.input_log() if x["t"] >= t_stop]
        self.assertEqual(after, [])
        self.assertEqual(h.pilot.status()["state"], "stopped")
        self.assertEqual(h.pilot.status()["stopped_by"], "api")
        # no utterance clears the latch: agent, text or voice
        from pilot.loop import PilotError
        for src in ("agent", "text", "voice"):
            with self.assertRaises(PilotError) as cm:
                h.pilot.say("continue", src)
            self.assertEqual(cm.exception.code, "stopped")
        time.sleep(0.3)
        self.assertEqual([x for x in h.input_log() if x["t"] >= t_stop], [])
        self.assertTrue(h.world()["stopped"])  # the helper latch was set too
        h.pilot.resume()
        self.assertFalse(h.world()["stopped"])
        h.wait_event(lambda e: e["event"] == "step" and e.get("ok"), timeout=5)
        h.pilot.stop()

    def test_helper_hotkey_stop_is_honoured(self):
        def rule(body, idx, srv):
            return {"delay": 0.3, "chunks": reply({"actions": [{"do": "press", "target": find(body, "Sort by Name")}]})}
        self.h = h = Harness(rule)
        h.pilot.say("press sort by name forever")
        time.sleep(0.1)
        h.fake("_fake.emit", {"event": "stopped", "source": "hotkey"})
        t = time.time()
        time.sleep(0.8)
        self.assertEqual([x for x in h.input_log() if x["t"] >= t], [])
        self.assertEqual(h.pilot.status()["stopped_by"], "hotkey")

    def test_spoken_correction_mid_task(self):
        def rule(body, idx, srv):
            if is_merge(body):
                return reply({"mode": "merge", "goal": "sort the files by name"})
            g = goal_text(body)
            if "by name" in g:
                if h.world()["sort"] == "name":
                    return reply({"actions": [{"do": "done", "summary": "sorted by name"}]})
                return reply({"actions": [{"do": "press", "target": find(body, "Sort by Name")}]})
            # the original goal: slow to think, then would press Sort by Size
            return {"delay": 0.6, "chunks": reply({"actions": [{"do": "press", "target": find(body, "Sort by Size")}]})}
        self.h = h = Harness(rule)
        r = h.pilot.say("sort the files by size")
        time.sleep(0.2)
        r2 = h.pilot.say("actually, sort by name instead", "voice")
        self.assertEqual(r2["task_id"], r["task_id"])
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["sort"], "name")
        pressed = [x for x in h.input_log() if x["method"] == "ax_press"]
        self.assertEqual(len(pressed), 1)  # Sort by Size was never pressed
        intr = [e for e in h.events if e["event"] == "interrupted"]
        self.assertEqual(intr[0]["by"], "voice")
        self.assertEqual(intr[0]["ms"], 0.0)

    def test_correction_while_acting_abandons_batch(self):
        def rule(body, idx, srv):
            if is_merge(body):
                return reply({"mode": "replace", "goal": "do nothing"})
            if "do nothing" in goal_text(body):
                return reply({"actions": [{"do": "done", "summary": "ok"}]})
            ta = find(body, "Sort by Size")
            return reply({"actions": [{"do": "press", "target": ta}, {"do": "key", "combo": "down"},
                                      {"do": "key", "combo": "down"}]})
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"input_delay_ms": 250})
        r = h.pilot.say("sort by size and go down twice")
        h.wait_event(lambda e: e["event"] == "state" and e["state"] == "acting")
        time.sleep(0.05)
        t = time.time()
        h.pilot.say("stop doing that, do nothing", "voice")
        h.wait_event(lambda e: e["event"] == "task_done" and e["task_id"] != r["task_id"], timeout=10)
        # at most the one request already in flight reached the helper after the correction
        after = [x for x in h.input_log() if x["t"] >= t]
        self.assertLessEqual(len(after), 0)
        keys = [x for x in h.input_log() if x["method"] == "key"]
        self.assertLessEqual(len(keys), 1)

    def test_high_risk_deny_and_timeout_do_nothing(self):
        def rule(body, idx, srv):
            if frontmost(body) == "Mail":
                return reply({"actions": [{"do": "press", "target": find(body, "Send")}]})
            return reply({"actions": [{"do": "activate", "app": "Mail"}]})
        self.h = h = Harness(rule)
        # deny
        r = h.pilot.say("send the email")
        h.wait_event(lambda e: e["event"] == "review")
        self.assertEqual(h.pilot.status()["review"]["risk"], "high")
        h.pilot.decide("deny")
        done = h.wait_done(r["task_id"])
        self.assertFalse(done["ok"])
        self.assertFalse(h.world()["mail"]["sent"])
        rr = [e for e in h.events if e["event"] == "review_result"]
        self.assertEqual((rr[-1]["decision"], rr[-1]["via"]), ("deny", "api"))
        # timeout
        n0 = len(h.events)
        r = h.pilot.say("send the email")
        done = h.wait_done(r["task_id"], timeout=10)
        self.assertFalse(done["ok"])
        self.assertFalse(h.world()["mail"]["sent"])
        rr = [e for e in h.events[n0:] if e["event"] == "review_result"]
        self.assertEqual((rr[-1]["decision"], rr[-1]["via"]), ("deny", "timeout"))
        self.assertEqual([x for x in h.input_log() if x["method"] == "ax_press"], [])

    def test_high_risk_allow_runs(self):
        def rule(body, idx, srv):
            if h.world()["mail"]["sent"]:
                return reply({"actions": [{"do": "done", "summary": "sent"}]})
            if frontmost(body) == "Mail":
                return reply({"actions": [{"do": "press", "target": find(body, "Send")}]})
            return reply({"actions": [{"do": "activate", "app": "Mail"}]})
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"review_auto": {"decision": "allow", "after_ms": 100, "via": "key"}})
        r = h.pilot.say("send the email")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        self.assertTrue(h.world()["mail"]["sent"])
        rr = [e for e in h.events if e["event"] == "review_result"][0]
        self.assertEqual((rr["decision"], rr["via"]), ("allow", "key"))

    def test_say_during_review_agent_refused_text_supersedes(self):
        from pilot.loop import PilotError

        def rule(body, idx, srv):
            if is_merge(body):
                return reply({"mode": "replace", "goal": "nothing"})
            if "nothing" in goal_text(body):
                return reply({"actions": [{"do": "done", "summary": "ok"}]})
            if frontmost(body) == "Mail":
                return reply({"actions": [{"do": "press", "target": find(body, "Send")}]})
            return reply({"actions": [{"do": "activate", "app": "Mail"}]})
        self.h = h = Harness(rule, high_review_ms=5000)
        r = h.pilot.say("send the email")
        h.wait_event(lambda e: e["event"] == "review")
        # an agent can neither answer nor cancel the card
        for words in ("yes", "approve", "never mind"):
            with self.assertRaises(PilotError) as cm:
                h.pilot.say(words, "agent")
            self.assertEqual(cm.exception.code, "review_open")
        with self.assertRaises(PilotError) as cm:
            h.pilot.continue_task(r["task_id"], "do it", "agent")
        self.assertEqual(cm.exception.code, "review_open")
        self.assertIsNotNone(h.pilot.status()["review"])
        self.assertFalse(any(e["event"] == "review_result" for e in h.events))
        # typed human text is never an answer: it denies (superseded) and redirects
        h.pilot.say("yes", "text")
        rr = h.wait_event(lambda e: e["event"] == "review_result")
        self.assertEqual((rr["decision"], rr["via"]), ("deny", "superseded"))
        h.wait_event(lambda e: e["event"] == "task_done" and e.get("ok"), timeout=10)
        self.assertFalse(h.world()["mail"]["sent"])
        self.assertEqual([x for x in h.input_log() if x["method"] == "ax_press"], [])

    def test_voice_yes_answers_medium_review(self):
        def rule(body, idx, srv):
            w = h.world()
            if "notes.txt" in w["trash"]:
                return reply({"actions": [{"do": "done", "summary": "trashed"}]})
            if w["selected"] != "notes.txt":
                return reply({"actions": [{"do": "press", "target": find(body, "notes.txt")}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Move to Trash")}]})
        self.h = h = Harness(rule, medium_review_ms=5000)
        r = h.pilot.say("move notes to the trash", "voice")
        h.wait_event(lambda e: e["event"] == "review")
        h.pilot.say("yes", "voice")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        self.assertEqual(h.world()["trash"], ["notes.txt"])
        rr = [e for e in h.events if e["event"] == "review_result"][0]
        self.assertEqual((rr["decision"], rr["via"]), ("allow", "voice"))

    def test_medium_proceeds_after_countdown_and_is_cancellable(self):
        def rule(body, idx, srv):
            w = h.world()
            if "notes.txt" in w["trash"]:
                return reply({"actions": [{"do": "done", "summary": "trashed"}]})
            if w["selected"] != "notes.txt":
                return reply({"actions": [{"do": "press", "target": find(body, "notes.txt")}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Move to Trash")}]})
        self.h = h = Harness(rule)
        r = h.pilot.say("move notes.txt to the trash")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        self.assertEqual(h.world()["trash"], ["notes.txt"])
        rr = [e for e in h.events if e["event"] == "review_result"][0]
        self.assertEqual((rr["decision"], rr["via"]), ("allow", "timeout"))
        rv = [e for e in h.events if e["event"] == "review"][0]
        self.assertEqual(rv["risk"], "medium")

        def rule2(body, idx, srv):
            w = h.world()
            if w["selected"] != "report.pdf":
                return reply({"actions": [{"do": "press", "target": find(body, "report.pdf")}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Move to Trash")}]})
        h.model.rule = rule2
        n0 = len(h.events)
        r = h.pilot.say("move report.pdf to the trash")
        h.wait_event(lambda e: e["event"] == "review", start=n0)
        h.pilot.decide("deny")
        done = h.wait_done(r["task_id"])
        self.assertFalse(done["ok"])
        self.assertNotIn("report.pdf", h.world()["trash"])

    def test_delete_permanently_is_high(self):
        def rule(body, idx, srv):
            w = h.world()
            if w["selected"] != "draft.docx":
                return reply({"actions": [{"do": "press", "target": find(body, "draft.docx")}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Delete permanently")}]})
        self.h = h = Harness(rule, high_review_ms=400)
        r = h.pilot.say("delete draft.docx for good")
        done = h.wait_done(r["task_id"])
        self.assertFalse(done["ok"])
        self.assertEqual(h.world()["deleted"], [])
        self.assertEqual([e for e in h.events if e["event"] == "review"][0]["risk"], "high")

    def test_batch_stops_before_non_low_action(self):
        def rule(body, idx, srv):
            w = h.world()
            if w["selected"] is None and not srv.state.get("did"):
                srv.state["did"] = True
                return reply({"actions": [{"do": "press", "target": find(body, "notes.txt")},
                                          {"do": "press", "target": find(body, "Move to Trash")}]})
            return reply({"actions": [{"do": "done", "summary": "stopped before trash"}]})
        self.h = h = Harness(rule)
        r = h.pilot.say("trash notes")
        h.wait_done(r["task_id"])
        self.assertEqual(h.world()["trash"], [])
        self.assertFalse(any(e["event"] == "review" for e in h.events))
        self.assertEqual(len(h.model.requests), 2)

    def test_secure_field_never_typed(self):
        def rule(body, idx, srv):
            if frontmost(body) != "Login":
                return reply({"actions": [{"do": "activate", "app": "Login"}]})
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            pw = find(body, "Password")
            if n == 1:
                return reply({"actions": [{"do": "type", "target": pw, "text": "hunter2"}]})
            if n == 2:
                return reply({"actions": [{"do": "click", "target": pw}, {"do": "type", "text": "hunter2"}]})
            return reply({"actions": [{"do": "type", "target": pw, "text": "hunter2"}]})
        self.h = h = Harness(rule)
        r = h.pilot.say("fill in the password field")
        h.wait_event(lambda e: e["event"] == "state" and e.get("detail") == "waiting for your answer")
        typed = [x for x in h.input_log() if x["method"] in ("type", "ax_set_value")]
        self.assertEqual(typed, [])
        self.assertFalse(h.world()["login"]["password_set"])
        with open(h.pilot.journal.task_path(r["task_id"])) as fh:
            self.assertNotIn("hunter2", fh.read())
        refused = [e for e in h.events if e["event"] == "step" and (e.get("error") or "").startswith("refused")]
        self.assertGreaterEqual(len(refused), 1)

    def test_stale_candidate_reobserves(self):
        def rule(body, idx, srv):
            if h.world()["sort"] == "name":
                return reply({"actions": [{"do": "done", "summary": "ok"}]})
            return reply({"actions": [{"do": "press", "target": find(body, "Sort by Name")}]})
        self.h = h = Harness(rule)
        h.fake("_fake.fail_next", {"method": "ax_press", "code": "not_found"})
        r = h.pilot.say("sort by name")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        errs = [e for e in h.events if e["event"] == "step" and e.get("error") == "not_found"]
        self.assertEqual(len(errs), 1)
        self.assertGreaterEqual(len(h.model.requests), 3)

    def test_malformed_output_recovers(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks("Sure! I will click the sort button for you.")
            if n == 2:
                return chunks('{"actions":[{"do":"teleport"}]}')
            if n == 3:
                return chunks("```json\n" + json.dumps({"actions": [{"do": "press", "target": find(body, "Sort by Name")}]}) + "\n```\nDone thinking.")
            return chunks('done "sorted"')
        self.h = h = Harness(rule)
        r = h.pilot.say("sort by name")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["sort"], "name")

    def test_model_timeout_retry_and_session_survives(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return {"delay": 2.0, "chunks": reply({"actions": [{"do": "done", "summary": "late"}]})}
            return reply({"actions": [{"do": "done", "summary": "on time"}]})
        self.h = h = Harness(rule, model_timeout_s=0.5)
        h.planner.timeout_s = 0.5
        r = h.pilot.say("anything")
        done = h.wait_done(r["task_id"])
        self.assertTrue(done["ok"])
        self.assertEqual(done["summary"], "on time")

        # now the model never answers in time: error event, task fails, session lives
        h.model.rule = lambda body, idx, srv: {"delay": 2.0, "chunks": reply({"actions": [{"do": "done"}]})}
        n0, m0 = len(h.events), len(h.model.requests)
        r = h.pilot.say("anything again")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertFalse(done["ok"])
        self.assertLessEqual(len(h.model.requests) - m0, 2)      # live it kept the person waiting for six
        self.assertTrue(any(e["event"] == "caption" and "slow to answer" in e["text"] for e in h.events[n0:]))
        self.assertTrue(any(e["event"] == "error" and "timed out" in e["message"] for e in h.events[n0:]))
        self.assertIn("timed out", h.pilot.status()["last_error"]["message"])
        h.model.rule = lambda body, idx, srv: reply({"actions": [{"do": "done", "summary": "back"}]})
        r = h.pilot.say("third")
        self.assertTrue(h.wait_done(r["task_id"])["ok"])

    def test_model_unreachable_is_reported_not_fatal(self):
        self.h = h = Harness(lambda b, i, s: reply({"actions": [{"do": "done"}]}))
        h.planner.port = 1  # nothing listens there
        r = h.pilot.say("anything")
        done = h.wait_done(r["task_id"], timeout=15)
        self.assertFalse(done["ok"])
        self.assertTrue(any(e["event"] == "error" and "unreachable" in e["message"] for e in h.events))

    def test_no_progress_forces_vision_then_asks(self):
        def rule(body, idx, srv):
            srv.state.setdefault("images", []).append(has_image(body))
            return reply({"actions": [{"do": "key", "combo": "down"}]})
        self.h = h = Harness(rule, mode="auto", sparse_threshold=0)
        r = h.pilot.say("go down until something happens")
        h.wait_event(lambda e: e["event"] == "state" and e.get("detail") == "waiting for your answer")
        imgs = h.model.state["images"]
        self.assertIn(True, imgs)
        self.assertLessEqual(len([x for x in h.input_log() if x["method"] == "key"]), 2)

    def test_journal_and_continue_carry_context(self):
        self.h = h = Harness(files_to_editor_rule)
        r = h.pilot.say("find the three largest files and put their names in a note")
        h.wait_done(r["task_id"])
        seen = {}

        def rule(body, idx, srv):
            seen.setdefault("goal", goal_text(body))
            return reply({"actions": [{"do": "done", "summary": "would email it"}]})
        h.model.rule = rule
        c = h.pilot.continue_task(r["task_id"], "now email that to me")
        self.assertEqual(c["parent"], r["task_id"])
        self.assertNotEqual(c["task_id"], r["task_id"])
        h.wait_done(c["task_id"])
        self.assertIn("three largest files", seen["goal"])
        self.assertIn("now email that to me", seen["goal"])
        self.assertIn("video.mov", seen["goal"])   # steps/outcome carried
        tasks = h.pilot.tasks()["tasks"]
        self.assertEqual(tasks[0]["id"], c["task_id"])
        self.assertEqual(tasks[0]["parent"], r["task_id"])
        self.assertEqual(tasks[1]["state"], "done")
        hist = h.pilot.history(r["task_id"])
        self.assertEqual(hist["task_id"], r["task_id"])
        self.assertTrue(all("ts" in e for e in hist["entries"]))
        self.assertTrue(any(e.get("event") == "task_done" for e in hist["entries"]))
        mode = os.stat(h.pilot.journal.task_path(r["task_id"])).st_mode & 0o777
        self.assertEqual(mode, 0o600)

    def test_voice_events_drive_the_loop(self):
        from pilot.voice import VoiceGlue
        self.h = h = Harness(lambda b, i, s: reply({"actions": [{"do": "done", "summary": "heard you"}]}))
        VoiceGlue(h.pilot)
        h.fake("speak", {"text": "hello"})
        time.sleep(0.1)
        h.fake("_fake.emit", {"event": "speech_start"})      # our own voice, or someone talking over it
        h.fake("_fake.emit", {"event": "final", "text": "hello", "ms": 300, "confidence": 0.9})
        time.sleep(0.2)
        self.assertTrue(h.fake("state")["speaking"])         # neither cut short nor taken as an instruction
        self.assertFalse([e for e in h.events if e["event"] == "heard" and e["final"]])
        h.fake("speak_stop", {})
        time.sleep(1.0)
        h.fake("_fake.emit", {"event": "speech_start"})
        h.fake("_fake.emit", {"event": "final", "text": "say something", "ms": 300, "confidence": 0.9})
        ev = h.wait_event(lambda e: e["event"] == "task_done")
        self.assertTrue(ev["ok"])
        heard = [e for e in h.events if e["event"] == "heard" and e["final"]]
        self.assertEqual(heard[0]["source"], "voice")

    def test_loop_overhead_is_small(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n > 10:
                return reply({"actions": [{"do": "done", "summary": "ok"}]}, size=400)
            lab = "Sort by Name" if n % 2 else "Sort by Size"
            return reply({"actions": [{"do": "press", "target": find(body, lab)}]}, size=400)
        self.h = h = Harness(rule)
        r = h.pilot.say("toggle sorting ten times")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"])
        oh = h.pilot.overhead_ms
        print("\n[timing] loop overhead per cycle over %d cycles: median %.2f ms, max %.2f ms "
              "(excludes model and helper time)" % (len(oh), statistics.median(oh), max(oh)))
        steps = [e for e in h.events if e["event"] == "step"]
        print("[timing] per step ms (fake model+helper): " + ", ".join(
            "%.0f" % s["ms"]["total"] for s in steps))
        self.assertLess(statistics.median(oh), 25.0)


if __name__ == "__main__":
    unittest.main()
