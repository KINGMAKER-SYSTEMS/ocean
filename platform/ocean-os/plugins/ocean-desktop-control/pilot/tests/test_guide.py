"""The planner-chosen help topics: titles asked, candidates found, topics picked."""
import unittest

from pilot import guide


class T(object):
    def __init__(self, id, title, summary="", book="b"):
        self.id, self.title, self.summary, self.book, self.score = id, title, summary, book, 1.0


class Books(object):
    def __init__(self, hits, steps=None, fail=False):
        self.hits, self.text, self.fail, self.asked = hits, steps or {}, fail, []

    def search(self, query, bundle_id=None, app_name=None, k=5, system=True):
        self.asked.append((query, bundle_id, app_name, k))
        if self.fail:
            raise OSError("index gone")
        return list(self.hits.get(query, []))[:k]

    def steps(self, topic, max_chars=1500):
        return self.text.get(topic.id)


def asker(titles, picks, seen=None):
    def ask(system, user, max_tokens):
        if seen is not None:
            seen.append((system, user))
        return titles if system == guide.TITLES else picks
    return ask


class Build(unittest.TestCase):
    def setUp(self):
        self.tempo, self.morph, self.bounce = T("t1", "Set the tempo of a project"), T("t2", "Morph drum beats"), T("t3", "Bounce a project")
        self.books = Books({"Set tempo": [self.tempo, self.morph], "Bounce a project": [self.bounce]},
                           {"t1": "Set the tempo of a project\n- Double-click the tempo value.", "t3": "- Choose File > Bounce."})

    def test_titles_candidates_pick_steps(self):
        seen = []
        text, asked, read = guide.build(self.books, asker('1. "Set tempo"\n- Bounce a project\n', "1 2", seen),
                                        "make a beat at 92 bpm and bounce it", "com.x", "Studio")
        self.assertEqual(asked, ["Set tempo", "Bounce a project"])
        # each title's best topic is listed before any title's second: tempo, bounce, morph
        self.assertIn("1. Set the tempo of a project\n2. Bounce a project\n3. Morph drum beats", seen[1][1])
        self.assertEqual(read, ["Set the tempo of a project", "Bounce a project"])
        self.assertEqual(text, "## Set the tempo of a project\n- Double-click the tempo value.\n## Bounce a project\n- Choose File > Bounce.")
        self.assertEqual([a[1:3] for a in self.books.asked], [("com.x", "Studio")] * 2)

    def test_none_fits_means_no_guide(self):
        self.assertEqual(guide.build(self.books, asker("Set tempo", "none"), "g", None, "Studio")[0], None)
        self.assertEqual(guide.build(self.books, asker("Set tempo", "7 9"), "g", None, "Studio")[0], None)
        self.assertEqual(guide.build(self.books, asker("", "1"), "g", None, "Studio"), (None, [], []))

    def test_failures_are_no_guide_not_an_error(self):
        def boom(system, user, max_tokens):
            raise OSError("model down")
        self.assertEqual(guide.build(self.books, boom, "g", None, "Studio"), (None, [], []))
        self.assertEqual(guide.build(Books({}, fail=True), asker("Set tempo", "1"), "g", None, "Studio")[0], None)
        # picked a topic the books have no text for
        self.assertEqual(guide.build(self.books, asker("Set tempo", "2"), "g", None, "Studio")[0], None)

    def test_at_most_four_titles_and_three_topics(self):
        many = {("find %d" % i): [T("i%d" % i, "Topic %d" % i)] for i in range(9)}
        b = Books(many, {("i%d" % i): "- step %d" % i for i in range(9)})
        text, asked, read = guide.build(b, asker("\n".join("find %d" % i for i in range(9)), "1 2 3 4"), "g", None, "App")
        self.assertEqual((len(asked), len(read)), (4, 3))


if __name__ == "__main__":
    unittest.main()
