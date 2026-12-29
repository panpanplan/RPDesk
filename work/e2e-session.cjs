// 端到端：A(9331,被控) 读识别码/验证码 -> B(9332,主控) 提交连接
// 断言独立会话窗口加载 session.html（白屏修复），并轮询会话状态/统计 + 截图。
// 用法: node work/e2e-session.cjs [--no-submit]
const http = require('http');
const fs = require('fs');
const path = require('path');

const A_PORT = Number(process.env.A_CDP || 9331);
const B_PORT = Number(process.env.B_CDP || 9332);
const NO_SUBMIT = process.argv.includes('--no-submit');
const SHOT = path.join(__dirname, 'session-e2e.png');
// 与 app/src/main.ts 的 8 位无歧义验证码（去掉 0/O/1/I）校验保持一致。
const CODE_RE = /^[2-9A-HJ-NP-Z]{8}$/;

function getJSON(port, p) {
  return new Promise((resolve, reject) => {
    const req = http.get({ host: '127.0.0.1', port, path: p, timeout: 3000 }, (res) => {
      let d = '';
      res.on('data', (c) => (d += c));
      res.on('end', () => { try { resolve(JSON.parse(d)); } catch (e) { reject(e); } });
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error('http timeout')));
  });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitCdp(port, timeoutMs = 30000) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeoutMs) {
    try { return await getJSON(port, '/json/version'); } catch (e) { last = e; await sleep(700); }
  }
  throw new Error(`CDP ${port} 不可用: ${last && last.message}`);
}

function cdpClient(wsUrl) {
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
    ws.onerror = (e) => reject(new Error('ws error'));
  });
}

async function findMainPage(port) {
  const pages = await getJSON(port, '/json/list');
  return pages.find((p) => p.type === 'page' && /tauri\.localhost\/?($|\?)/.test(p.url))
    || pages.find((p) => p.type === 'page' && p.url.includes('tauri.localhost'));
}

async function evalJs(port, target, expression) {
  const c = await cdpClient(target.webSocketDebuggerUrl);
  try {
    const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  } finally {
    c.close();
  }
}

const READ_A = `JSON.stringify({
  id: document.querySelector('#myid')?.textContent?.trim() || '',
  code: document.querySelector('#code')?.textContent?.trim() || '',
  title: document.title,
  url: location.href
})`;

const SUBMIT_B = `(() => {
  const target = document.querySelector('#target');
  const code = document.querySelector('#remotecode');
  const form = document.querySelector('#connect-form');
  if (!target || !code || !form) return JSON.stringify({ ok: false, err: 'missing elements' });
  target.value = process.env.TARGET_ID;
  target.dispatchEvent(new Event('input', { bubbles: true }));
  code.value = process.env.TARGET_CODE;
  code.dispatchEvent(new Event('input', { bubbles: true }));
  if (form.requestSubmit) form.requestSubmit(); else form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  return JSON.stringify({ ok: true, id: target.value, codeLen: code.value.length });
})()`;

const SESSION_STATE = `JSON.stringify({
  href: location.href,
  title: document.title,
  overlayTitle: document.querySelector('#overlay-title')?.textContent || '',
  status: document.querySelector('#viewerstatus')?.textContent || '',
  info: document.querySelector('#sessioninfo')?.textContent || '',
  stats: document.querySelector('#session-stats')?.textContent || '',
  stageHidden: document.querySelector('#session-stage')?.hidden,
  video: (() => { const v = document.querySelector('#screen'); return v ? { w: v.videoWidth, h: v.videoHeight, ready: v.readyState, paused: v.paused, t: Number(v.currentTime?.toFixed(1)) } : null; })()
})`;

(async () => {
  console.log(`[1/6] 等待 CDP A=${A_PORT} B=${B_PORT} ...`);
  await Promise.all([waitCdp(A_PORT), waitCdp(B_PORT)]);
  console.log('  两端 CDP 均在线');

  const aMain = await findMainPage(A_PORT);
  const bMain = await findMainPage(B_PORT);
  if (!aMain || !bMain) throw new Error(`未找到主页面 A=${!!aMain} B=${!!bMain}`);

  // 等待 A 识别码/验证码渲染（最多 20s）
  console.log('[2/6] 读取 A 识别码与动态验证码 ...');
  let aInfo = null;
  for (let i = 0; i < 20; i++) {
    aInfo = JSON.parse(await evalJs(A_PORT, aMain, READ_A));
    aInfo.id = (aInfo.id || '').replace(/\D/g, ''); // UI 显示为 "806 146 263"
    if (/^\d{9}$/.test(aInfo.id) && CODE_RE.test(aInfo.code)) break;
    await sleep(1000);
  }
  console.log('  A =', JSON.stringify(aInfo));
  if (!/^\d{9}$/.test(aInfo.id) || !CODE_RE.test(aInfo.code)) {
    throw new Error('A 识别码/8 位验证码尚未就绪');
  }

  if (!NO_SUBMIT) {
    console.log('[3/6] 在 B 填表并提交 ...');
    const expr = SUBMIT_B.replace('process.env.TARGET_ID', JSON.stringify(aInfo.id))
                        .replace('process.env.TARGET_CODE', JSON.stringify(aInfo.code));
    const sub = JSON.parse(await evalJs(B_PORT, bMain, expr));
    console.log('  提交结果 =', JSON.stringify(sub));
    if (!sub.ok) throw new Error('B 提交失败: ' + sub.err);
  } else {
    console.log('[3/6] --no-submit，跳过提交');
  }

  console.log('[4/6] 等待 B 出现 session.html 会话目标（白屏修复断言，15s）...');
  let sessionTarget = null;
  let sawBlank = false;
  const t0 = Date.now();
  while (Date.now() - t0 < 15000) {
    const pages = await getJSON(B_PORT, '/json/list');
    const sp = pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
    if (sp) { sessionTarget = sp; break; }
    if (pages.some((p) => p.type === 'page' && p.url === 'about:blank')) sawBlank = true;
    await sleep(500);
  }
  if (!sessionTarget) {
    const pages = await getJSON(B_PORT, '/json/list');
    console.log('  当前 B 页面:', pages.filter((p) => p.type === 'page').map((p) => p.url));
    console.log(`  结果: FAIL — 未加载 session.html（sawAboutBlank=${sawBlank}）`);
    process.exit(2);
  }
  console.log('  结果: PASS — 会话窗口已导航到', sessionTarget.url);

  console.log('[5/6] 挂载会话页 CDP，收集异常并轮询状态（45s）...');
  const c = await cdpClient(sessionTarget.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  await c.send('Page.enable');
  let lastState = null;
  for (let i = 0; i < 22; i++) {
    await sleep(2000);
    try {
      const r = await c.send('Runtime.evaluate', { expression: SESSION_STATE, returnByValue: true });
      lastState = JSON.parse(r.result.value);
      console.log(`  t+${(i + 1) * 2}s`, JSON.stringify(lastState));
      if (lastState.video && lastState.video.w > 0 && /fps/i.test(lastState.stats || '')) break;
    } catch (e) {
      console.log('  状态读取失败:', e.message);
    }
  }
  const errs = c.events
    .filter((e) => e.method === 'Runtime.exceptionThrown' || e.method === 'Log.entryAdded')
    .map((e) => e.method === 'Runtime.exceptionThrown'
      ? 'EXC: ' + (e.params.exceptionDetails.exception?.description || e.params.exceptionDetails.text)
      : 'LOG[' + e.params.entry.level + ']: ' + e.params.entry.text);
  if (errs.length) {
    console.log('--- 会话页异常/日志（最多 15 条）---');
    errs.slice(-15).forEach((e) => console.log(' ', e.slice(0, 400)));
  }

  console.log('[6/6] 截图 ->', SHOT);
  try {
    const shot = await c.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(SHOT, Buffer.from(shot.data, 'base64'));
    console.log('  截图已保存', fs.statSync(SHOT).length, 'bytes');
  } catch (e) {
    console.log('  截图失败:', e.message);
  }
  c.close();

  const mediaOk = !!(lastState && lastState.video && lastState.video.w > 0);
  console.log('\n===== 汇总 =====');
  console.log('白屏修复(会话页加载): PASS');
  console.log('视频画面:', mediaOk ? `PASS ${lastState.video.w}x${lastState.video.h}` : '尚未出帧（同机递归/静态屏可能延迟，可看截图与 stats）');
  console.log('最终状态:', JSON.stringify(lastState));
  process.exit(0);
})().catch((e) => { console.error('E2E ERR:', e.message); process.exit(1); });
