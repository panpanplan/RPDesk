// 观察已存在的 B 会话窗口：轮询 HUD 文本、视频播放质量，持续 ~36s，最后截图。
// 用法: node work/observe.cjs [cdpPort=9332] [durationMs=36000]
const http = require('http');
const fs = require('fs');
const path = require('path');
const port = Number(process.argv[2] || 9332);
const duration = Number(process.argv[3] || 36000);
const SHOT = path.join(__dirname, 'session-live.png');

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

const EXPR = `JSON.stringify((() => {
  const v = document.querySelector('#screen');
  const q = v && v.getVideoPlaybackQuality ? v.getVideoPlaybackQuality() : null;
  return {
    hud: document.querySelector('#session-stats')?.textContent || '',
    info: document.querySelector('#sessioninfo')?.textContent || '',
    status: document.querySelector('#viewerstatus')?.textContent || '',
    vw: v?.videoWidth || 0, vh: v?.videoHeight || 0,
    t: v ? Number(v.currentTime.toFixed(2)) : 0,
    paused: v?.paused, muted: v?.muted,
    frames: q ? q.totalVideoFrames : null,
    dropped: q ? q.droppedVideoFrames : null
  };
})())`;

(async () => {
  const pages = await getJSON('/json/list');
  const target = pages.find((p) => p.type === 'page' && p.url.includes('session.html'));
  if (!target) { console.error('未找到 session.html 目标'); process.exit(2); }
  const c = await cdp(target.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  const t0 = Date.now();
  let prevFrames = null, prevT = null;
  while (Date.now() - t0 < duration) {
    const r = await c.send('Runtime.evaluate', { expression: EXPR, returnByValue: true });
    const s = JSON.parse(r.result.value);
    let fps = '';
    if (s.frames != null && prevFrames != null) fps = ` decodeFPS~${((s.frames - prevFrames) / 2).toFixed(1)}`;
    let dt = '';
    if (prevT != null) dt = ` dt=${(s.t - prevT).toFixed(2)}`;
    console.log(`[${new Date().toLocaleTimeString()}] ${s.vw}x${s.vh} t=${s.t}${dt} frames=${s.frames} dropped=${s.dropped}${fps}`);
    console.log('   HUD:', s.hud);
    prevFrames = s.frames; prevT = s.t;
    await sleep(2000);
  }
  const shot = await c.send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(SHOT, Buffer.from(shot.data, 'base64'));
  console.log('截图:', SHOT, fs.statSync(SHOT).length, 'bytes');
  c.close();
})().catch((e) => { console.error('ERR', e.message); process.exit(1); });
