"""Bounded stateless MCP JSON transport, behind an operator-owned HTTPS proxy."""
import hmac
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import socket

MAX_BODY = 128 * 1024
MAX_RESULT = 1024 * 1024
PROTOCOLS = {'2024-11-05', '2025-03-26', '2025-06-18', '2025-11-25'}


def unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate')
        result[key] = value
    return result


def reject_constant(_):
    raise ValueError('nonfinite')


def make_server(host, port, token, tools, invoke):
    if host != '127.0.0.1' or not isinstance(token, str) or not 32 <= len(token) <= 256 or not token.isascii():
        raise ValueError('use loopback and a strong gateway token')
    catalog = {t['name']: t for t in tools}

    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        server_version = 'OceanControl'
        sys_version = ''

        def setup(self):
            super().setup()
            self.connection.settimeout(5)

        def log_message(self, *args):
            pass  # Never log URLs, headers, bodies, errors or tokens.

        def send_error(self, code, message=None, explain=None):
            self.reply(code, {'error': 'request_refused'})

        def reply(self, code, payload):
            data = json.dumps(payload, separators=(',', ':'), allow_nan=False).encode() if payload is not None else b''
            self.send_response(code)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.send_header('Connection', 'close')
            self.end_headers()
            if data:
                self.wfile.write(data)
            self.close_connection = True

        def safe_host(self):
            hosts = self.headers.get_all('Host', [])
            return len(hosts) == 1 and hosts[0] in {f'127.0.0.1:{self.server.server_port}', f'localhost:{self.server.server_port}'}

        def authorized(self):
            values = self.headers.get_all('Authorization', [])
            return len(values)==1 and hmac.compare_digest(values[0].encode(), ('Bearer '+token).encode())

        def do_GET(self):
            if self.path != '/health' or not self.safe_host():
                self.reply(404, {'error':'not_found'})
            else:
                self.reply(200, {'ok':True})

        def do_POST(self):
            try:
                self.handle_rpc()
            except (OSError, TimeoutError, ValueError, RecursionError):
                try: self.reply(400, {'error':'invalid_request'})
                except (OSError, TimeoutError): pass

        def handle_rpc(self):
            if not self.safe_host() or self.headers.get_all('Origin') or self.headers.get_all('Cookie'):
                self.reply(403, {'error':'request_refused'});return
            if not self.authorized():
                self.reply(401, {'error':'unauthorized'});return
            if self.path != '/mcp':
                self.reply(404, {'error':'not_found'});return
            lengths = self.headers.get_all('Content-Length', [])
            if self.headers.get_all('Transfer-Encoding') or len(lengths)!=1 or not lengths[0].isascii() or not lengths[0].isdecimal():
                self.reply(400, {'error':'invalid_length'});return
            size = int(lengths[0])
            if not 0 < size <= MAX_BODY:
                self.reply(413, {'error':'request_too_large'});return
            if self.headers.get_content_type() != 'application/json':
                self.reply(415, {'error':'json_required'});return
            raw = self.rfile.read(size)
            if len(raw)!=size: raise ValueError('short body')
            msg = json.loads(raw.decode('utf-8'), object_pairs_hook=unique, parse_constant=reject_constant)
            if not isinstance(msg,dict) or msg.get('jsonrpc')!='2.0' or not isinstance(msg.get('method'),str):
                self.reply(400, {'error':'invalid_jsonrpc'});return
            if set(msg)-{'jsonrpc','id','method','params'}:
                self.reply(400, {'error':'invalid_jsonrpc'});return
            rid = msg.get('id')
            if rid is not None and (type(rid) not in (str,int) or (isinstance(rid,str) and len(rid)>200)):
                self.reply(400, {'error':'invalid_id'});return
            method = msg['method']
            if 'id' not in msg:
                if method=='notifications/initialized': self.reply(202,None)
                else: self.reply(400,{'error':'unsupported_notification'})
                return
            params = msg.get('params',{})
            if not isinstance(params,dict): raise ValueError('params')
            if method=='initialize':
                requested=params.get('protocolVersion')
                version=requested if isinstance(requested,str) and requested in PROTOCOLS else '2025-03-26'
                result={'protocolVersion':version,'capabilities':{'tools':{}},'serverInfo':{'name':'ocean-control','version':'1.0.0'}}
            elif method=='ping': result={}
            elif method=='tools/list': result={'tools':tools}
            elif method=='tools/call':
                name=params.get('name');args=params.get('arguments',{})
                if not isinstance(name,str) or name not in catalog or not isinstance(args,dict):
                    self.rpc_error(rid,-32602,'Unknown tool or invalid arguments');return
                schema=catalog[name]['inputSchema']
                if set(args)-set(schema.get('properties',{})) or not set(schema.get('required',[])) <= set(args):
                    self.rpc_error(rid,-32602,'Invalid tool arguments');return
                try:
                    value=invoke(name,args)
                    body=json.dumps(value,separators=(',',':'),allow_nan=False)
                    if len(body.encode())>MAX_RESULT//2: raise ValueError('output limit')
                    result={'content':[{'type':'text','text':body}],'isError':False}
                except Exception:
                    # Never echo upstream errors or tool arguments into connector logs.
                    result={'content':[{'type':'text','text':'Ocean control refused or could not confirm this operation. Inspect task status before retrying; never resubmit an unknown dispatch with a new operation key.'}],'isError':True}
            else:
                self.rpc_error(rid,-32601,'Method not found');return
            envelope={'jsonrpc':'2.0','id':rid,'result':result}
            if len(json.dumps(envelope,allow_nan=False).encode())>MAX_RESULT:
                self.rpc_error(rid,-32603,'Tool output exceeds limit; inspect individual task status');return
            self.reply(200,envelope)

        def rpc_error(self,rid,code,message):
            self.reply(200,{'jsonrpc':'2.0','id':rid,'error':{'code':code,'message':message}})

    class Server(HTTPServer):
        request_queue_size = 16
        def get_request(self):
            conn,address=super().get_request()
            conn.settimeout(5)
            return conn,address
        def handle_error(self, request, client_address):
            pass
    # Deliberately one bounded in-flight request. No unbounded request threads.
    return Server((host,port),Handler)
