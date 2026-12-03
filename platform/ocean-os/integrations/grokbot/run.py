#!/usr/bin/env python3
"""Local Grok Bot gateway setup and service. Never prints gateway credentials."""
import argparse
import json
import os
from pathlib import Path
import secrets
import signal
import sqlite3
import stat
import sys
import threading
import urllib.parse

from control import (
    DEFAULT_MAX_ACTIVE, DEFAULT_MAX_OPERATIONS, DEFAULT_MAX_TASKS, ROOT_NAME_RE,
    Controller, Daemon, Refused, Store, canonical, custody, identifier, text,
)
from transport import make_server


def private_read(path, limit=128*1024):
    fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    try:
        info=os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink!=1 or info.st_uid!=os.getuid() or info.st_mode & 0o077 or info.st_size>limit:
            raise Refused('unsafe private configuration')
        body=os.read(fd,limit+1)
        if len(body)>limit: raise Refused('configuration too large')
        return body
    finally: os.close(fd)


def write_new(path, body):
    fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600)
    with os.fdopen(fd,'wb') as f:
        f.write(body);f.flush();os.fsync(f.fileno())


CONFIG_KEYS={'schema_version','daemon','workspaces','agent','models','port','native_helper',
             'workspace_roots','max_active_tasks','allow_shared_workspace',
             'max_retained_tasks','max_retained_operations'}


def _optional_int(value, default, lo, hi):
    if value is None:
        return default
    if type(value) is not int or not lo<=value<=hi:
        raise Refused('invalid gateway configuration')
    return value


def _optional_bool(value, default):
    if value is None:
        return default
    if type(value) is not bool:
        raise Refused('invalid gateway configuration')
    return value


def config(root):
    from transport import unique, reject_constant
    result=json.loads(private_read(root/'config.json'),object_pairs_hook=unique,parse_constant=reject_constant)
    if not isinstance(result,dict) or set(result)-CONFIG_KEYS or result.get('schema_version')!=1:
        raise Refused('invalid gateway configuration')
    if type(result.get('port')) is not int or not 1024<=result['port']<=65535:
        raise Refused('invalid gateway port')
    if 'workspaces' in result and result['workspaces'] is not None and not isinstance(result['workspaces'],dict):
        raise Refused('invalid gateway configuration')
    roots=result.get('workspace_roots')
    if roots is not None:
        if not isinstance(roots,dict):
            raise Refused('invalid gateway configuration')
        for name,value in roots.items():
            if not isinstance(name,str) or not ROOT_NAME_RE.fullmatch(name) or not isinstance(value,str) or not Path(value).is_absolute():
                raise Refused('invalid gateway configuration')
    result['max_active_tasks']=_optional_int(result.get('max_active_tasks'),DEFAULT_MAX_ACTIVE,1,256)
    result['allow_shared_workspace']=_optional_bool(result.get('allow_shared_workspace'),True)
    result['max_retained_tasks']=_optional_int(result.get('max_retained_tasks'),DEFAULT_MAX_TASKS,1,100000)
    result['max_retained_operations']=_optional_int(result.get('max_retained_operations'),DEFAULT_MAX_OPERATIONS,1,1000000)
    token=private_read(root/'connector.token',1024).decode().strip()
    if len(token)<32 or not token.isascii() or any(c.isspace() for c in token):
        raise Refused('invalid connector credential')
    return result,token


def initialize(root,workspace_args,port,daemon,native_helper=None):
    workspaces={}
    for raw in workspace_args:
        name,sep,value=raw.partition('=')
        if not sep or name in workspaces: raise Refused('invalid workspace argument')
        workspaces[name]=value
    # Validate with no network, no state writes and no provider access.
    Controller(Daemon(daemon),None,workspaces,native_helper=native_helper)
    with custody(root):
        if (root/'config.json').exists() or (root/'connector.token').exists():
            raise Refused('existing gateway configuration preserved')
        body={'schema_version':1,'daemon':daemon,'workspaces':workspaces,'agent':None,'models':None,'port':port}
        if native_helper is not None: body['native_helper']=native_helper
        write_new(root/'connector.token',(secrets.token_urlsafe(48)+'\n').encode())
        write_new(root/'config.json',(json.dumps(body,indent=2)+'\n').encode())
    print('Gateway configuration prepared privately. No public listener, provider calls or permission-policy changes.')


def approve(root, args):
    settings,_=config(root)
    # Operator-local administration: read-only DB; never a second state writer.
    path=root/'control.sqlite3'
    private_read(path,16*1024*1024)
    uri=path.absolute().as_uri()+'?mode=ro'
    db=sqlite3.connect(uri,uri=True)
    db.row_factory=sqlite3.Row
    try: row=db.execute('SELECT * FROM jobs WHERE id=?',(identifier(args.task_id),)).fetchone()
    finally: db.close()
    if row is None or not row['token'] or not row['request_id']:
        raise Refused('no bound permission owner for this task')
    daemon=Daemon(settings['daemon'])
    rows=daemon.request('GET','/v1/permissions').get('permissions')
    if not isinstance(rows,list): raise Refused('invalid permission registry')
    permission=next((r for r in rows if isinstance(r,dict) and r.get('permission_id')==args.permission_id),None)
    if permission is None or permission.get('request_id')!=row['request_id'] or permission.get('session_id')!=row['session_id'] or permission.get('tool')!=args.expected_tool:
        raise Refused('permission tuple does not match daemon truth')
    pid=identifier(args.permission_id)
    reply=daemon.request('POST','/v1/permissions/'+pid+'/decision',{'permission_id':pid,'decision':args.decision,'decision_token':row['token']})
    if reply.get('ok') is not True: raise Refused('permission decision not acknowledged')
    print('Operator permission decision acknowledged.')


def serve(root):
    settings,token=config(root)
    with custody(root) as path:
        store=Store(path,settings['max_retained_tasks'],settings['max_retained_operations'])
        controller=Controller(Daemon(settings['daemon']),store,settings.get('workspaces') or {},settings.get('agent'),settings.get('models'),settings.get('native_helper'),
                              workspace_roots=settings.get('workspace_roots'),max_active_tasks=settings['max_active_tasks'],
                              allow_shared_workspace=settings['allow_shared_workspace'])
        from control import tools
        server=make_server('127.0.0.1',settings['port'],token,tools(native_enabled=controller.native_helper is not None),controller.invoke)
        worker=threading.Thread(target=controller.watchdog,daemon=False)
        worker.start()
        def stop(*_):
            controller.stopped.set()
            threading.Thread(target=server.shutdown,daemon=True).start()
        signal.signal(signal.SIGTERM,stop)
        signal.signal(signal.SIGINT,stop)
        print('Ocean control listening on numeric loopback only; inherits daemon permission policy.',flush=True)
        try: server.serve_forever(poll_interval=0.25)
        finally:
            controller.stopped.set()
            server.server_close()
            # The current bounded daemon read may finish before custody releases.
            worker.join()
            store.db.close()


def main(argv=None):
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--state-root',type=Path,default=Path.home()/'.local/state/ocean/grokbot')
    sub=p.add_subparsers(dest='action',required=True)
    init=sub.add_parser('init')
    init.add_argument('--workspace',action='append',required=True,help='name=/absolute/workspace')
    init.add_argument('--native-helper',help='Explicit installed native CLI adapter; opt-in')
    init.add_argument('--port',type=int,default=4792)
    init.add_argument('--daemon',default='http://127.0.0.1:4780')
    sub.add_parser('serve');sub.add_parser('check')
    approval=sub.add_parser('approve')
    approval.add_argument('--task-id',required=True)
    approval.add_argument('--permission-id',required=True)
    approval.add_argument('--expected-tool',required=True)
    approval.add_argument('--decision',choices=['allow','deny'],required=True)
    args=p.parse_args(argv)
    root=args.state_root.absolute()
    if args.action=='init':
        if not 1024<=args.port<=65535: raise Refused('invalid gateway port')
        initialize(root,args.workspace,args.port,args.daemon,args.native_helper)
    elif args.action=='serve': serve(root)
    elif args.action=='approve': approve(root,args)
    else:
        settings,_=config(root)
        controller=Controller(Daemon(settings['daemon']),None,settings.get('workspaces') or {},settings.get('agent'),settings.get('models'),settings.get('native_helper'),
                              workspace_roots=settings.get('workspace_roots'),max_active_tasks=settings['max_active_tasks'],
                              allow_shared_workspace=settings['allow_shared_workspace'])
        health=controller.daemon.request('GET','/health')
        if health.get('ok') is not True: raise Refused('daemon unhealthy')
        print(json.dumps({'ok':True,'ready_models':len(controller.models()['models']),'granted_workspaces':list(controller.workspaces),'permission_policy':'inherited','transport':'loopback; HTTPS proxy and Grok Bot pairing are separate'}))
    return 0


if __name__=='__main__':
    try: sys.exit(main())
    except (Refused,OSError,ValueError,sqlite3.Error,RecursionError):
        print('Gateway refused or failed; credentials and upstream diagnostics withheld.',file=sys.stderr)
        sys.exit(1)
