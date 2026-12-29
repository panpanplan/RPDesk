// 对比会话窗口「画质」下拉与显示菜单中「显示器/分辨率」下拉的实际渲染与计算样式。
// 用法: node work/ui-compare.cjs [cdpPort=9332]
const http = require('http');
const fs = require('fs');
const path = require('path');
const port = Number(process.argv[2] || 9332);
const OUT = __dirname;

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

const STYLE_EXPR = `JSON.stringify((() => {
  const pick = (sel) => {
    const el = document.querySelector(sel);
    if (!el) return null;
    const cs = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    return {
      sel, text: el.selectedOptions[0]?.textContent || '',
      rect: { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) },
      fontSize: cs.fontSize, fontWeight: cs.fontWeight, color: cs.color,
      bg: cs.backgroundColor, bgImage: cs.backgroundImage.slice(0, 60),
      border: cs.border, radius: cs.borderRadius, padding: cs.padding,
      minHeight: cs.minHeight, height: cs.height, width: cs.width,
      appearance: cs.appearance, webkitAppearance: cs.webkitAppearance,
      lineHeight: cs.lineHeight
    };
  };
  return [pick('#session-quality'), pick('#session-display'), pick('#session-resolution')];
})())`;

(async () => {
  const pages = await getJSON('/json/list');
  const target = pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
  if (!target) { console.error('未找到 session.html 目标'); process.exit(2); }
  const c = await cdp(target.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  await c.send('Page.enable');
  // 强制工具栏保持可见（真实鼠标不在会话窗口内时会自动隐藏）
  await c.send('Runtime.evaluate', {
    expression: `(() => { let s = document.getElementById('cdp-force-ui'); if (!s) { s = document.createElement('style'); s.id = 'cdp-force-ui'; document.head.appendChild(s); } s.textContent = '.floating-toolbar{opacity:1!important;transform:translateX(-50%)!important;pointer-events:auto!important}'; const t = document.querySelector('#session-toolbar'); t && t.classList.remove('toolbar-hidden','is-collapsed'); return true; })()`,
  });

  const clipShot = async (expr, file, scale = 2) => {
    const rr = await c.send('Runtime.evaluate', {
      expression: `(() => { const el = ${expr}; if (!el) return null; const r = el.getBoundingClientRect(); return { x: r.x - 6, y: r.y - 6, width: r.width + 12, height: r.height + 12 }; })()`,
      returnByValue: true,
    });
    const clip = rr.result.value;
    if (!clip) { console.log('skip (not found):', file); return; }
    const shot = await c.send('Page.captureScreenshot', { format: 'png', clip: { ...clip, scale } });
    fs.writeFileSync(file, Buffer.from(shot.data, 'base64'));
    console.log('元素截图:', file, fs.statSync(file).length, JSON.stringify(clip));
  };

  // 1) 关闭显示菜单，截工具栏（画质下拉）
  await c.send('Runtime.evaluate', { expression: `document.querySelector('#display-menu') && (document.querySelector('#display-menu').hidden = true); true` });
  await sleep(500);
  let shot = await c.send('Page.captureScreenshot', { format: 'png' });
  const p1 = path.join(OUT, 'ui-quality.png');
  fs.writeFileSync(p1, Buffer.from(shot.data, 'base64'));
  console.log('截图1:', p1, fs.statSync(p1).length);
  await clipShot(`document.querySelector('#session-quality')`, path.join(OUT, 'ui-quality-el.png'), 3);
  await clipShot(`document.querySelector('.tb-field')`, path.join(OUT, 'ui-quality-field.png'), 2);

  // 2) 打开显示菜单（分辨率下拉）
  await c.send('Runtime.evaluate', { expression: `document.querySelector('#display-menu-button')?.click(); true` });
  await sleep(900);
  shot = await c.send('Page.captureScreenshot', { format: 'png' });
  const p2 = path.join(OUT, 'ui-resolution.png');
  fs.writeFileSync(p2, Buffer.from(shot.data, 'base64'));
  console.log('截图2:', p2, fs.statSync(p2).length);
  await clipShot(`document.querySelector('#session-resolution')`, path.join(OUT, 'ui-resolution-el.png'), 3);
  await clipShot(`document.querySelector('#session-resolution').closest('.dm-row')`, path.join(OUT, 'ui-resolution-row.png'), 2);

  const r = await c.send('Runtime.evaluate', { expression: STYLE_EXPR, returnByValue: true });
  console.log('计算样式:\n', JSON.stringify(JSON.parse(r.result.value), null, 2));
  c.close();
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
