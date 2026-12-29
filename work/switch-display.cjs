// 对已建立的 B 会话验证 display_state 下发，并实际切换到另一台显示器再切回。
// 用法: node work/switch-display.cjs [cdpPort=9332]
const http = require('http');
const fs = require('fs');
const path = require('path');
const port = Number(process.argv[2] || 9332);
const SHOT = path.join(__dirname, 'display-switch.png');

function getJSON(p) {
  return new Promise((resolve, reject) => {
    http.get({ host: '127.0.0.1', port, path: p, timeout: 3000 }, (res) => {
      let d = ''; res.on('data', (c) => (d += c));
      res.on('end', () => resolve(JSON.parse(d)));
    }).on('error', reject);
  });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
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

const READ = `JSON.stringify({
  rowHidden: document.querySelector('#session-display-row')?.hidden,
  options: Array.from(document.querySelectorAll('#session-display option')).map(o => ({ value: o.value, text: o.textContent })),
  selected: document.querySelector('#session-display')?.value || '',
  resOptions: document.querySelectorAll('#session-resolution option').length,
  resHint: document.querySelector('#resolution-hint')?.textContent || '',
  vw: document.querySelector('#screen')?.videoWidth || 0,
  vh: document.querySelector('#screen')?.videoHeight || 0,
  stats: document.querySelector('#session-stats')?.textContent || ''
})`;

async function readState(c) {
  const r = await c.send('Runtime.evaluate', { expression: READ, returnByValue: true });
  return JSON.parse(r.result.value);
}
async function selectDisplay(c, key) {
  const expr = `(() => {
    const s = document.querySelector('#session-display');
    s.value = ${JSON.stringify(key)};
    s.dispatchEvent(new Event('change', { bubbles: true }));
    return s.value;
  })()`;
  await c.send('Runtime.evaluate', { expression: expr, returnByValue: true });
}
async function waitSelected(c, key, timeoutMs) {
  const t0 = Date.now();
  let last = null;
  while (Date.now() - t0 < timeoutMs) {
    last = await readState(c);
    if (last.selected === key) return last;
    await sleep(1000);
  }
  return last;
}

(async () => {
  const pages = await getJSON('/json/list');
  const target = pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
  if (!target) { console.error('未找到 session.html 目标，请先运行 e2e-session.cjs 建连'); process.exit(2); }
  const c = await cdp(target.webSocketDebuggerUrl);
  await c.send('Runtime.enable');

  console.log('[1/4] 等待被控端 display_state 下发（最多 15s）...');
  let state = null;
  const t0 = Date.now();
  while (Date.now() - t0 < 15000) {
    state = await readState(c);
    if (state.options.length > 0) break;
    await sleep(1000);
  }
  console.log('  初始状态:', JSON.stringify(state, null, 2));
  if (!state.options.length) {
    console.log('RESULT: FAIL — 未收到 display_state（确认被控端开关已开且为重连后的新会话）');
    process.exit(3);
  }

  const original = state.selected || state.options[0].value;
  const other = state.options.find((o) => o.value !== original);
  let switchOk = 'SKIP（仅一个显示器）';
  if (other) {
    console.log(`[2/4] 切换到另一台显示器: ${other.text} (${other.value}) ...`);
    await selectDisplay(c, other.value);
    const after = await waitSelected(c, other.value, 16000);
    console.log('  切换后:', JSON.stringify({ selected: after.selected, vw: after.vw, vh: after.vh, stats: after.stats.slice(0, 120) }));
    switchOk = after.selected === other.value ? 'PASS' : 'TIMEOUT';

    console.log('[3/4] 切回原显示器 ...');
    await selectDisplay(c, original);
    const back = await waitSelected(c, original, 16000);
    console.log('  切回后:', JSON.stringify({ selected: back.selected, vw: back.vw, vh: back.vh }));
  } else {
    console.log('[2-3/4] 只有一个显示器，跳过实际切换');
  }

  console.log('[4/4] 展开显示菜单并截图 ...');
  await c.send('Runtime.evaluate', { expression: `document.querySelector('#display-menu-button')?.click(); true`, returnByValue: true });
  await sleep(900);
  const shot = await c.send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(SHOT, Buffer.from(shot.data, 'base64'));
  console.log('截图:', SHOT, fs.statSync(SHOT).length, 'bytes');
  c.close();
  console.log('\n===== 汇总 =====');
  console.log('display_state 下发: PASS（' + state.options.length + ' 台显示器，分辨率选项 ' + state.resOptions + ' 个）');
  console.log('远程切屏:', switchOk);
  process.exit(switchOk === 'TIMEOUT' ? 5 : 0);
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
