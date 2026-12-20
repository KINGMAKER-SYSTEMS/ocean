"""train/export.py and train/eval.py, offline: invented journals and a tiny
fake OpenAI-compatible server on 127.0.0.1."""
import json
import os
import shutil
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from pilot.tests.test_notebook import journal
from train import eval as ev
from train import export


def write_task(d, tid, rows):
    with open(os.path.join(d, tid + ".jsonl"), "w") as fh:
        for r in rows:
            fh.write(json.dumps(r) + "\n")


def runs(d, verdicts):
    p = os.path.join(d, "r", "runs")
    os.makedirs(p)
    for i, (tid, ok) in enumerate(verdicts.items()):
        with open(os.path.join(p, "%d.json" % i), "w") as fh:
            json.dump({"timeline": [{"task_id": tid}], "metrics": {"success": ok, "verified": True}}, fh)


class Export(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="train-test-")
        self.tasks = os.path.join(self.d, "state", "tasks")
        os.makedirs(self.tasks)
        write_task(self.tasks, "20261201-100000-aaaaaa", journal())
        write_task(self.tasks, "20261201-110000-bbbbbb", journal())            # same request again
        write_task(self.tasks, "20261201-120000-cccccc",
                   journal(goal="Make a memo called Dinner in Penguin Writer and save it", typed="Dinner"))
        write_task(self.tasks, "20261201-130000-dddddd", journal(goal="Rename the memo to Supper and save"))
        self.results = os.path.join(self.d, "results")
        runs(self.results, {"20261201-100000-aaaaaa": True, "20261201-110000-bbbbbb": True,
                            "20261201-120000-cccccc": True, "20261201-130000-dddddd": False})
        self.out = os.path.join(self.d, "out")

    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def read(self, name):
        with open(os.path.join(self.out, name)) as fh:
            return [json.loads(l) for l in fh]

    def test_counts_filters_and_format(self):
        st = export.export([self.tasks], self.out, self.results)
        train = self.read("train.jsonl")
        steps = [e for e in train if e["meta"]["kind"] == "step"]
        # per verified task: reply 1 (press+type) and reply 3 (cmd+s ; goto) and the done;
        # reply 2 failed (missing menu); the repeat run is a near-duplicate; the failed task gives none
        self.assertEqual(st["steps"]["train"], 6)
        self.assertGreaterEqual(st["near_duplicates"], 3)
        self.assertEqual(st["dropped"].get("a command failed"), 3)
        replies = [e["messages"][-1]["content"] for e in steps]
        self.assertIn('New memo, then title.\npress 4 ; type 9 "Lunch plans"', replies)
        self.assertIn('key cmd+s ; goto "Drafts"', replies)
        self.assertIn('done "Saved."', replies)
        for e in steps:
            roles = [m["role"] for m in e["messages"]]
            self.assertEqual(roles, ["system", "user", "user", "assistant"])
        ground = [e for e in train if e["meta"]["kind"] == "ground"]
        self.assertTrue(ground)
        g = ground[0]
        self.assertTrue(g["messages"][-1]["content"].isdigit())

    def test_split_by_task_group(self):
        export.export([self.tasks], self.out, self.results, heldout=0.5, seed=3)
        train = {e["meta"].get("group") for e in self.read("train.jsonl") if e["meta"]["kind"] == "step"}
        held = {e["meta"].get("group") for e in self.read("heldout-steps.jsonl")}
        self.assertFalse(train & held)
        for s in range(20):
            if export.is_heldout("x", 0.5, s) != export.is_heldout("x", 0.5, s):
                self.fail("not deterministic")

    def test_refuses_repo_output(self):
        here = os.path.dirname(os.path.abspath(__file__))
        with self.assertRaises(SystemExit):
            export.export([self.tasks], os.path.join(here, "out-should-not-be-here"))


class FakeModel(BaseHTTPRequestHandler):
    replies = []
    seen = []

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        FakeModel.seen.append((self.path, body, self.headers.get("Authorization")))
        text = FakeModel.replies[(len(FakeModel.seen) - 1) % len(FakeModel.replies)]
        out = json.dumps({"choices": [{"message": {"role": "assistant", "content": text}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def log_message(self, *a):
        pass


class Eval(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="eval-test-")
        obs = ('Frontmost app: Penguin Writer\nElements (number role "name" =value flags):\n'
               '4 button "New Memo"\n5 button "New Memo"\n9 textfield "Title"\n')
        self.path = os.path.join(self.d, "held.jsonl")
        with open(self.path, "w") as fh:
            for want in ('press 4 ; type 9 "Lunch"', "key cmd+s", 'press 9'):
                fh.write(json.dumps({"messages": [{"role": "system", "content": "s"},
                                                  {"role": "user", "content": "Goal: g"},
                                                  {"role": "user", "content": obs},
                                                  {"role": "assistant", "content": want}],
                                     "meta": {"kind": "step", "task": "t"}}) + "\n")
        self.srv = HTTPServer(("127.0.0.1", 0), FakeModel)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d/v1" % self.srv.server_address[1]
        FakeModel.seen = []

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        shutil.rmtree(self.d, ignore_errors=True)

    def test_scores(self):
        FakeModel.replies = ['Start.\nclick 4 ; type 9 "lunch "',   # equivalent, not exact
                             "key cmd+s",                          # exact
                             "I think you should look around."]    # not a command
        os.environ["EVAL_TEST_KEY"] = "test-key"
        res = ev.evaluate(self.path, self.url, "tiny", api_key=os.environ["EVAL_TEST_KEY"],
                          out=os.path.join(self.d, "details.jsonl"))
        self.assertEqual(res["examples"], 3)
        self.assertEqual(res["errors"], 0)
        self.assertAlmostEqual(res["rates"]["exact"], 1 / 3.0, places=2)
        self.assertAlmostEqual(res["rates"]["equivalent"], 2 / 3.0, places=2)
        self.assertAlmostEqual(res["rates"]["parsed"], 2 / 3.0, places=2)
        self.assertIsNotNone(res["latency_ms"]["median"])
        path, body, auth = FakeModel.seen[0]
        self.assertEqual(path, "/v1/chat/completions")
        self.assertEqual(body["model"], "tiny")
        self.assertEqual(len(body["messages"]), 3)
        self.assertEqual(auth, "Bearer test-key")

    def test_same_name_different_number_is_equivalent(self):
        obs = '4 button "New Memo"\n5 button "New Memo"\n'
        s = ev.score("press 4", "press 5", obs)
        self.assertFalse(s["exact"])
        self.assertTrue(s["equivalent"])

    def test_unreachable_counts_as_error(self):
        res = ev.evaluate(self.path, "http://127.0.0.1:9/v1", "tiny", timeout=2)
        self.assertEqual(res["errors"], 3)


if __name__ == "__main__":
    unittest.main()
