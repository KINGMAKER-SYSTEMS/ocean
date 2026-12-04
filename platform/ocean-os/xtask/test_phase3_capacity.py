"""Focused positive and mutation tests for the inert sizing proposal."""
import json
import unittest

from phase3_capacity import FIXTURE, MANIFEST, calculate, validate


class CapacityTests(unittest.TestCase):
    def setUp(self):
        self.text = FIXTURE.read_text()
        self.manifest = MANIFEST.read_text()

    def test_checked_evidence(self):
        result = validate(self.text, self.manifest)
        self.assertEqual(result['coherent_authorities'], 720)
        self.assertLess(result['workspace_bytes'], 64 * 1048576)

    def test_manifest_drift(self):
        for old in ('256 MiB total', '128 MiB', '64 MiB', '8 KiB',
                    '256 pages', '8 active requests', 'at least 24 hours'):
            with self.subTest(old=old), self.assertRaisesRegex(AssertionError, 'manifest drift'):
                validate(self.text, self.manifest.replace(old, 'changed'))

    def test_report_and_assumption_drift(self):
        for old, new in (('"coherent_authorities": 720', '"coherent_authorities": 721'),
                         ('"index_bytes": 512', '"index_bytes": 1024')):
            with self.subTest(old=old), self.assertRaisesRegex(AssertionError, 'fixture.*drift'):
                validate(self.text.replace(old, new), self.manifest)

    def test_published_evidence_drift(self):
        for old in ('4,698 worst-case', '2,375 per', '720 with future', '47-page'):
            with self.subTest(old=old), self.assertRaisesRegex(AssertionError, 'manifest result drift'):
                validate(self.text, self.manifest.replace(old, 'changed'))
        for old in ('512 bytes', '3 lifecycle slots', '16 permanent', '1 KiB for',
                    'not three entry IDs', '8 pairs for protected',
                    '8 terminals, 256 coalesced refusals, and 8 atomic-write slots'):
            with self.subTest(old=old), self.assertRaisesRegex(AssertionError, 'fixture assumption drift'):
                validate(self.text.replace(old, 'changed'), self.manifest)

    def test_incoherent_caps(self):
        values = json.loads(self.text.split('```json\n')[1].split('\n```')[0])
        values['workspace_mib'] = 0
        with self.assertRaisesRegex(AssertionError, 'caps cannot fit'):
            calculate(values)


if __name__ == '__main__':
    unittest.main()
