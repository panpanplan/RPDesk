// 验证「画质」下拉已移入显示菜单并与分辨率行同款，且 change 仍可正常触发。
// 用法: node work/verify-quality.cjs [cdpPort=9332]
const http = require('http');
const fs = require('fs');
const path = require('path');
const port = Number(process.argv[2] || 9332);
const OUT = __dirname;

function getJSON(p) {
  return new Promise((resolve, reject) => {
    http.get({ host: '127.0.0.1', port, path: p, timeout: 3000 }, (res) => {
      let d = ''; res.on('data', (c) => (d += c)); res.on('end', () => resolve(JSON.parse(d)));
    }).on('error', reject);
  });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function cdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let seq = 0; const pending = new Map(); const events = [];
  return new Promise((resolve, reject) => {
    ws.onopen = () => resolve({
      events,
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
      else if (m.method) events.push(m);
    };
    ws.onerror = reject;
  });
}

const ASSERT_EXPR = `JSON.stringify((() => {
  const q = document.querySelector('#session-quality');
  const menu = document.querySelector('#display-menu');
  const toolbar = document.querySelector('#session-toolbar');
  const row = q && q.closest('.dm-row');
  const r = el => { if (!el) return null; const b = el.getBoundingClientRect(); const cs = getComputedStyle(el);
    return { w: Math.round(b.width), h: Math.round(b.height), bg: cs.backgroundColor, border: cs.border, radius: cs.borderRadius, fontSize: cs.fontSize, cursor: cs.cursor }; };
  return {
    exists: !!q,
    inMenu: !!(q && menu.contains(q)),
    inDmRow: !!row,
    rowLabel: row ? row.querySelector('span')?.textContent : null,
    inToolbar: !!(q && toolbar.contains(q)),
    tbFieldCount: document.querySelectorAll('.tb-field').length,
    optionCount: q ? q.options.length : 0,
    optionTexts: q ? [...q.options].map(o => o.textContent) : [],
    value: q?.value,
    qualityStyle: r(q),
    resolutionStyle: r(document.querySelector('#session-resolution')),
    displayStyle: r(document.querySelector('#session-display')),
    menuHidden: menu.hidden
  };
})())`;

(async () => {
  const pages = await getJSON('/json/list');
  const target = pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
  if (!target) { console.error('未找到 session.html 目标'); process.exit(2); }
  const c = await cdp(target.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  await c.send('Page.enable');

  // 统一通过按钮开合菜单，避免直接改 hidden 与模块内 displayMenuOpen 状态不同步
  await c.send('Runtime.evaluate', { expression: `(() => { const m = document.querySelector('#display-menu'); if (!m.hidden) document.querySelector('#display-menu-button').click(); return true; })()` });
  await sleep(300);

  const a0 = JSON.parse((await c.send('Runtime.evaluate', { expression: ASSERT_EXPR, returnByValue: true })).result.value);
  console.log('迁移断言(菜单关闭时):', JSON.stringify(a0, null, 2));
  const passMove = a0.exists && a0.inMenu && a0.inDmRow && !a0.inToolbar && a0.tbFieldCount === 0 && a0.optionCount === 3;
  console.log(passMove ? 'PASS 位置/结构' : 'FAIL 位置/结构');

  // 打开显示菜单（若已开则不动），并确认展开
  const openState = (await c.send('Runtime.evaluate', {
    expression: `(() => { const m = document.querySelector('#display-menu'); if (m.hidden) document.querySelector('#display-menu-button').click(); return !document.querySelector('#display-menu').hidden; })()`,
    returnByValue: true,
  })).result.value;
  await sleep(800);
  console.log('菜单展开:', openState);

  // 元素级截图：画质行 + 整个菜单
  const rowRect = (await c.send('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('#session-quality').closest('.dm-row'); const r = el.getBoundingClientRect(); return { x:r.x-8, y:r.y-8, width:r.width+16, height:r.height+16 }; })()`,
    returnByValue: true,
  })).result.value;
  let shot = await c.send('Page.captureScreenshot', { format: 'png', clip: { ...rowRect, scale: 2.5 } });
  const rowPng = path.join(OUT, 'quality-row.png');
  fs.writeFileSync(rowPng, Buffer.from(shot.data, 'base64'));
  console.log('画质行截图:', rowPng, fs.statSync(rowPng).length);

  shot = await c.send('Page.captureScreenshot', { format: 'png' });
  const menuPng = path.join(OUT, 'quality-menu.png');
  fs.writeFileSync(menuPng, Buffer.from(shot.data, 'base64'));
  console.log('菜单全景:', menuPng, fs.statSync(menuPng).length);

  // 功能：切到流畅，等 1.2s，读值并截图；再切回均衡
  const setSel = (v) => `(() => { const q = document.querySelector('#session-quality'); const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set; setter.call(q, ${JSON.stringify(v)}); q.dispatchEvent(new Event('change', { bubbles: true })); return q.value; })()`;
  const v1 = (await c.send('Runtime.evaluate', { expression: setSel('smooth'), returnByValue: true })).result.value;
  await sleep(1200);
  const after1 = JSON.parse((await c.send('Runtime.evaluate', { expression: `JSON.stringify({ value: document.querySelector('#session-quality').value, menuOpen: !document.querySelector('#display-menu').hidden })`, returnByValue: true })).result.value);
  shot = await c.send('Page.captureScreenshot', { format: 'png', clip: { ...rowRect, scale: 2.5 } });
  const smoothPng = path.join(OUT, 'quality-row-smooth.png');
  fs.writeFileSync(smoothPng, Buffer.from(shot.data, 'base64'));
  const v2 = (await c.send('Runtime.evaluate', { expression: setSel('balanced'), returnByValue: true })).result.value;
  await sleep(600);
  console.log('切换 smooth 返回=', v1, ' 1.2s 后=', JSON.stringify(after1), ' 切回 balanced 返回=', v2);

  // 收集期间页面异常
  await sleep(300);
  const exc = c.events.filter((e) => e.method === 'Runtime.exceptionThrown').map((e) => e.params.exceptionDetails?.text || e.params.exceptionDetails?.exception?.description);
  const errors = c.events.filter((e) => e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error').map((e) => e.params.args?.map((a) => a.value || a.description).join(' '));
  console.log('页面异常:', exc.length ? exc : '无');
  console.log('console.error:', errors.length ? errors : '无');

  const passInteract = openState && v1 === 'smooth' && after1.value === 'smooth' && after1.menuOpen && v2 === 'balanced' && exc.length === 0;
  console.log(passInteract ? 'PASS 切换/菜单保持/无异常' : 'FAIL 交互');
  console.log(`===== 汇总: ${passMove && passInteract ? 'ALL PASS' : 'HAS FAILURE'} =====`);
  c.close();
  process.exit(passMove && passInteract ? 0 : 1);
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
