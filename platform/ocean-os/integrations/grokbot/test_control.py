import json
import os
from pathlib import Path
import tempfile
import time
import unittest
import uuid

from control import Controller, Daemon, Refused, Store, custody, tools


class FakeDaemon:
    def __init__(self):
        self.calls = []
        self.requests = []
        self.sessions = {}
        self.fail_start = False
        self.cancel_reply = None
        self.permissions = []
        self.malformed_registry = False
        self.accepted = {}
        self.lose_ack = False

    def request(self, method, path, body=None):
        self.calls.append((method,path,body))
        if path=='/v1/agent/sessions':
            return {'sessions':[{'id':sid,'cwd':getattr(self,'cwd','/ungranted'),'title':'fixture'} for sid in self.sessions]}
        if path=='/v1/models': return {'models':[{'id':'claude','ready':True},{'id':'glm','ready':True},{'id':'unready','ready':False}]}
        if method=='GET' and path.startswith('/v1/agent/sessions/'):
            sid=path.split('/')[4]
            return {'ok':True,'session':{'id':sid,'cwd':self.sessions[sid].get('cwd',getattr(self,'cwd','/ungranted'))}}
        if path.startswith('/v1/agents/'): return {'ok':True,'agent':{'config':{}}}
        if path=='/v1/agent/turns':
            if self.fail_start: raise Refused('simulated unknown ACK')
            mid = body.get('message_id')
            if mid is not None:
                try: uuid.UUID(mid)
                except (ValueError, TypeError): raise Refused('daemon request failed; outcome may be unknown') from None
            if mid in self.accepted:
                return self.accepted[mid]
            sid = body.get('session_id') or str(uuid.uuid4())
            rid = str(uuid.uuid4())
            self.requests.append({'request_id':rid,'session_id':sid,'state':'running'})
            self.sessions[sid]={'cwd':body['cwd'],'transcript':[{'role':'user','text':body['prompt'],'timestamp_ms':int(time.time()*1000)}]}
            reply = {'ok':True,'turn_id':rid,'session_id':sid}
            if mid: self.accepted[mid] = reply
            if self.lose_ack:
                self.lose_ack = False
                raise Refused('simulated lost ACK')
            return reply
        if path=='/v1/requests': return {'requests':{} if self.malformed_registry else self.requests}
        if path.startswith('/v1/sessions/'):
            sid=path.split('/')[3].split('?')[0]
            return {'session':self.sessions.get(sid,{})}
        if path.endswith('/cancel'):
            if self.cancel_reply is not None: return self.cancel_reply
            rid=path.split('/')[3]
            row=next(r for r in self.requests if r['request_id']==rid)
            row['state']='cancelling'
            return {'ok':True,'request_id':rid,'state':'cancelling'}
        if path.endswith('/steer'): return {'ok':True,'steer_id':str(uuid.uuid4())}
        if path=='/v1/permissions': return {'permissions':self.permissions}
        raise AssertionError((method,path))


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.home=Path(self.temp.name)
        self.store=Store(self.home/'db')
        self.daemon=FakeDaemon()
        self.c=Controller(self.daemon,self.store,{'posting':str(self.home),'review':str(self.home)})

    def tearDown(self):
        self.store.db.close()
        self.temp.cleanup()

    def start(self, **overrides):
        args={'workspace':'posting','model':'claude','instruction':'Fix a fixture, not production','operation_key':'start-1'}
        args.update(overrides)
        return self.c.submit(args)

    def test_start_uses_only_daemon_with_bound_private_token(self):
        result=self.start()
        call=next(c for c in self.daemon.calls if c[1]=='/v1/agent/turns')
        body=call[2]
        self.assertEqual(body['model_id'],'claude')
        self.assertEqual(body['client_type'],'grokbot')
        self.assertNotIn('yolo',body)
        self.assertGreaterEqual(len(body['decision_token']),48)
        self.assertNotIn('token',result)
        self.assertNotIn(body['decision_token'],json.dumps(result))
        self.assertEqual(result['status'],'running')

    def test_identical_operation_never_replays_dispatch(self):
        a=self.start(); b=self.start()
        self.assertEqual(a,b)
        self.assertEqual(len(self.daemon.requests),1)
        with self.assertRaises(Refused): self.start(instruction='different instruction')
        self.assertEqual(len(self.daemon.requests),1)

    def test_dispatch_outcome_unknown_is_durable_hold(self):
        self.daemon.fail_start=True
        a=self.start(); b=self.start()
        self.assertEqual(a['status'],'unresolved')
        self.assertEqual(a['task_id'],b['task_id'])
        self.assertEqual(sum(p=='/v1/agent/turns' for _,p,_ in self.daemon.calls),1)
        # A different key may start another task when workspace sharing is allowed.
        # While the daemon stays unreachable the unresolved dispatch stays held.
        other=self.start(operation_key='new-key')
        self.assertEqual(other['status'],'unresolved')
        self.assertNotEqual(other['task_id'],a['task_id'])
        self.assertEqual(self.c.refresh(a['task_id'])['status'],'unresolved')
        self.assertEqual(len(self.daemon.requests),0)

    def test_lost_ack_is_recovered_by_refresh_without_a_second_turn(self):
        self.daemon.lose_ack=True
        a=self.start()
        self.assertEqual(a['status'],'unresolved')
        first=self.daemon.accepted[self.store.job(a['task_id'])['message_id']]
        refreshed=self.c.refresh(a['task_id'])
        self.assertEqual(refreshed['status'],'running')
        self.assertEqual(refreshed['request_id'],first['turn_id'])
        self.assertEqual(refreshed['session_id'],first['session_id'])
        self.assertEqual(len(self.daemon.requests),1)
        posts=[b for m,p,b in self.daemon.calls if p=='/v1/agent/turns']
        self.assertEqual(len(posts),2)
        self.assertEqual(posts[0],posts[1])
        self.assertIsNone(self.store.job(a['task_id'])['prompt'])
        # Running now: another refresh posts nothing more.
        self.c.refresh(a['task_id'])
        self.assertEqual(sum(p=='/v1/agent/turns' for _,p,_ in self.daemon.calls),2)

    def test_unresolved_task_stops_holding_capacity_once_recovered(self):
        c=Controller(self.daemon,self.store,{'posting':str(self.home)},allow_shared_workspace=False)
        self.daemon.lose_ack=True
        a=c.submit({'workspace':'posting','model':'claude','instruction':'one','operation_key':'k1'})
        self.assertEqual(a['status'],'unresolved')
        self.daemon.fail_start=True
        with self.assertRaises(Refused): c.submit({'workspace':'posting','model':'claude','instruction':'two','operation_key':'k2'})
        self.daemon.fail_start=False
        # The next dispatch first recovers the held one, which is a real running turn now.
        with self.assertRaises(Refused): c.submit({'workspace':'posting','model':'claude','instruction':'two','operation_key':'k3'})
        self.assertEqual(self.store.job(a['task_id'])['status'],'running')
        self.assertEqual(len(self.daemon.requests),1)

    def test_message_id_is_stable_per_dispatch_and_differs_between_followups(self):
        a=self.start()
        mid=self.store.job(a['task_id'])['message_id']
        self.assertEqual(str(uuid.UUID(mid)),mid)
        sent=[b for m,p,b in self.daemon.calls if p=='/v1/agent/turns'][0]['message_id']
        self.assertEqual(sent,mid)
        self.daemon.requests[0]['state']='completed'
        self.c.refresh(a['task_id'])
        self.c.submit({'task_id':a['task_id'],'instruction':'again','operation_key':'f1'},followup=True)
        self.assertNotEqual(self.store.job(a['task_id'])['message_id'],mid)

    def test_stored_non_uuid_message_id_is_replaced_before_redispatch(self):
        jid=str(uuid.uuid4())
        legacy='grokbot-'+'a'*32
        job={'id':jid,'workspace':'posting','model':'claude','session_id':None,'request_id':None,
             'token':'t','status':'dispatching','started':time.time(),'deadline':time.time()+600,
             'output':None,'last_error':None,'prompt_hash':'h','message_id':legacy,'prompt':'legacy dispatch'}
        self.store.reserve('legacy-key','digest',job,True)
        self.daemon.lose_ack=True
        self.c.refresh(jid)
        mid=self.store.job(jid)['message_id']
        self.assertNotEqual(mid,legacy)
        self.assertEqual(str(uuid.UUID(mid)),mid)
        refreshed=self.c.refresh(jid)
        posts=[b for m,p,b in self.daemon.calls if p=='/v1/agent/turns']
        self.assertEqual([b['message_id'] for b in posts],[mid,mid])
        self.assertEqual(refreshed['status'],'running')

    def test_daemon_refuses_a_message_id_that_is_not_a_uuid(self):
        with self.assertRaises(Refused):
            self.daemon.request('POST','/v1/agent/turns',{'prompt':'x','cwd':str(self.home),'message_id':'grokbot-'+'a'*32})

    def test_existing_database_gains_message_id_columns(self):
        import sqlite3
        path=self.home/'old'
        db=sqlite3.connect(path)
        db.execute('CREATE TABLE jobs (id TEXT PRIMARY KEY, workspace TEXT NOT NULL, model TEXT NOT NULL, session_id TEXT, request_id TEXT, token TEXT NOT NULL, status TEXT NOT NULL, started REAL NOT NULL, deadline REAL NOT NULL, output TEXT, last_error TEXT, prompt_hash TEXT)')
        db.execute("INSERT INTO jobs VALUES ('00000000-0000-4000-8000-000000000001','posting','claude',NULL,NULL,'t','dispatching',1,2,NULL,NULL,'h')")
        db.commit(); db.close()
        store=Store(path)
        jid='00000000-0000-4000-8000-000000000001'
        job=store.job(jid)
        self.assertEqual(job['status'],'unresolved')
        self.assertIsNone(job['message_id'])
        c=Controller(self.daemon,store,{'posting':str(self.home)})
        self.assertEqual(c.refresh(jid)['status'],'unresolved')
        self.assertEqual(self.daemon.requests,[])
        store.db.close()

    def test_restarted_dispatch_reservation_is_not_replayed(self):
        self.daemon.fail_start=True
        result=self.start()
        self.store.db.close()
        self.store=Store(self.home/'db')
        c=Controller(self.daemon,self.store,{'posting':str(self.home)})
        self.assertEqual(c.refresh(result['task_id'])['status'],'unresolved')
        # Killed between dispatch and ACK: the daemon accepted it; refresh recovers the same turn.
        self.daemon.fail_start=False
        self.daemon.lose_ack=True
        killed=c.submit({'workspace':'posting','model':'claude','instruction':'x','operation_key':'k9'})
        self.store.update(killed['task_id'],status='dispatching')
        self.store.db.close()
        self.store=Store(self.home/'db')
        c=Controller(self.daemon,self.store,{'posting':str(self.home)})
        self.assertEqual(self.store.job(killed['task_id'])['status'],'unresolved')
        self.assertEqual(c.refresh(killed['task_id'])['status'],'running')
        # One turn per task: the earlier held task is recovered by the same refresh path.
        self.assertEqual(len(self.daemon.requests),2)
        self.assertEqual(len({r['request_id'] for r in self.daemon.requests}),2)

    def test_models_filter_unready_and_explicit_grants(self):
        c=Controller(self.daemon,self.store,{'posting':str(self.home)},models=['glm'])
        self.assertEqual(c.models()['models'],[{'id':'glm','ready':True}])
        for model in ['unknown','unready']:
            with self.assertRaises(Refused): self.start(model=model)
        self.assertEqual(self.daemon.requests,[])

    def test_qualified_routes_are_authoritative_over_legacy_aliases(self):
        from unittest.mock import patch
        catalog={'models':[{'id':'ambiguous','ready':True}], 'routes':[{'id':'provider/model','model_id':'model','provider':'provider','ready':True}]}
        with patch.object(self.daemon,'request',return_value=catalog):
            self.assertEqual(self.c.models()['models'][0]['id'],'provider/model')
            self.assertEqual(self.c._model('provider/model'),'provider/model')
            with self.assertRaises(Refused): self.c._model('ambiguous')
        catalog['routes']=[]
        with patch.object(self.daemon,'request',return_value=catalog):
            self.assertEqual(self.c.models()['models'],[])

    def test_ungranted_workspace_rejected_before_dispatch(self):
        with self.assertRaises(Refused): self.start(workspace='sheets')
        self.assertEqual(self.daemon.requests,[])

    def test_unknown_task_never_accesses_daemon(self):
        for name in ['ocean_task_status','ocean_task_cancel','ocean_task_permissions']:
            with self.assertRaises(Refused): self.c.invoke(name,{'task_id':str(uuid.uuid4())})
        self.assertEqual(self.daemon.calls,[])

    def test_shared_workspace_allowed_by_default(self):
        first=self.start()
        second=self.start(operation_key='other')
        self.assertNotEqual(first['task_id'],second['task_id'])
        self.assertEqual(len(self.daemon.requests),2)

    def test_one_active_writer_per_workspace_when_sharing_disabled(self):
        self.c=Controller(self.daemon,self.store,{'posting':str(self.home),'review':str(self.home)},allow_shared_workspace=False)
        self.start()
        with self.assertRaises(Refused): self.start(operation_key='other')
        self.assertEqual(len(self.daemon.requests),1)

    def test_resume_changes_model_and_retains_session(self):
        first=self.start()
        self.daemon.requests[0]['state']='completed'
        self.daemon.sessions[first['session_id']]['transcript'].append({'role':'assistant','text':'first result'})
        status=self.c.refresh(first['task_id'])
        self.assertEqual(status['output'],'first result')
        args={'task_id':first['task_id'],'model':'glm','instruction':'review that commit','operation_key':'review-1'}
        result=self.c.submit(args,True)
        self.assertEqual(result['session_id'],first['session_id'])
        self.assertEqual(result['model'],'glm')
        self.assertIsNone(result['output'])
        self.assertEqual(self.c.submit(args,True),result)
        self.assertEqual(len(self.daemon.requests),2)
        self.assertNotEqual(self.daemon.calls[-1][2]['decision_token'],self.daemon.calls[1][2]['decision_token'])

    def test_no_earlier_turn_output_as_latest_result(self):
        result=self.start()
        self.daemon.sessions[result['session_id']]['transcript']=[{'role':'assistant','text':'old answer'},{'role':'user','text':'new question'}]
        self.daemon.requests[0]['state']='completed'
        self.assertIsNone(self.c.refresh(result['task_id'])['output'])

    def test_runtime_note_after_the_prompt_does_not_hide_the_result(self):
        result=self.start()
        self.daemon.sessions[result['session_id']]['transcript']+=[{'role':'tool','text':'ok'},{'role':'user','text':'','timestamp_ms':1},{'role':'assistant','text':'our answer'}]
        self.daemon.requests[0]['state']='completed'
        self.assertEqual(self.c.refresh(result['task_id'])['output'],'our answer')

    def test_malformed_registry_retains_slot(self):
        result=self.start()
        self.daemon.malformed_registry=True
        with self.assertRaises(Refused): self.c.refresh(result['task_id'])
        self.assertEqual(self.store.job(result['task_id'])['status'],'running')

    def test_missing_request_settles_lost_after_grace(self):
        result=self.start()
        self.daemon.requests=[]
        self.store.update(result['task_id'],started=time.time()-20)
        self.assertEqual(self.c.refresh(result['task_id'])['status'],'lost')

    def test_request_session_mismatch_refuses_observation(self):
        result=self.start()
        self.daemon.requests[0]['session_id']=str(uuid.uuid4())
        with self.assertRaises(Refused): self.c.refresh(result['task_id'])
        self.assertEqual(self.store.job(result['task_id'])['status'],'running')

    def test_strict_cancel_ack_and_no_cancelling_retry(self):
        result=self.start()
        self.daemon.cancel_reply={'ok':True,'request_id':str(uuid.uuid4()),'state':'cancelling'}
        with self.assertRaises(Refused): self.c.cancel(result['task_id'])
        self.assertEqual(self.store.job(result['task_id'])['status'],'running')
        self.daemon.cancel_reply=None
        self.assertEqual(self.c.cancel(result['task_id'])['status'],'cancelling')
        self.c.cancel(result['task_id'])
        self.assertEqual(sum(p.endswith('/cancel') for _,p,_ in self.daemon.calls),2)

    def test_cancel_false_never_asserts_cancelled(self):
        result=self.start()
        self.daemon.cancel_reply={'ok':False,'request_id':result['request_id'],'state':'errored'}
        self.assertEqual(self.c.cancel(result['task_id'])['status'],'running')

    def test_steer_acceptance_not_consumption_and_no_retry(self):
        result=self.start()
        args={'task_id':result['task_id'],'instruction':'focus the regression','operation_key':'steer-1'}
        a=self.c.steer(args);b=self.c.steer(args)
        self.assertFalse(a['consumed'])
        self.assertEqual(a,b)
        self.assertEqual(sum(p.endswith('/steer') for _,p,_ in self.daemon.calls),1)

    def test_permissions_filtered_and_no_remote_decide_tool(self):
        result=self.start()
        self.daemon.permissions=[{'permission_id':'wanted','tool':'bash','request_id':result['request_id'],'session_id':result['session_id']},
                                 {'permission_id':'other','tool':'bash','request_id':'other','session_id':'other'}]
        self.assertEqual(self.c.permissions(result['task_id'])['permissions'],[{'permission_id':'wanted','tool':'bash'}])
        self.assertFalse(any('decide' in t['name'] or 'approve' in t['name'] for t in tools()))

    def test_input_limits_and_timeout(self):
        for overrides in [{'timeout_seconds':True},{'timeout_seconds':29},{'instruction':'x'*12001},{'operation_key':'bad key'}]:
            with self.assertRaises(Refused): self.start(**overrides)
        self.assertEqual(self.daemon.requests,[])

    def test_controller_agent_resolves_before_dispatch(self):
        c=Controller(self.daemon,self.store,{'posting':str(self.home)},agent='controller')
        c.submit({'workspace':'posting','model':'claude','instruction':'task','operation_key':'one'})
        paths=[p for _,p,_ in self.daemon.calls]
        self.assertLess(paths.index('/v1/agents/controller'),paths.index('/v1/agent/turns'))

    def test_workspace_alias_does_not_bypass_single_writer(self):
        self.c=Controller(self.daemon,self.store,{'posting':str(self.home),'review':str(self.home)},allow_shared_workspace=False)
        self.start()
        with self.assertRaises(Refused): self.start(workspace='review',operation_key='alias-attack')
        self.assertEqual(len(self.daemon.requests),1)

    def test_attach_existing_session_only_within_explicit_grants(self):
        sid=str(uuid.uuid4());rid=str(uuid.uuid4())
        self.daemon.sessions[sid]={'transcript':[]}
        args={'workspace':'posting','session_id':sid}
        with self.assertRaises(Refused): self.c.attach(args)
        self.daemon.cwd=str(self.home.resolve())
        self.daemon.requests=[{'request_id':rid,'session_id':sid,'state':'running'}]
        result=self.c.attach(args)
        self.assertEqual(result['request_id'],rid)
        self.assertEqual(result['session_id'],sid)
        self.assertEqual(self.store.job(result['task_id'])['token'],'')
        self.assertEqual(self.c.attach(args)['task_id'],result['task_id'])
        self.assertFalse(any(p=='/v1/agent/turns' for _,p,_ in self.daemon.calls))

    def test_elapsed_ceiling_requests_cancellation_but_does_not_claim_terminal(self):
        from unittest.mock import patch
        result=self.start()
        self.store.update(result['task_id'],deadline=time.time()-1)
        with patch.object(self.c.stopped,'wait',side_effect=[False,True]):
            self.c.watchdog()
        self.assertEqual(self.store.job(result['task_id'])['status'],'cancelling')

    def test_ack_persisted_before_receipt_failure_can_be_reobserved(self):
        import sqlite3
        from unittest.mock import patch
        with patch.object(self.store,'finish_operation',side_effect=sqlite3.OperationalError('synthetic disk error')):
            result=self.start()
        self.assertEqual(result['status'],'unresolved')
        self.assertTrue(self.store.job(result['task_id'])['request_id'])
        self.assertEqual(self.c.refresh(result['task_id'])['status'],'running')
        self.assertEqual(len(self.daemon.requests),1)

    def test_identical_old_prompt_cannot_supply_failed_new_turn_output(self):
        result=self.start()
        self.daemon.sessions[result['session_id']]['transcript']=[{'role':'user','text':'Fix a fixture, not production','timestamp_ms':0},{'role':'assistant','text':'old result'}]
        self.daemon.requests[0]['state']='errored'
        self.assertIsNone(self.c.refresh(result['task_id'])['output'])

    def test_foreign_followup_output_not_misattributed(self):
        result=self.start()
        self.daemon.sessions[result['session_id']]['transcript'] += [{'role':'assistant','text':'our answer'}, {'role':'user','text':'someone else'}, {'role':'assistant','text':'not our result'}]
        self.daemon.requests[0]['state']='completed'
        self.assertIsNone(self.c.refresh(result['task_id'])['output'])

    def test_session_moved_outside_grant_cannot_be_steered_or_cancelled(self):
        result=self.start()
        self.daemon.sessions[result['session_id']]['cwd']='/not-granted'
        with self.assertRaises(Refused): self.c.cancel(result['task_id'])
        with self.assertRaises(Refused): self.c.steer({'task_id':result['task_id'],'instruction':'x','operation_key':'move'})
        self.assertFalse(any(p.endswith('/cancel') or p.endswith('/steer') for _,p,_ in self.daemon.calls))

    def test_unknown_arguments_refused_even_without_transport(self):
        with self.assertRaises(Refused): self.c.invoke('ocean_models',{'anything':'unexpected'})
        self.assertEqual(self.daemon.calls,[])

    def test_daemon_origin_restrictions(self):
        for url in ['https://127.0.0.1','http://localhost','http://example.com','http://u:p@127.0.0.1','http://127.0.0.1/path']:
            with self.assertRaises(Refused): Daemon(url)
        Daemon('http://127.0.0.1:4780')


class CustodyTests(unittest.TestCase):
    def test_second_writer_refuses_and_database_private(self):
        with tempfile.TemporaryDirectory() as root:
            with custody(root) as path:
                self.assertEqual(path.stat().st_mode & 0o777,0o600)
                with self.assertRaises(Refused):
                    with custody(root): pass
            with custody(root): pass

    def test_database_symlink_hardlink_and_public_root_refused(self):
        with tempfile.TemporaryDirectory() as root:
            home=Path(root)
            destination=home/'other';destination.write_text('untouched')
            db=home/'control.sqlite3';db.symlink_to(destination)
            with self.assertRaises(OSError):
                with custody(home): pass
            db.unlink();os.link(destination,db)
            with self.assertRaises(Refused):
                with custody(home): pass
            self.assertEqual(destination.read_text(),'untouched')
            db.unlink();home.chmod(0o755)
            with self.assertRaises(Refused):
                with custody(home): pass



def _git_repo(path, remote=None):
    path=Path(path)
    path.mkdir(parents=True, exist_ok=True)
    git=path/'.git'
    git.mkdir(exist_ok=True)
    if remote is not None:
        (git/'config').write_text('[remote "origin"]\n\turl = %s\n' % remote)
    return path


def _linked_worktree(main, dest, name='feature'):
    gitdir=main/'.git'/'worktrees'/name
    gitdir.mkdir(parents=True)
    (gitdir/'commondir').write_text('../..\n')
    dest=Path(dest)
    dest.mkdir(parents=True, exist_ok=True)
    (dest/'.git').write_text('gitdir: %s\n' % gitdir)
    return dest


class WorkspaceRootTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.home=Path(self.temp.name)
        self.store=Store(self.home/'db')
        self.daemon=FakeDaemon()

    def tearDown(self):
        self.store.db.close()
        self.temp.cleanup()

    def test_roots_discover_nested_git_repos_and_skip_dotdirs(self):
        dev=_git_repo(self.home/'dev'/'harbor')
        nested=_git_repo(self.home/'dev'/'oceanwork'/'north-star')
        _git_repo(self.home/'dev'/'.hidden'/'secret')
        (self.home/'dev'/'node_modules'/'pkg').mkdir(parents=True)
        _git_repo(self.home/'dev'/'node_modules'/'pkg')
        c=Controller(self.daemon,self.store,{},workspace_roots={'dev':str(self.home/'dev')})
        self.assertEqual(c.workspaces['harbor'],str(dev.resolve()))
        self.assertEqual(c.workspaces['oceanwork/north-star'],str(nested.resolve()))
        self.assertNotIn('secret',c.workspaces)
        self.assertFalse(any('node_modules' in name or 'hidden' in name for name in c.workspaces))
        self.assertEqual(c.invoke('ocean_workspaces',{})['workspaces'],sorted(c.workspaces))

    def test_symlink_escape_is_not_granted(self):
        root=self.home/'root';root.mkdir()
        outside=_git_repo(self.home/'outside')
        escape=root/'escape'
        escape.symlink_to(outside)
        _git_repo(root/'safe')
        c=Controller(self.daemon,self.store,{},workspace_roots={'root':str(root)})
        self.assertIn('safe',c.workspaces)
        self.assertFalse(any(Path(path).resolve()==outside.resolve() for path in c.workspaces.values()))

    def test_explicit_grant_keeps_name_when_also_under_a_root(self):
        harbor=_git_repo(self.home/'dev'/'harbor')
        c=Controller(self.daemon,self.store,{'harbor':str(harbor)},workspace_roots={'dev':str(self.home/'dev')})
        self.assertEqual(c.workspaces['harbor'],str(harbor.resolve()))
        self.assertEqual(list(c.workspaces),['harbor'])

    def test_name_collision_across_roots_is_prefixed(self):
        a=_git_repo(self.home/'one'/'app')
        b=_git_repo(self.home/'two'/'app')
        c=Controller(self.daemon,self.store,{},workspace_roots={'one':str(self.home/'one'),'two':str(self.home/'two')})
        self.assertEqual(c.workspaces['one/app'],str(a.resolve()))
        self.assertEqual(c.workspaces['two/app'],str(b.resolve()))
        self.assertNotIn('app',c.workspaces)

    def test_unambiguous_bare_names_are_kept(self):
        harbor=_git_repo(self.home/'dev'/'harbor')
        ship=_git_repo(self.home/'rest'/'shipstream')
        c=Controller(self.daemon,self.store,{},workspace_roots={'dev':str(self.home/'dev'),'home':str(self.home/'rest')})
        self.assertEqual(c.workspaces['harbor'],str(harbor.resolve()))
        self.assertEqual(c.workspaces['shipstream'],str(ship.resolve()))

    def test_root_that_is_itself_a_repo_is_granted(self):
        repo=_git_repo(self.home/'solo')
        c=Controller(self.daemon,self.store,{},workspace_roots={'solo':str(repo)})
        self.assertEqual(c.workspaces['solo'],str(repo.resolve()))

    def test_nested_roots_prefer_the_more_specific_root(self):
        home=self.home/'home';home.mkdir()
        dev=home/'dev';dev.mkdir()
        harbor=_git_repo(dev/'harbor')
        other=_git_repo(home/'clawd')
        c=Controller(self.daemon,self.store,{},workspace_roots={'home':str(home),'dev':str(dev)})
        self.assertEqual(c.workspaces['harbor'],str(harbor.resolve()))
        self.assertEqual(c.workspaces['clawd'],str(other.resolve()))
        self.assertNotIn('dev/harbor',c.workspaces)
        self.assertNotIn('home/dev/harbor',c.workspaces)

    def test_more_than_32_explicit_grants_are_accepted(self):
        grants={}
        for i in range(40):
            grants['ws%d'%i]=str(_git_repo(self.home/'w'/str(i)))
        c=Controller(self.daemon,self.store,grants)
        self.assertEqual(len(c.workspaces),40)

    def test_discovery_does_not_walk_into_a_repo_before_siblings(self):
        first=_git_repo(self.home/'root'/'alpha-monorepo')
        deep=first
        for i in range(20):
            deep=deep/'src'/('c%d'%i)
            deep.mkdir(parents=True)
        sibling=_git_repo(self.home/'root'/'zebra')
        c=Controller(self.daemon,self.store,{},workspace_roots={'root':str(self.home/'root')})
        self.assertEqual(set(c.workspaces),{'alpha-monorepo','zebra'})
        self.assertEqual(c.workspaces['zebra'],str(sibling.resolve()))

    def test_discovery_skips_bundle_directories_and_caps_depth(self):
        visible=_git_repo(self.home/'root'/'harbor')
        buried=self.home/'root'
        for i in range(10):
            buried=buried/'layer'
        _git_repo(buried/'too-deep')
        _git_repo(self.home/'root'/'Demo.app'/'Contents'/'hidden-repo')
        _git_repo(self.home/'root'/'song.logicx'/'Media'/'project')
        c=Controller(self.daemon,self.store,{},workspace_roots={'root':str(self.home/'root')})
        self.assertEqual(c.workspaces['harbor'],str(visible.resolve()))
        self.assertFalse(any('too-deep' in name or 'hidden-repo' in name or 'project' in name for name in c.workspaces))

    def test_discovery_respects_workspace_cap(self):
        for i in range(5):
            _git_repo(self.home/'dev'/('r%d'%i))
        c=Controller(self.daemon,self.store,{},workspace_roots={'dev':str(self.home/'dev')},max_workspaces=3)
        self.assertEqual(len(c.workspaces),3)


class ConcurrencyLimitTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.home=Path(self.temp.name)
        self.store=Store(self.home/'db')
        self.daemon=FakeDaemon()

    def tearDown(self):
        self.store.db.close()
        self.temp.cleanup()

    def _controller(self, **kwargs):
        return Controller(self.daemon,self.store,{'posting':str(self.home)},**kwargs)

    def test_max_active_tasks_is_enforced(self):
        c=self._controller(max_active_tasks=2,allow_shared_workspace=True)
        c.submit({'workspace':'posting','model':'claude','instruction':'one','operation_key':'a'})
        c.submit({'workspace':'posting','model':'claude','instruction':'two','operation_key':'b'})
        with self.assertRaises(Refused):
            c.submit({'workspace':'posting','model':'claude','instruction':'three','operation_key':'c'})
        self.assertEqual(len(self.daemon.requests),2)

    def test_retention_limits_are_configurable(self):
        self.store.db.close()
        self.store=Store(self.home/'db2',max_tasks=1,max_operations=10)
        c=self._controller()
        c.submit({'workspace':'posting','model':'claude','instruction':'one','operation_key':'a'})
        self.daemon.requests[0]['state']='completed'
        c.refresh(c.store.jobs()[0]['id'])
        with self.assertRaises(Refused):
            c.submit({'workspace':'posting','model':'claude','instruction':'two','operation_key':'b'})



class GitHubDiscoveryTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.home=Path(self.temp.name)
        self.store=Store(self.home/'db')
        self.daemon=FakeDaemon()

    def tearDown(self):
        self.store.db.close()
        self.temp.cleanup()

    def _controller(self, roots, catalog, grants=None):
        return Controller(self.daemon,self.store,grants or {},workspace_roots=roots,
                          github_discovery=True,github_catalog=catalog)

    def test_parse_github_remote_shapes_and_strips_userinfo(self):
        from control import parse_github_remote
        self.assertEqual(parse_github_remote('git@github.com:KINGMAKER-SYSTEMS/ocean.git'),'kingmaker-systems/ocean')
        self.assertEqual(parse_github_remote('https://github.com/Risingtides-dev/harbor'),'risingtides-dev/harbor')
        self.assertEqual(parse_github_remote('https://x-access-token:ghs_secret@github.com/acme/app.git'),'acme/app')
        self.assertEqual(parse_github_remote('ssh://git@github.com/acme/app.git'),'acme/app')
        self.assertEqual(parse_github_remote('git://github.com/acme/app.git'),'acme/app')
        self.assertIsNone(parse_github_remote('https://gitlab.com/acme/app.git'))
        self.assertIsNone(parse_github_remote('not a url'))

    def test_only_matching_github_checkouts_are_granted(self):
        harbor=_git_repo(self.home/'dev'/'harbor', 'git@github.com:KINGMAKER-SYSTEMS/harbor.git')
        _git_repo(self.home/'dev'/'scratch', 'git@github.com:someone/scratch.git')
        _git_repo(self.home/'dev'/'local-only')
        c=self._controller({'dev':str(self.home/'dev')}, {'kingmaker-systems/harbor'})
        self.assertEqual(set(c.workspaces), {'harbor'})
        self.assertEqual(c.workspaces['harbor'], str(harbor.resolve()))

    def test_owner_prefix_when_repo_names_collide(self):
        a=_git_repo(self.home/'dev'/'one', 'https://github.com/risingtides-dev/harbor.git')
        b=_git_repo(self.home/'dev'/'two', 'https://github.com/kingmaker-systems/harbor.git')
        c=self._controller({'dev':str(self.home/'dev')},
                           {'risingtides-dev/harbor','kingmaker-systems/harbor'})
        self.assertEqual(c.workspaces['risingtides-dev/harbor'], str(a.resolve()))
        self.assertEqual(c.workspaces['kingmaker-systems/harbor'], str(b.resolve()))
        self.assertNotIn('harbor', c.workspaces)

    def test_worktrees_get_a_suffix_and_main_keeps_the_bare_name(self):
        main=_git_repo(self.home/'dev'/'ocean', 'git@github.com:KINGMAKER-SYSTEMS/ocean.git')
        extra=_linked_worktree(main, self.home/'worktrees'/'grokbot-github')
        roots={'dev':str(self.home/'dev'),'worktrees':str(self.home/'worktrees')}
        c=self._controller(roots, {'kingmaker-systems/ocean'})
        self.assertEqual(c.workspaces['ocean'], str(main.resolve()))
        self.assertEqual(c.workspaces['ocean/grokbot-github'], str(extra.resolve()))

    def test_explicit_grant_without_a_matching_remote_is_dropped(self):
        stray=_git_repo(self.home/'stray', 'git@github.com:other/stray.git')
        with self.assertRaises(Refused):
            self._controller({}, {'kingmaker-systems/ocean'}, grants={'stray':str(stray)})

    def test_desktop_documents_and_icloud_paths_are_not_scanned(self):
        visible=_git_repo(self.home/'dev'/'harbor', 'git@github.com:KINGMAKER-SYSTEMS/harbor.git')
        _git_repo(self.home/'Desktop'/'secret', 'git@github.com:KINGMAKER-SYSTEMS/secret.git')
        _git_repo(self.home/'Documents'/'notes', 'git@github.com:KINGMAKER-SYSTEMS/notes.git')
        icloud=self.home/'Library'/'Mobile Documents'/'com~apple~CloudDocs'/'cloud-repo'
        _git_repo(icloud, 'git@github.com:KINGMAKER-SYSTEMS/cloud-repo.git')
        # A configured Desktop root is itself skipped.
        catalog={'kingmaker-systems/harbor','kingmaker-systems/secret','kingmaker-systems/notes','kingmaker-systems/cloud-repo'}
        c=self._controller({
            'dev':str(self.home/'dev'),
            'home':str(self.home),
            'desktop':str(self.home/'Desktop'),
        }, catalog)
        self.assertEqual(set(c.workspaces), {'harbor'})
        self.assertEqual(c.workspaces['harbor'], str(visible.resolve()))

    def test_refresh_keeps_a_workspace_with_an_active_task(self):
        keep=_git_repo(self.home/'dev'/'harbor', 'git@github.com:KINGMAKER-SYSTEMS/harbor.git')
        drop=_git_repo(self.home/'dev'/'campaign', 'git@github.com:KINGMAKER-SYSTEMS/campaign.git')
        c=self._controller({'dev':str(self.home/'dev')},
                           {'kingmaker-systems/harbor','kingmaker-systems/campaign'})
        c.submit({'workspace':'campaign','model':'claude','instruction':'stay','operation_key':'k'})
        c._github_catalog={'kingmaker-systems/harbor'}
        refreshed=c.refresh_workspaces()
        self.assertEqual(c.workspaces['harbor'], str(keep.resolve()))
        self.assertEqual(c.workspaces['campaign'], str(drop.resolve()))
        self.assertIn('campaign', refreshed['workspaces'])

    def test_fetch_github_catalog_uses_gh_and_falls_back_to_cache(self):
        from control import fetch_github_catalog, load_github_cache
        bin_dir=self.home/'bin';bin_dir.mkdir()
        gh=bin_dir/'gh'
        gh.write_text('#!/bin/sh\nprintf \'[{"full_name":"KINGMAKER-SYSTEMS/ocean"}]\\n\'\n')
        gh.chmod(0o755)
        cache=self.home/'github-repos.json'
        catalog=fetch_github_catalog(cache, str(gh))
        self.assertEqual(catalog, {'kingmaker-systems/ocean'})
        self.assertEqual(load_github_cache(cache), {'kingmaker-systems/ocean'})
        gh.write_text('#!/bin/sh\necho fail >&2\nexit 1\n')
        catalog=fetch_github_catalog(cache, str(gh))
        self.assertEqual(catalog, {'kingmaker-systems/ocean'})



if __name__=='__main__': unittest.main()
