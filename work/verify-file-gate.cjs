// 验证「允许远程文件管理与双向传输」开关的端到端行为。
// 用法:
//   node work/verify-file-gate.cjs --expect on  [--path <远程存在目录>] [--port 9332]
//   node work/verify-file-gate.cjs --expect off [--path <远程存在目录>] [--port 9332]
//   node work/verify-file-gate.cjs --close-all [--port 9332]   # 关闭 B 上所有会话窗口
// off 模式会故意绕过 disabled 按钮直接操作 UI，验证被控端 Rust FileSession 强制拒绝（纵深兜底）。
const http = require('http');
const fs = require('fs');
const path = require('path');

const argv = process.argv.slice(2);
const PORT = Number(argv.includes('--port') ? argv[argv.indexOf('--port') + 1] : (process.env.B_CDP || 9332));
const expect = argv.includes('--expect') ? argv[argv.indexOf('--expect') + 1] : 'off';
const closeAll = argv.includes('--close-all');
const remotePath = argv.includes('--path')
  ? argv[argv.indexOf('--path') + 1]
  : 'E:\\project\\plan\\remote-desktop\\work\\clients\\a';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function httpJson(p) {
  return new Promise((resolve, reject) => {
    const req = http.get({ host: '127.0.0.1', port: PORT, path: p, timeout: 4000 }, (res) => {
      let d = '';
      res.on('data', (c) => (d += c));
      res.on('end', () => { try { resolve(JSON.parse(d)); } catch { resolve(d); } });
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error('http timeout')));
  });
}

function cdpClient(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let seq = 0;
  const pending = new Map();
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const { resolve, reject } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? reject(new Error(JSON.stringify(m.error))) : resolve(m.result);
    }
  };
  return new Promise((resolve, reject) => {
    ws.onopen = () => resolve({
      send(method, params = {}) {
        const id = ++seq;
        ws.send(JSON.stringify({ id, method, params }));
        return new Promise((res, rej) => pending.set(id, { resolve: res, reject: rej }));
      },
      close: () => ws.close(),
    });
    ws.onerror = () => reject(new Error('ws error'));
  });
}

async function main() {
  const pages = await httpJson('/json/list');
  const sessions = pages.filter((p) => p.type === 'page' && p.url.includes('session.html'));

  if (closeAll) {
    for (const t of sessions) {
      await new Promise((r) => {
        const req = http.get({ host: '127.0.0.1', port: PORT, path: `/json/close/${t.id}` }, () => r());
        req.on('error', () => r());
        req.on('timeout', () => { req.destroy(); r(); });
      });
    }
    console.log(`CLOSED ${sessions.length} session target(s) on ${PORT}`);
    return;
  }

  const target = sessions[sessions.length - 1]; // 最新建立的会话窗口
  if (!target) throw new Error('未找到 session.html 目标，请先运行 node work/e2e-session.cjs');
  console.log('TARGET', target.id, target.url);
  const c = await cdpClient(target.webSocketDebuggerUrl);
  await c.send('Runtime.enable');
  await c.send('Page.enable');
  const ev = async (expression) => {
    const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  // toast 隐藏后文本不会清空，每轮操作前先复位，避免读到陈旧消息。
  const resetToast = () => ev(`(() => { const t = document.querySelector('#toast'); ` +
    `if (t) { t.textContent = ''; t.classList.remove('visible'); } return true; })()`);
  const readUi = () => ev(`JSON.stringify({
    rows: document.querySelectorAll('[data-pane="remote"] .fm-row').length,
    hint: document.querySelector('[data-pane="remote"] .fm-hint')?.textContent?.trim() || '',
    channel: document.querySelector('[data-role="channel-state"]')?.textContent?.trim() || '',
    path: document.querySelector('[data-pane="remote"] .fm-path-input')?.value || '',
    toast: document.querySelector('#toast')?.textContent?.trim() || '',
    toastVisible: !!document.querySelector('#toast.visible'),
    overlayHidden: document.querySelector('#file-manager-overlay')?.hidden,
  })`).then(JSON.parse);

  const button = JSON.parse(await ev(
    `JSON.stringify({disabled: document.querySelector('#open-file-manager')?.disabled, ` +
    `title: document.querySelector('#open-file-manager')?.title || ''})`,
  ));
  console.log('BUTTON', JSON.stringify(button));

  const shot = async (name) => {
    const s = await c.send('Page.captureScreenshot', { format: 'png' });
    const file = path.join(__dirname, name);
    fs.writeFileSync(file, Buffer.from(s.data, 'base64'));
    console.log('SCREENSHOT', file, fs.statSync(file).size, 'bytes');
  };

  const navigateRemote = () => ev(`(() => {
    const ov = document.querySelector('#file-manager-overlay');
    const input = ov.querySelector('[data-pane="remote"] .fm-path-input');
    input.value = ${JSON.stringify(remotePath)};
    ov.querySelector('[data-act="remote-go"]').click();
    return true;
  })()`);

  if (expect === 'on') {
    if (button.disabled !== false) {
      await shot('file-on.png');
      console.log('VERIFY_ON FAIL: 文件按钮仍被禁用');
      process.exit(2);
    }
    // 干净打开：若上一轮留下面板先关闭，再打开并等待自动初始导航落地。
    await ev(`document.querySelector('#fm-close')?.click()`);
    await sleep(400);
    await resetToast();
    await ev(`document.querySelector('#open-file-manager').click()`);
    await sleep(3000);
    const initial = await readUi();
    console.log('AFTER_OPEN', JSON.stringify(initial));
    await resetToast();
    await navigateRemote();

    let ui = initial;
    for (let i = 0; i < 24; i++) {
      await sleep(1000);
      ui = await readUi();
      console.log(`t+${i + 1}s`, JSON.stringify({ rows: ui.rows, hint: ui.hint, toast: ui.toastVisible ? ui.toast : '' }));
      if (ui.rows > 0) break;
      if (ui.toastVisible && /失败|未允许|超时/.test(ui.toast)) break;
    }
    const firstName = await ev(`document.querySelector('[data-pane="remote"] .fm-row .fm-row-name')?.textContent || ''`);
    await shot('file-on.png');
    console.log(`REMOTE rows=${ui.rows} first=${JSON.stringify(firstName)} hint=${JSON.stringify(ui.hint)} toast=${JSON.stringify(ui.toast)}`);
    const pass = ui.rows > 0 && !/未允许/.test(ui.toast);
    console.log(pass ? 'VERIFY_ON PASS' : 'VERIFY_ON FAIL: 目录未加载或被门控拒绝');
    process.exit(pass ? 0 : 2);
  }

  // ---- expect=off ----
  const problems = [];
  if (button.disabled !== true) problems.push('按钮应为 disabled（能力位 file_transfer=false）');
  if (!/未允许|未在|未开启|不允许/.test(button.title)) problems.push('按钮 title 应提示被控端未开启文件传输');

  // 故意绕开禁用态：强制启用并点击，再显式导航到真实存在的目录。
  await ev(`document.querySelector('#fm-close')?.click()`);
  await sleep(300);
  await resetToast();
  await ev(`(() => {
    const b = document.querySelector('#open-file-manager');
    b.disabled = false;
    b.click();
    return true;
  })()`);
  await sleep(1500);
  const overlayShown = await ev(`!document.querySelector('#file-manager-overlay').hidden`);
  await resetToast();
  await navigateRemote();

  let ui = await readUi();
  for (let i = 0; i < 10; i++) {
    await sleep(500);
    ui = await readUi();
    if ((ui.toastVisible && /未允许/.test(ui.toast)) || /未允许/.test(ui.hint)) break;
  }
  await shot('file-off.png');
  console.log('OVERLAY_SHOWN', overlayShown);
  console.log('TOAST', JSON.stringify(ui.toastVisible ? ui.toast : '(hidden)'));
  console.log('PANE_HINT', JSON.stringify(ui.hint));
  const rejected = /未允许/.test(ui.toast) || /未允许/.test(ui.hint);
  if (!overlayShown) problems.push('强制点击后文件面板未打开');
  if (!rejected) problems.push('绕过 UI 后未收到被控端拒绝（Rust 门控可能缺失）');
  console.log(problems.length === 0 ? 'VERIFY_OFF PASS' : `VERIFY_OFF FAIL: ${problems.join('；')}`);
  process.exit(problems.length === 0 ? 0 : 2);
}

main().catch((e) => { console.error('VERIFY ERR:', e.message); process.exit(1); });
