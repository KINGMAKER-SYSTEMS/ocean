import argparse
from contextlib import redirect_stdout, redirect_stderr
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run
from control import Refused


class SetupTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.root=Path(self.temp.name)
    def tearDown(self): self.temp.cleanup()

    def initialize(self):
        stream=io.StringIO()
        with redirect_stdout(stream): run.initialize(self.root,['posting='+str(self.root)],4792,'http://127.0.0.1:4780')
        return stream.getvalue()

    def test_init_private_no_token_emission_and_config_preservation(self):
        output=self.initialize()
        token=(self.root/'connector.token').read_text().strip()
        self.assertGreaterEqual(len(token),48)
        self.assertNotIn(token,output)
        for name in ['connector.token','config.json','control.sqlite3']:
            self.assertEqual((self.root/name).stat().st_mode & 0o777,0o600)
        before=(self.root/'config.json').read_bytes()
        with self.assertRaises(Refused): self.initialize()
        self.assertEqual((self.root/'config.json').read_bytes(),before)
        self.assertEqual((self.root/'connector.token').read_text().strip(),token)
        settings,_=run.config(self.root)
        self.assertEqual(settings['workspaces'],{'posting':str(self.root)})

    def test_symlink_private_read_refused(self):
        target=self.root/'target';target.write_text('synthetic-secret');target.chmod(0o600)
        alias=self.root/'alias';alias.symlink_to(target)
        with self.assertRaises(OSError): run.private_read(alias)

    def test_public_private_file_refused(self):
        p=self.root/'file';p.write_bytes(b'{}');p.chmod(0o644)
        with self.assertRaises(Refused): run.private_read(p)

    def test_unsafe_config_unknown_keys_duplicates_and_port_refused(self):
        self.initialize()
        p=self.root/'config.json'
        for raw in ['{"schema_version":1,"port":4792,"unknown":true}',
                    '{"schema_version":1,"schema_version":1,"port":4792}',
                    '{"schema_version":1,"port":true}']:
            p.write_text(raw)
            with self.assertRaises((Refused,ValueError)): run.config(self.root)

    def test_init_does_not_access_daemon(self):
        with patch.object(run.Daemon,'request',side_effect=AssertionError('network forbidden')):
            self.initialize()


if __name__=='__main__': unittest.main()
