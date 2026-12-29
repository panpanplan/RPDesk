// 被控端连接提示条端到端回归：A 被控、B 主控，验证提示条窗口出现、来源设备/时长、
// 自动收起与悬停展开、以及二次确认结束会话后窗口关闭。
// 前置：两客户端分别以 CDP 9331/9332 启动，信令服务器在线（见 work/e2e-session.cjs）。
// 用法: node work/verify-host-bar.cjs
const http = require('http');
const fs = require('fs');
const path = require('path');

const A_PORT = Number(process.env.A_CDP || 9331);
const B_PORT = Number(process.env.B_CDP || 9332);
const SHOT = path.join(__dirname, 'host-bar-e2e.png');
const CODE_RE = /^[2-9A-HJ-NP-Z]{8}$/;

function getJSON(port, p) {
  return new Promise((resolve, reject) => {
    http.get({ host: '127.0.0.1', port, path: p, timeout: 3000 }, (res) => {
      let d = ''; res.on('data', (c) => (d += c));
      res.on('end', () => { try { resolve(JSON.parse(d)); } catch (e) { reject(e); } });
    }).on('error', reject).on('timeout', () => reject(new Error('http timeout')));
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
      if (m.id && pending.has(m.id)) {
        const p = pending.get(m.id); pending.delete(m.id);
        m.error ? p.reject(new Error(JSON.stringify(m.error))) : p.resolve(m.result);
      }
    };
    ws.onerror = reject;
  });
}

async function evalJs(target, expression) {
  const c = await cdp(target.webSocketDebuggerUrl);
  try {
    const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  } finally { c.close(); }
}

async function mainPage(port) {
  const pages = await getJSON(port, '/json/list');
  return pages.find((p) => p.type === 'page' && (p.url.includes('tauri.localhost') || p.url.includes('localhost:5173')));
}

const READ_A = `JSON.stringify({
  id: (document.querySelector('#myid')?.textContent || '').replace(/\\D/g, ''),
  code: document.querySelector('#code')?.textContent?.trim() || ''
})`;
const SUBMIT = (id, code) => `(() => {
  const target = document.querySelector('#target');
  const secret = document.querySelector('#remotecode');
  const form = document.querySelector('#connect-form');
  target.value = ${JSON.stringify(id)};
  target.dispatchEvent(new Event('input', { bubbles: true }));
  secret.value = ${JSON.stringify(code)};
  secret.dispatchEvent(new Event('input', { bubbles: true }));
  form.requestSubmit();
  return true;
})()`;
const BAR_STATE = `JSON.stringify({
  href: location.href,
  subtitle: document.querySelector('#subtitle')?.textContent || '',
  pillTime: document.querySelector('#pill-time')?.textContent || '',
  barHidden: document.querySelector('#bar')?.hidden,
  pillHidden: document.querySelector('#pill')?.hidden,
  outer: [outerWidth, outerHeight],
  disconnect: document.querySelector('#disconnect-label')?.textContent || ''
})`;

(async () => {
  const aMain = await mainPage(A_PORT);
  const bMain = await mainPage(B_PORT);
  if (!aMain || !bMain) throw new Error(`未找到主页面 A=${!!aMain} B=${!!bMain}`);

  console.log('[1/5] 读取 A 识别码与验证码 ...');
  let aInfo = null;
  for (let i = 0; i < 20; i++) {
    aInfo = JSON.parse(await evalJs(aMain, READ_A));
    if (/^\d{9}$/.test(aInfo.id) && CODE_RE.test(aInfo.code)) break;
    await sleep(1000);
  }
  if (!/^\d{9}$/.test(aInfo.id) || !CODE_RE.test(aInfo.code)) throw new Error('A 识别码/验证码未就绪: ' + JSON.stringify(aInfo));
  console.log('  A =', JSON.stringify(aInfo));

  console.log('[2/5] B 提交连接，等待 A 出现提示条窗口 ...');
  await evalJs(bMain, SUBMIT(aInfo.id, aInfo.code));
  let bar = null;
  for (let i = 0; i < 60; i++) {
    const pages = await getJSON(A_PORT, '/json/list');
    bar = pages.find((p) => p.type === 'page' && p.url.includes('host-bar.html'));
    if (bar) break;
    await sleep(500);
  }
  if (!bar) {
    console.log('  A 页面:', (await getJSON(A_PORT, '/json/list')).filter((p) => p.type === 'page').map((p) => p.url));
    throw new Error('FAIL — 被控端未弹出连接提示条');
  }
  let state = JSON.parse(await evalJs(bar, BAR_STATE));
  console.log('  展开态 =', JSON.stringify(state));
  if (state.barHidden !== false || state.pillHidden !== true) throw new Error('FAIL — 初始未显示展开态提示条');
  if (!state.subtitle.includes('已连接')) throw new Error('FAIL — 缺少已连接时长');

  const c = await cdp(bar.webSocketDebuggerUrl);
  try {
    const shot = await c.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(SHOT, Buffer.from(shot.data, 'base64'));
    console.log('  截图 ->', SHOT);
  } catch (e) { console.log('  截图失败:', e.message); }
  c.close();

  console.log('[3/5] 验证自动收起 / 悬停展开 ...');
  await sleep(7000);
  state = JSON.parse(await evalJs(bar, BAR_STATE));
  console.log('  收起态 =', JSON.stringify(state));
  if (state.barHidden !== true || state.pillHidden !== false) {
    // 真实鼠标可能正悬停在窗口上：显式触发一次 mouseleave 再判定。
    await evalJs(bar, `document.documentElement.dispatchEvent(new MouseEvent('mouseleave'))`);
    await sleep(3200);
    state = JSON.parse(await evalJs(bar, BAR_STATE));
    console.log('  收起态(重试) =', JSON.stringify(state));
  }
  if (state.barHidden !== true || state.pillHidden !== false) throw new Error('FAIL — 未自动收起为胶囊');
  const pillShot = await cdp(bar.webSocketDebuggerUrl);
  try {
    const shot = await pillShot.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(path.join(__dirname, 'host-bar-pill-e2e.png'), Buffer.from(shot.data, 'base64'));
  } catch (e) { console.log('  胶囊截图失败:', e.message); }
  pillShot.close();
  await evalJs(bar, `document.documentElement.dispatchEvent(new MouseEvent('mouseenter'))`);
  await sleep(700);
  state = JSON.parse(await evalJs(bar, BAR_STATE));
  console.log('  悬停展开 =', JSON.stringify(state));
  if (state.barHidden !== false || state.pillHidden !== true) throw new Error('FAIL — 悬停未重新展开');
  if (state.outer[0] < state.outer[1] * 2) throw new Error('FAIL — 展开态原生窗口尺寸异常');

  console.log('[4/5] 二次确认结束被控会话 ...');
  await evalJs(bar, `document.querySelector('#disconnect').click(); true`);
  const armed = JSON.parse(await evalJs(bar, BAR_STATE));
  if (!armed.disconnect.includes('确认')) throw new Error('FAIL — 未进入二次确认');
  await evalJs(bar, `document.querySelector('#disconnect').click(); true`);
  let closed = false;
  for (let i = 0; i < 24; i++) {
    const pages = await getJSON(A_PORT, '/json/list');
    if (!pages.some((p) => p.type === 'page' && p.url.includes('host-bar.html'))) { closed = true; break; }
    await sleep(500);
  }
  if (!closed) throw new Error('FAIL — 结束后提示条窗口未关闭');

  console.log('[5/5] 校验 A 主窗口状态文案 ...');
  const hostStatus = await evalJs(aMain, `document.querySelector('#hoststatus')?.textContent || ''`);
  console.log('  hoststatus =', hostStatus);
  console.log('\n===== PASS：被控端提示条弹出 / 自动收起 / 悬停展开 / 结束会话 =====');
})().catch((e) => { console.error('VERIFY ERR:', e.message); process.exit(1); });
