// 验证被控端「设置 → 安全与隐私」中存在「允许远程切换屏幕」开关且状态正确。
// 用法: node work/verify-settings.cjs [cdpPort=9331]
const http = require('http');
const fs = require('fs');
const path = require('path');
const port = Number(process.argv[2] || 9331);
const SHOT = path.join(__dirname, 'switch-security.png');

function getJSON(p) {
  return new Promise((resolve, reject) => {
    http.get({ host: '127.0.0.1', port, path: p, timeout: 3000 }, (res) => {
      let d = ''; res.on('data', (c) => (d += c));
      res.on('end', () => resolve(JSON.parse(d)));
    }).on('error', reject);
  });
}
function cdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let seq = 0; const pending = new Map();
  return new Promise((resolve, reject) => {
    ws.onopen = () => resolve({
      send(method, params = {}) {
        const id = ++seq;
        ws.send(JSON.stringify({ id, method, params }));
        return new Promise((res, rej) => pending.set(id, { resolve: res, reject: rej }));
      },
      close: () => ws.close(),
    });
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.reject(new Error(JSON.stringify(m.error))) : p.resolve(m.result); }
    };
    ws.onerror = reject;
  });
}

const EXPR = `(async () => {
  const sleep = (ms) => new Promise(r => setTimeout(r, ms));
  document.querySelector('#nav-settings')?.click();
  await sleep(250);
  document.querySelector('.settings-nav-item[data-section="security"]')?.click();
  await sleep(350);
  const cb = document.querySelector('#remote-display-switch');
  const label = cb ? document.querySelector('label[for="remote-display-switch"]')?.textContent?.trim() : null;
  const status = document.querySelector('#remote-display-status')?.textContent?.trim() || null;
  return JSON.stringify({
    exists: !!cb,
    inSecurity: !!(cb && cb.closest('[data-panel="security"]')),
    inDisplayPanel: !!document.querySelector('[data-panel="display"] #remote-display-switch'),
    checked: cb ? cb.checked : null,
    disabled: cb ? cb.disabled : null,
    label, status,
    securityVisible: !document.querySelector('[data-panel="security"]')?.hidden,
  });
})()`;

(async () => {
  const pages = await getJSON('/json/list');
  const page = pages.find((p) => p.type === 'page' && /tauri\.localhost\/?($|\?)/.test(p.url));
  if (!page) { console.error('未找到主页面'); process.exit(2); }
  const c = await cdp(page.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  const r = await c.send('Runtime.evaluate', { expression: EXPR, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) { console.error('EVAL ERR', r.exceptionDetails.exception?.description || r.exceptionDetails.text); process.exit(3); }
  const state = JSON.parse(r.result.value);
  console.log('安全面板开关状态:', JSON.stringify(state, null, 2));
  const shot = await c.send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(SHOT, Buffer.from(shot.data, 'base64'));
  console.log('截图:', SHOT, fs.statSync(SHOT).length, 'bytes');
  c.close();
  const pass = state.exists && state.inSecurity && !state.inDisplayPanel && state.checked === true;
  console.log(pass ? 'RESULT: PASS（开关已在安全与隐私，且为开启）' : 'RESULT: CHECK（位置/状态与预期不符，见上）');
  process.exit(pass ? 0 : 4);
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
