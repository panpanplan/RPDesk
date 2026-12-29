// 用法: node work/navblank.cjs [cdpPort=9332] [url=http://tauri.localhost/session.html]
const http = require('http');
const port = Number(process.argv[2] || 9332);
const targetUrl = process.argv[3] || 'http://tauri.localhost/session.html';

function getJSON(path) {
  return new Promise((resolve, reject) => {
    http.get({ host: '127.0.0.1', port, path, timeout: 3000 }, (res) => {
      let data = '';
      res.on('data', (c) => (data += c));
      res.on('end', () => { try { resolve(JSON.parse(data)); } catch (e) { reject(e); } });
    }).on('error', reject).on('timeout', () => reject(new Error('timeout')));
  });
}

function open(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let seq = 0;
  const pending = new Map();
  const events = [];
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const { resolve, reject } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? reject(new Error(JSON.stringify(m.error))) : resolve(m.result);
    } else if (m.method) {
      events.push(m);
    }
  };
  return new Promise((resolve, reject) => {
    ws.onopen = () => resolve({
      send(method, params = {}) {
        const id = ++seq;
        ws.send(JSON.stringify({ id, method, params }));
        return new Promise((res, rej) => pending.set(id, { resolve: res, reject: rej }));
      },
      events,
      close: () => ws.close(),
    });
    ws.onerror = reject;
  });
}

(async () => {
  const pages = await getJSON('/json/list');
  const blank = pages.find((p) => p.type === 'page' && p.url === 'about:blank')
    || pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
  if (!blank) {
    console.log('未找到 about:blank / session 页面。当前页面:');
    pages.filter((p) => p.type === 'page').forEach((p) => console.log(' -', p.url));
    process.exit(2);
  }
  console.log('目标页:', blank.url, blank.id);
  const cdp = await open(blank.webSocketDebuggerUrl);
  await cdp.send('Runtime.enable');
  await cdp.send('Page.enable');
  const nav = await cdp.send('Page.navigate', { url: targetUrl });
  console.log('Page.navigate =>', JSON.stringify(nav));
  await new Promise((r) => setTimeout(r, 3000));
  const expr = `JSON.stringify({
    href: location.href, title: document.title, ready: document.readyState,
    tauri: !!window.__TAURI__,
    bodyLen: document.body ? document.body.innerText.length : 0,
    text: document.body ? document.body.innerText.slice(0, 300) : '',
    stageHidden: document.querySelector('#session-stage') ? document.querySelector('#session-stage').hidden : 'NO_STAGE',
    overlayTitle: document.querySelector('#overlay-title') ? document.querySelector('#overlay-title').textContent : null,
    status: document.querySelector('#viewerstatus') ? document.querySelector('#viewerstatus').textContent : null
  })`;
  const r = await cdp.send('Runtime.evaluate', { expression: expr, returnByValue: true });
  console.log('页面状态:', r.result.value);
  const errs = cdp.events
    .filter((e) => e.method === 'Runtime.exceptionThrown' || e.method === 'Log.entryAdded' || e.method === 'Runtime.consoleAPICalled')
    .map((e) => {
      if (e.method === 'Runtime.exceptionThrown') return 'EXC: ' + (e.params.exceptionDetails.exception?.description || e.params.exceptionDetails.text);
      if (e.method === 'Log.entryAdded') return 'LOG[' + e.params.entry.level + ']: ' + e.params.entry.text;
      return 'CONSOLE.' + e.params.type + ': ' + (e.params.args || []).map((a) => a.value ?? a.description ?? '').join(' ');
    });
  console.log('--- 控制台/异常 (' + errs.length + ') ---');
  errs.slice(-25).forEach((e) => console.log(e.slice(0, 500)));
  cdp.close();
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
