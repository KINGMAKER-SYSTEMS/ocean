"""What is heard becomes an instruction only when it is one from the person."""

import unittest

from pilot.voice import VoiceGlue


class FakeDeskd(object):
    def __init__(self):
        self.sent = []

    def add_listener(self, fn):
        pass

    def notify(self, method, params):
        self.sent.append(method)


class FakePilot(object):
    def __init__(self):
        self.deskd, self.said, self._speaking, self._review, self.task = FakeDeskd(), [], False, None, None

    def say(self, text, source):
        self.said.append(text)

    def emit(self, *a, **k):
        pass


class Heard(unittest.TestCase):
    def setUp(self):
        self.p = FakePilot()
        self.glue = VoiceGlue(self.p)

    def test_our_own_voice_is_not_an_instruction(self):
        """Live on a laptop's speakers: each spoken "Replaced by a new instruction" came back as a
        new instruction, without end."""
        self.p._speaking = True
        self.glue.on_event({"event": "speech_start"})
        self.glue._say("Replaced by a new instruction.", None, self.glue._ours)
        self.assertEqual(self.p.said, [])
        self.glue.on_event({"event": "speak_done"})       # still in the room for a moment
        self.glue.on_event({"event": "speech_start"})
        self.assertTrue(self.glue._ours)
        self.glue._say("Stop.", None, self.glue._ours)    # but a stop is always heard
        self.assertEqual(self.p.said, ["Stop."])
        self.assertEqual(self.p.deskd.sent, ["speak_stop"])

    def test_noise_is_not_an_instruction(self):
        for noise in ("Great.", "Thank you.", "you", "."):
            self.glue._say(noise, None)
        self.assertEqual(self.p.said, [])
        self.glue._say("Open Notes.", None)
        self.assertEqual(self.p.said, ["Open Notes."])

    def test_a_short_answer_counts_when_one_was_asked_for(self):
        class Task(object):
            waiting_answer = True
        self.p.task = Task()
        self.glue._say("you", None)         # live, this was taken as the answer
        self.glue._say("Okay.", None)
        self.assertEqual(self.p.said, ["Okay."])


if __name__ == "__main__":
    unittest.main()
