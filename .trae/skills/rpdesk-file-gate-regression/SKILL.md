---
name: rpdesk-file-gate-regression
description: RPDesk 文件传输开关门控的回归流程，含 Rust/前端测试、release 构建、双客户端 CDP 建会话与 on/解耦/off 三场景验证。用户要求回归验证文件开关、files 通道、req_id 错误关联或安全门控修复时使用；不用于纯视频/画质/剪贴板回归。
---

# RPDesk 文件传输门控回归（CDP 双客户端）

本技能沉淀 2026-12-29 安全门控修复的完整回归流程。所有命令的 cwd 均为工作区根 `e:\project\plan\remote-desktop`，Shell 为 PowerShell 7（**不支持 bash heredoc**；多行提交信息用 PowerShell here-string 或多个 `-m`）。

## 何时使用

- 修改了 `crates/host/src/file_transfer.rs`、`crates/host/src/lib.rs` 的 files 通道、`crates/protocol/src/lib.rs` 的 `DisplayMessage`、`app/src/session.ts` / `app/src/file-manager.ts` 的文件能力逻辑。
- 用户要求验证「允许远程文件管理与双向传输」开关、文件门控、文件请求超时/错误提示。
- 不适用：纯视频画质（用 `node work/verify-quality.cjs`）、切屏（`work/switch-display.cjs`）、设置页（`work/verify-settings.cjs`）。

## 0. 固定环境事实

- 信令 `rd-server` 监听 `127.0.0.1:8765`，从仓库根启动时活动 DB 是仓库根 `devices.db`（含 A=806146263 / B=469956588）。先检查再决定是否启动，**不要误杀既有 rd-server 进程**：

  ```powershell
  Get-NetTCPConnection -LocalPort 8765 -State Listen -ErrorAction SilentlyContinue |
    Select-Object LocalAddress,LocalPort,OwningProcess
  ```

- A=被控端，CDP 端口 **9331**，`RD_DATA_DIR=work/clients/a`；B=主控端，CDP **9332**，`RD_DATA_DIR=work/clients/b`。
- A 的开关文件：`work/clients/a/file-receive.txt`、`work/clients/a/remote-display-switch.txt`（内容 `true`/`false`，无 BOM 为佳）。`rtc.rs` 仅在 accept 新会话时读一次 → **改任一开关后必须重启 A 并建立新会话**，会话中改文件不生效。
- 文件浏览沙箱根（开关 ON 时的默认目录）是 `work/clients/a/received-files`；**不要**把 `work/clients/a` 当作 ON 场景的 `--path`，它在 home 与 received-files 两个 root 之外，会被「路径超出允许访问的目录范围」拒绝。
- 现成脚本（已入库，勿重复造）：
  - `node work/e2e-session.cjs`：读 A 识别码/验证码 → B 填表提交 → 等待并断言 `session.html` 目标、视频出帧、截图。
  - `node work/verify-file-gate.cjs --expect on|off [--path <绝对路径>] [--port 9332] [--close-all]`。

## 1. 快速自动化测试（先跑）

```powershell
cargo test -p rd-protocol
cargo test -p rd-host --test loopback
cargo test -p rd-host --lib file_transfer
```

```powershell
# cwd = app/
pnpm exec tsc --noEmit
node --test tests/*.test.mjs
```

通过基线（2026-12-29）：protocol 11/11、loopback 5/5、前端 29/29；file_transfer 库测 6 passed。

**已知基线噪声，勿当回归**：`file_transfer::tests::lists_directories_first_and_sorted` 可能在断言全部通过后，末尾 `fs::remove_dir_all` 报 `Os { code: 145, DirectoryNotEmpty }`（Defender/沙箱删除竞态）。该失败在未改动的 HEAD 上可复现。

## 2. 构建 release（CDP 验证必须用 custom-protocol 产物）

- Rust + 前端都改了（约 5 分钟，自动 `pnpm build`）：

  ```powershell
  pnpm tauri build --no-bundle   # cwd = app/
  ```

- 仅 Rust 改动（约 4 分钟）：

  ```powershell
  cargo build --release --features tauri/custom-protocol   # cwd = app/src-tauri
  ```

  **必须显式带 `tauri/custom-protocol`**，否则产物运行时加载 `http://localhost:5173`（CDP 目标 URL 可据此判断）。
- 仅前端改动：`pnpm build`（cwd=app/）后仍需重新链接 release 才会内嵌新 dist。
- 产物：`target/release/remote-desktop-app.exe`。

## 3. 启动 A/B（唯一可靠模式）

直接 `& exe` 后台任务会立即退出；普通前台 `Start-Process` 命令结束后子进程会被作业回收。必须发起**两个独立的 `run_in_background: true` Shell 调用**，各自在命令内 `Start-Process -PassThru` 并 `Wait-Process`：

A（需要抓 host 的 eprintln 时加重定向）：

```powershell
$env:RD_DATA_DIR='E:\project\plan\remote-desktop\work\clients\a'
$env:WEBVIEW2_USER_DATA_FOLDER='E:\project\plan\remote-desktop\work\clients\a\wv-gui'
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS='--remote-debugging-port=9331'
$a = Start-Process -FilePath 'E:\project\plan\remote-desktop\target\release\remote-desktop-app.exe' -PassThru `
  -RedirectStandardError 'E:\project\plan\remote-desktop\work\clients\a\a-regression.err.log' `
  -RedirectStandardOutput 'E:\project\plan\remote-desktop\work\clients\a\a-regression.out.log'
"A=$($a.Id)"; Wait-Process -Id $a.Id
```

B：同上，把 `a`→`b`、端口→`9332`，一般不需要重定向。

启动后等待约 12 秒并确认两个 CDP 端点：

```powershell
foreach ($p in 9331,9332) {
  try { (Invoke-RestMethod "http://127.0.0.1:$p/json/version" -TimeoutSec 5).Browser | Out-Null; "$p up" }
  catch { "$p DOWN" }
}
```

## 4. 建立会话

```powershell
node work/e2e-session.cjs
```

期望：`白屏修复(会话页加载): PASS`、`视频画面: PASS 1920x1080`。

**僵尸会话窗坑**：用 `node work/verify-file-gate.cjs --close-all`（CDP `/json/close/<id>`）关闭会话窗后，Tauri/Rust 侧可能残留窗口态，B 主页面再次 `form.requestSubmit()` 只显示「会话窗口已打开」却不产生新的 `session.html` 目标，`Page.reload` 主页面也清不掉。可靠恢复：**杀掉 B 进程重启**（A 可保留，除非改过开关），再跑 e2e-session。

## 5. 三个验证场景

### 5a. ON：正常列目录

前置：`file-receive.txt` 内容为 `true`（若刚从 OFF 改回，按第 6 步重启 A，并重启 B 或确保新会话）。

放一个标记文件让断言稳定有行：

```powershell
$d = 'E:\project\plan\remote-desktop\work\clients\a\received-files'
New-Item -ItemType Directory -Force -Path $d | Out-Null
Set-Content -Path "$d\ON-VERIFY.txt" -Value 'gate on listing marker' -Encoding ascii
```

执行（`--path` 用 received-files 的绝对路径）：

```powershell
node work/verify-file-gate.cjs --expect on --path 'E:\project\plan\remote-desktop\work\clients\a\received-files'
```

通过标准：`BUTTON disabled=false` 且 title 为默认文案；`AFTER_OPEN` 中 `rows>=1`、`path` 规范化为 `\\?\...\received-files`；`REMOTE first="ON-VERIFY.txt"`；末行 `VERIFY_ON PASS`；截图 `work/file-on.png`。

### 5b. 能力位与切屏开关解耦（改 capabilities/DisplayState 时必做）

把 `work/clients/a/remote-display-switch.txt` 改为 `false` → 杀 A 并按第 3 步重启 → 重启干净的 B → 第 4 步建新会话 → 再跑 5a 的命令。

预期仍 `VERIFY_ON PASS`。这证明即使没有 `display_state`（该消息仅在 `self.displays=Some` 即切屏开关 ON 时发送），独立的 `capabilities` 消息也已让文件按钮启用。若此场景按钮恒禁用，优先查 host 主循环的 `Capabilities` 发送分支与 session.ts 的 `message.type === "capabilities"` 分支。

### 5c. OFF：UI 禁用 + Rust 强制拒绝（纵深兜底）

1. 把 `work/clients/a/file-receive.txt` 改为 `false`。
2. 重启 A（开关只在 accept 时读一次）。
3. **必须用全新 B/新会话页**：off 脚本会强制 `button.disabled=false` 绕过 UI，该 DOM 属性在同一页面残留，第二次跑会误报「按钮应为 disabled」。最稳做法是杀 B 重启 → e2e-session。
4. 执行：

```powershell
node work/verify-file-gate.cjs --expect off
```

通过标准（全部满足，末行 `VERIFY_OFF PASS`）：

- `BUTTON {"disabled":true,...}`，title 匹配「未在…中允许」（注意不是连续的「未允许」三个字，断言正则用 `未允许|未在|未开启|不允许`）。
- `OVERLAY_SHOWN true`（强制启用后面板能打开）。
- `TOAST` 在 1–2 秒内出现 **「读取远程目录失败：被控端未允许远程文件管理与传输」**。
  - 若变成 **20 秒后「远程文件服务响应超时」**，说明门控错误的 `req_id=0` 回归了：检查 `FileSession::handle` 是否对 JSON 帧用 `extract_req_id` + `FileReply::error_for(req_id, ..)` 回带原请求 id。
- 截图 `work/file-off.png`。

## 6. 收尾

1. 用 `StopCommand` 停止两个后台 Shell 任务；再按两个任务输出日志里的 `A=<pid>` / `B=<pid>` 执行 `Stop-Process -Id <pid> -Force`（`StopCommand` 只结束 `Wait-Process` 包装，`Start-Process` 拉起的 GUI 可能仍在）。
2. 如用户无特殊要求，恢复 A 的开关为 `true`：

   ```powershell
   Set-Content 'E:\project\plan\remote-desktop\work\clients\a\file-receive.txt' -Value 'true' -NoNewline -Encoding ascii
   Set-Content 'E:\project\plan\remote-desktop\work\clients\a\remote-display-switch.txt' -Value 'true' -NoNewline -Encoding ascii
   ```

3. 删除标记文件 `work/clients/a/received-files/ON-VERIFY.txt`（用 DeleteFile 工具）。
4. 向用户汇报：测试计数、两张截图的 `computer://` 链接、改动文件的 `file:///` 链接、未提交状态。**用户没明确要求时不要 git commit/push。**

## 7. 排障速查

- **抓 host 运行时日志**：必须在 A 的 `Start-Process` 上用 `-RedirectStandardError/-RedirectStandardOutput`，后台任务自身的 output.log 只有 `A=<pid>`。
- **str0m `ChannelId` 格式化**：它未实现 `Display`，`{id}` 编译失败；用 `{id:?}`，且格式串内不支持 `{d.id:?}` 这种字段访问，先 `let dbg_id = d.id;` 再 `{dbg_id:?}`。临时 `[FDBG]` 日志提交前必须全部删除（用 Grep 搜 `FDBG` 复核）。
- **host 收到请求且回复但前端超时**：先确认错误回复的 `req_id` 是否与请求一致；前端 `app/src/file-manager.ts` 只把非 0 `req_id` 的 error 匹配到 pending RPC，`req_id=0` 走 `onGlobalError`/`ackWaiter`。
- **按钮 disabled 且 title 提示未允许，但开关确实 ON**：检查 capabilities 是否到达（可在 session.ts 临时加日志或用 CDP hook `RTCDataChannel.prototype.send`/`onmessage`）；旧被控端不发 capabilities 时，前端依赖 `display_state.file_transfer !== false` 的兼容路径，而 display_state 又依赖切屏开关。
- **CDP 目标选取**：`/json/list` 中取 `type === 'page' && url.includes('session.html')` 的**最后一个**；会话窗口 URL 应为 `http://tauri.localhost/session.html`，若是 `localhost:5173` 说明 release 没开 custom-protocol。
- **toast 断言污染**：`#toast` 隐藏后 `textContent` 不清空，每轮操作前脚本会清空并移除 `.visible`；自己写 CDP 断言时同样先复位，并以 `.visible` 判定。
- **无害噪声**：僵尸 `remote-desktop-app` 进程（如历史 PID 46368，taskkill Access denied，不锁 release exe）；`audio capture error: A buffer underrun or overrun occurred`（静音常见）；PowerShell 尾部 `Post-command script safety inspection incomplete: ParseFailed` 与沙箱 `File permission denied ... global.json` 包装噪声（exit code 0 且有正常输出即有效）。
