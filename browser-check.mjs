import http from 'node:http';
import { readFileSync, mkdtempSync } from 'node:fs';
import { spawn } from 'node:child_process';
const dir = 'platform/ocean-os/crates/ocean-daemon/src/devices/';
let state = 'unknown';
const server = http.createServer((req, res) => {
  const path = req.url.split('?')[0];
  const json = (v) => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(v)); };
  res.setHeader('content-security-policy', "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'");
  if (path === '/connect') { res.setHeader('content-type', 'text/html'); return res.end(readFileSync(dir + 'connect.html')); }
  if (path === '/connect.js') { res.setHeader('content-type', 'text/javascript'); return res.end(readFileSync(dir + 'connect.js')); }
  if (path === '/v1/devices/self') return json({ ok: true, state });
  if (path === '/v1/devices/knock') { state = 'waiting'; return json({ ok: true, number: 47 }); }
  res.statusCode = 404; res.end();
}).listen(0, '127.0.0.1');
await new Promise((r) => server.once('listening', r));
const origin = `http://127.0.0.1:${server.address().port}`;
const profile = mkdtempSync('/tmp/chrome-');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function start() {
  const chrome = spawn('google-chrome', ['--headless=new', '--no-sandbox', '--disable-gpu', '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  const port = await new Promise((r) => { let t = ''; chrome.stderr.on('data', (d) => { t += d; const m = t.match(/127\.0\.0\.1:(\d+)\/devtools/); if (m) r(m[1]); }); });
  const tab = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === 'page');
  const ws = new WebSocket(tab.webSocketDebuggerUrl);
  await new Promise((r) => { ws.onopen = r; });
  let id = 0; const open = new Map();
  ws.onmessage = ({ data }) => { const m = JSON.parse(data); open.get(m.id)?.(m.result); };
  const send = (method, params = {}) => new Promise((r) => { open.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
  return {
    go: async (path) => { await send('Page.navigate', { url: origin + path }); await sleep(1500); },
    run: async (expression) => (await send('Runtime.evaluate', { expression, returnByValue: true })).result.value,
    history: async () => (await send('Page.getNavigationHistory')).entries.map((e) => e.url.replace(origin, '')),
    stop: async () => { const gone = new Promise((r) => chrome.once('exit', r)); await send('Browser.close').catch(() => {}); await gone; },
  };
}
const LOOK = `JSON.stringify({ url: location.pathname + location.hash, code: document.getElementById('code').value, shown: ['install','join','number'].filter((i) => !document.getElementById(i).hidden), number: document.getElementById('number').textContent, problem: document.getElementById('problem').textContent })`;
let c = await start();
await c.go('/connect#OLDC-2345'); console.log('first link   ', await c.run(LOOK));
await c.go('/connect#NEWC-2345'); console.log('second link  ', await c.run(LOOK), await c.history());
await c.run(`document.getElementById('connect').click()`); await sleep(1000); console.log('after the tap', await c.run(LOOK));
await sleep(3000); await c.stop();
c = await start(); await c.go('/connect'); console.log('restarted    ', await c.run(LOOK));
await c.run('localStorage.clear()'); await c.go('/connect?again'); console.log('storage gone ', await c.run(LOOK));
await c.stop(); server.close();
