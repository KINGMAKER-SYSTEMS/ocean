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

    def test_known_extension_keys_are_accepted_and_defaults_applied(self):
        self.initialize()
        settings,_=run.config(self.root)
        self.assertEqual(settings['max_active_tasks'],16)
        self.assertTrue(settings['allow_shared_workspace'])
        self.assertEqual(settings['max_retained_tasks'],2000)
        self.assertEqual(settings['max_retained_operations'],20000)
        p=self.root/'config.json'
        body=json.loads(p.read_text())
        body.update({'workspace_roots':{'dev':str(self.root)},'max_active_tasks':16,
                     'allow_shared_workspace':True,'max_retained_tasks':2000,'max_retained_operations':20000})
        p.write_text(json.dumps(body)+'\n')
        p.chmod(0o600)
        settings,_=run.config(self.root)
        self.assertEqual(settings['workspace_roots'],{'dev':str(self.root)})
        self.assertEqual(settings['max_active_tasks'],16)

    def test_invalid_extension_values_refused(self):
        self.initialize()
        p=self.root/'config.json'
        base=json.loads(p.read_text())
        for extra in [{'max_active_tasks':0},{'max_active_tasks':'16'},{'allow_shared_workspace':'yes'},
                      {'workspace_roots':{'Bad':str(self.root)}},{'workspace_roots':{'dev':'relative'}}]:
            payload=dict(base)
            payload.update(extra)
            p.write_text(json.dumps(payload))
            p.chmod(0o600)
            with self.assertRaises(Refused): run.config(self.root)


    def test_github_discovery_keys_default_and_validate(self):
        self.initialize()
        settings,_=run.config(self.root)
        self.assertFalse(settings['github_discovery'])
        self.assertEqual(settings['github_refresh_seconds'],0)
        p=self.root/'config.json'
        body=json.loads(p.read_text())
        body.update({'github_discovery':True})
        p.write_text(json.dumps(body)+'\n')
        p.chmod(0o600)
        settings,_=run.config(self.root)
        self.assertTrue(settings['github_discovery'])
        self.assertEqual(settings['github_refresh_seconds'],900)
        for extra in [{'github_discovery':'yes'},{'github_refresh_seconds':-1},
                      {'github_command':'gh'}]:
            payload=dict(body)
            payload.update(extra)
            p.write_text(json.dumps(payload)+'\n')
            p.chmod(0o600)
            with self.assertRaises(Refused): run.config(self.root)


if __name__=='__main__': unittest.main()
