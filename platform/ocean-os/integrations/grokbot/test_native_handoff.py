from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from control import Controller, Refused, tools
from test_control import FakeDaemon
from control import Store


class NativeHandoffTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.root=Path(self.temp.name)
        self.helper=self.root/'native helper';self.helper.write_text('#!/bin/sh\nexit 1\n');self.helper.chmod(0o700)
        self.store=Store(self.root/'db');self.daemon=FakeDaemon()
        self.c=Controller(self.daemon,self.store,{'posting':str(self.root)},native_helper=str(self.helper))
        self.args={'engine':'grok-build','workspace':'posting','controller_model':'claude',
                   'instruction':'Review this fixture only','operation_key':'native-review'}
    def tearDown(self):self.store.db.close();self.temp.cleanup()

    def test_gateway_dispatches_only_ordinary_controller_turn(self):
        with patch('subprocess.Popen',side_effect=AssertionError('must not launch native process in gateway')):
            a=self.c.invoke('ocean_native_task_start',self.args)
            b=self.c.invoke('ocean_native_task_start',self.args)
        self.assertEqual(a,b);self.assertEqual(len(self.daemon.requests),1)
        body=next(body for method,path,body in self.daemon.calls if path=='/v1/agent/turns')
        self.assertEqual(body['model_id'],'claude')
        self.assertIn("'"+str(self.helper)+"' run --engine grok-build",body['prompt'])
        self.assertIn('Do not execute the nested task yourself',body['prompt'])
        self.assertNotIn('--always-approve',body['prompt'])
        self.assertNotIn('--trust',body['prompt'])
        self.assertNotIn('permission_mode',body)

    def test_feature_requires_explicit_owned_helper(self):
        self.assertNotIn('ocean_native_task_start',[t['name'] for t in tools()])
        self.assertIn('ocean_native_task_start',[t['name'] for t in tools(True)])
        other=Controller(self.daemon,self.store,{'posting':str(self.root)})
        with self.assertRaises(Refused):other.invoke('ocean_native_task_start',self.args)
        self.helper.chmod(0o777)
        with self.assertRaises(Refused):self.c.native_submit(self.args)
        self.assertEqual(self.daemon.requests,[])

    def test_helper_symlink_refused(self):
        link=self.root/'alias';link.symlink_to(self.helper)
        with self.assertRaises(Refused):Controller(self.daemon,self.store,{'posting':str(self.root)},native_helper=str(link))

    def test_ungranted_engine_workspace_or_timeout_refused(self):
        for override in [{'engine':'sh'},{'workspace':'sheets'},{'timeout_seconds':True},{'timeout_seconds':241},{'mode':'yolo'},{'instruction':'x'*8001},{'instruction':'🙂'*2001},{'instruction':'--force something'},{'instruction':'bad\0prompt'}]:
            with self.assertRaises(Refused):self.c.native_submit(self.args|override)
        self.assertEqual(self.daemon.requests,[])

    def test_multiline_task_stays_in_quoted_stdin_block(self):
        task="first line\n$(do-not-execute)\n'; invalid shell; '\nlast line"
        self.c.native_submit(self.args|{'instruction':task})
        body=next(body for _,path,body in self.daemon.calls if path=='/v1/agent/turns')
        self.assertIn(task,body['prompt'])
        self.assertIn("<<'OCEAN_NATIVE_INPUT_",body['prompt'])

    def test_lost_controller_ack_is_not_retried(self):
        self.daemon.fail_start=True
        a=self.c.native_submit(self.args);b=self.c.native_submit(self.args)
        self.assertEqual(a['task_id'],b['task_id'])
        self.assertEqual(a['status'],'unresolved')
        self.assertEqual(sum(path=='/v1/agent/turns' for _,path,_ in self.daemon.calls),1)


if __name__=='__main__':unittest.main()
