import http.client
import json
import socket
import threading
import unittest

from transport import make_server, MAX_BODY, MAX_RESULT

TOKEN='synthetic-fixture-token-not-a-credential-123456'
TOOLS=[{'name':'fixture','inputSchema':{'type':'object','properties':{'value':{'type':'string'}},'required':['value'],'additionalProperties':False}}]


class TransportTests(unittest.TestCase):
    def setUp(self):
        self.calls=[]
        def invoke(name,args):
            self.calls.append((name,args))
            if args['value']=='fail': raise RuntimeError('synthetic-sensitive-error')
            if args['value']=='huge': return {'out':'x'*MAX_RESULT}
            return {'ok':True}
        self.server=make_server('127.0.0.1',0,TOKEN,TOOLS,invoke)
        self.thread=threading.Thread(target=self.server.serve_forever,daemon=True)
        self.thread.start()
        self.port=self.server.server_port

    def tearDown(self):
        self.server.shutdown();self.server.server_close();self.thread.join(timeout=2)

    def post(self,payload,**headers):
        conn=http.client.HTTPConnection('127.0.0.1',self.port,timeout=3)
        h={'Content-Type':'application/json','Authorization':'Bearer '+TOKEN};h.update(headers)
        body=payload if isinstance(payload,bytes) else json.dumps(payload).encode()
        conn.request('POST','/mcp',body,h)
        response=conn.getresponse();raw=response.read();code=response.status
        conn.close()
        return code,json.loads(raw) if raw else None

    def test_initialize_discover_and_call_real_http(self):
        code,r=self.post({'jsonrpc':'2.0','id':1,'method':'initialize','params':{'protocolVersion':'2025-03-26'}})
        self.assertEqual(code,200);self.assertEqual(r['result']['protocolVersion'],'2025-03-26')
        code,r=self.post({'jsonrpc':'2.0','method':'notifications/initialized'})
        self.assertEqual(code,202);self.assertIsNone(r)
        _,r=self.post({'jsonrpc':'2.0','id':2,'method':'tools/list'})
        self.assertEqual(r['result']['tools'],TOOLS)
        _,r=self.post({'jsonrpc':'2.0','id':3,'method':'tools/call','params':{'name':'fixture','arguments':{'value':'okay'}}})
        self.assertFalse(r['result']['isError']);self.assertEqual(len(self.calls),1)

    def test_authentication_required_before_dispatch(self):
        for auth in ['', 'Bearer wrong', 'Basic '+TOKEN]:
            code,_=self.post({'jsonrpc':'2.0','id':1,'method':'tools/list'},Authorization=auth)
            self.assertEqual(code,401)
        self.assertEqual(self.calls,[])

    def test_foreign_host_browser_origin_and_cookie_rejected(self):
        for headers in [{'Host':'foreign.example'},{'Origin':'http://127.0.0.1'},{'Cookie':'synthetic=1'}]:
            code,_=self.post({'jsonrpc':'2.0','id':1,'method':'tools/list'},**headers)
            self.assertEqual(code,403)

    def test_duplicate_json_nonfinite_batch_invalid_protocol_rejected(self):
        for raw in [b'{"jsonrpc":"2.0","id":1,"method":"ping","id":2}',b'{"jsonrpc":"2.0","id":NaN,"method":"ping"}',b'[]',b'{"method":"ping"}',b'\xff']:
            code,_=self.post(raw)
            self.assertEqual(code,400)
        self.assertEqual(self.calls,[])

    def test_unknown_tool_and_extra_arguments_never_invoke(self):
        for params in [{'name':'unknown','arguments':{}},{'name':[],'arguments':{}},{'name':'fixture','arguments':{'value':'x','extra':True}},{'name':'fixture','arguments':{}}]:
            _,r=self.post({'jsonrpc':'2.0','id':1,'method':'tools/call','params':params})
            self.assertEqual(r['error']['code'],-32602)
        self.assertEqual(self.calls,[])

    def test_errors_and_oversized_results_do_not_leak(self):
        for value in ['fail','huge']:
            _,r=self.post({'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'fixture','arguments':{'value':value}}})
            self.assertTrue(r['result']['isError'])
            self.assertNotIn('synthetic-sensitive-error',json.dumps(r))
            self.assertNotIn(TOKEN,json.dumps(r))

    def test_content_length_and_transfer_encoding_defenses(self):
        for extra in [b'Content-Length: 2\r\nContent-Length: 2\r\n',b'Transfer-Encoding: chunked\r\nContent-Length: 2\r\n']:
            with socket.create_connection(('127.0.0.1',self.port),timeout=3) as conn:
                conn.sendall(b'POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:'+str(self.port).encode()+b'\r\nAuthorization: Bearer '+TOKEN.encode()+b'\r\nContent-Type: application/json\r\n'+extra+b'\r\n{}')
                self.assertIn(b'400',conn.recv(4096).split(b'\r\n')[0])
        self.assertEqual(self.calls,[])

    def test_body_limit_rejects_before_reading(self):
        code,_=self.post(b'{}',**{'Content-Length':str(MAX_BODY+1)})
        self.assertEqual(code,413)

    def test_get_health_is_minimal_not_daemon_authority(self):
        conn=http.client.HTTPConnection('127.0.0.1',self.port,timeout=3)
        conn.request('GET','/health');response=conn.getresponse()
        self.assertEqual(json.loads(response.read()),{'ok':True});conn.close()

    def test_cannot_bind_public_or_use_short_token(self):
        for host,token in [('0.0.0.0',TOKEN),('localhost',TOKEN),('127.0.0.1','short')]:
            with self.assertRaises(ValueError): make_server(host,0,token,TOOLS,lambda *_: {})


if __name__=='__main__': unittest.main()
