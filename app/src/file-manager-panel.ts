/**
 * 双栏文件管理器视图：左栏本机（Tauri 命令）、右栏远程被控端（files 通道 RPC）。
 * 纯 DOM 渲染 + 事件委托，无框架；传输编排见 file-manager.ts。
 */
import { invoke } from "@tauri-apps/api/core";
import {
  escapeHtml,
  formatBytes,
  formatEta,
  formatModified,
  formatSpeed,
  etaSeconds,
  progressPercent,
  type DirListing,
  type FileEntry,
  type TaskProgress,
} from "./file-manager-core";
import { RemoteFileClient, startDownload, startUpload, type TransferHandle } from "./file-manager";

export interface FileManagerHandle {
  open: () => void;
  close: () => void;
  dispose: () => void;
  handleRaw: (data: unknown) => void;
  setChannelOpen: (open: boolean) => void;
}

interface PaneState {
  listing: DirListing | null;
  selected: FileEntry | null;
  loading: boolean;
  newFolderOpen: boolean;
}

type PaneKind = "local" | "remote";

const PANE_TEMPLATE = (kind: PaneKind, title: string) => `
  <section class="fm-pane" data-pane="${kind}" aria-label="${title}">
    <div class="fm-pane-head">
      <span class="fm-pane-title">${title}</span>
      <div class="fm-tools">
        <button type="button" class="fm-tool" data-act="${kind}-home" title="${kind === "remote" ? "共享目录" : "主目录"}" aria-label="${kind === "remote" ? "共享目录" : "主目录"}">
          <svg class="fm-icon"><use href="#i-fm-home"/></svg>
        </button>
        <button type="button" class="fm-tool" data-act="${kind}-up" title="上一级" aria-label="上一级">
          <svg class="fm-icon"><use href="#i-fm-up"/></svg>
        </button>
        <button type="button" class="fm-tool" data-act="${kind}-refresh" title="刷新" aria-label="刷新">
          <svg class="fm-icon"><use href="#i-fm-refresh"/></svg>
        </button>
        <button type="button" class="fm-tool" data-act="${kind}-mkdir" title="新建文件夹" aria-label="新建文件夹">
          <svg class="fm-icon"><use href="#i-fm-folder-plus"/></svg>
        </button>
        <button type="button" class="fm-tool" data-act="${kind}-reveal" title="${kind === "remote" ? "在远程电脑中打开" : "在本机文件夹中打开"}" aria-label="在系统文件管理器中打开">
          <svg class="fm-icon"><use href="#i-fm-external"/></svg>
        </button>
      </div>
    </div>
    <div class="fm-pathbar">
      <input class="fm-path-input" type="text" spellcheck="false" placeholder="输入或粘贴路径后回车" aria-label="${title}路径" />
      <button type="button" class="fm-path-go" data-act="${kind}-go">前往</button>
    </div>
    <div class="fm-list" role="listbox" aria-label="${title}文件列表"></div>
    <div class="fm-pane-foot">
      <span class="fm-selected" data-role="${kind}-selected">未选择文件</span>
      ${
        kind === "local"
          ? `<button type="button" class="fm-primary" data-act="upload" disabled>
               <svg class="fm-icon"><use href="#i-fm-upload"/></svg><span>上传到远程</span>
             </button>`
          : `<button type="button" class="fm-primary" data-act="download" disabled>
               <svg class="fm-icon"><use href="#i-fm-download"/></svg><span>下载到本机</span>
             </button>`
      }
    </div>
  </section>`;

const OVERLAY_TEMPLATE = `
  <div class="fm-dialog" role="document">
    <header class="fm-header">
      <div class="fm-title">
        <svg class="fm-icon fm-title-icon"><use href="#i-fm-folder"/></svg>
        <h2>文件传输</h2>
        <span class="fm-channel-state" data-role="channel-state">文件通道未连接</span>
      </div>
      <button type="button" id="fm-close" class="fm-close" data-act="close" title="关闭" aria-label="关闭文件管理器">
        <svg class="fm-icon"><use href="#i-close"/></svg>
      </button>
    </header>
    <div class="fm-panes">
      ${PANE_TEMPLATE("local", "本机")}
      ${PANE_TEMPLATE("remote", "远程电脑")}
    </div>
    <div class="fm-taskbar" data-role="taskbar" hidden>
      <div class="fm-task-head">
        <span class="fm-task-name" data-role="task-name"></span>
        <button type="button" class="fm-task-cancel" data-act="task-cancel">取消传输</button>
      </div>
      <div class="fm-progress"><div class="fm-progress-bar" data-role="progress-bar"></div></div>
      <div class="fm-task-meta">
        <span class="fm-task-percent" data-role="task-percent"></span>
        <span class="fm-task-detail" data-role="task-detail"></span>
      </div>
      <div class="fm-confirm" data-role="confirm" hidden>
        <span data-role="confirm-text"></span>
        <span class="fm-confirm-actions">
          <button type="button" class="fm-danger" data-act="confirm-replace">替换</button>
          <button type="button" class="fm-secondary" data-act="confirm-cancel">取消</button>
        </span>
      </div>
      <div class="fm-error" data-role="error" hidden>
        <span data-role="error-text"></span>
      </div>
    </div>
  </div>`;

export function mountFileManager(deps: {
  getChannel: () => RTCDataChannel | null;
  onToast?: (message: string) => void;
}): FileManagerHandle {
  const overlayNode = document.getElementById("file-manager-overlay");
  if (!overlayNode) throw new Error("#file-manager-overlay 容器缺失");
  const overlay: HTMLDivElement = overlayNode as HTMLDivElement;
  overlay.innerHTML = OVERLAY_TEMPLATE;

  const client = new RemoteFileClient(deps.getChannel);
  const panes: Record<PaneKind, PaneState> = {
    local: { listing: null, selected: null, loading: false, newFolderOpen: false },
    remote: { listing: null, selected: null, loading: false, newFolderOpen: false },
  };
  let active: TransferHandle | null = null;
  let taskHideTimer: ReturnType<typeof setTimeout> | null = null;

  const $ = <T extends Element>(selector: string): T => overlay.querySelector(selector) as T;
  const listEl = (kind: PaneKind) => $(`[data-pane="${kind}"] .fm-list`) as HTMLDivElement;
  const pathInput = (kind: PaneKind) => $(`[data-pane="${kind}"] .fm-path-input`) as HTMLInputElement;
  const selectedEl = (kind: PaneKind) => $(`[data-role="${kind}-selected"]`) as HTMLSpanElement;

  /* ---------------- 列表渲染 ---------------- */

  function renderPane(kind: PaneKind): void {
    const pane = panes[kind];
    const root = $(`[data-pane="${kind}"]`) as HTMLElement;
    pathInput(kind).value = pane.listing?.path ?? "";
    root.querySelector<HTMLButtonElement>(`[data-act="${kind}-up"]`)!.disabled =
      !pane.listing?.parent;

    if (pane.loading && !pane.listing) {
      listEl(kind).innerHTML = `<div class="fm-hint">正在读取目录…</div>`;
      return;
    }
    if (!pane.listing) {
      listEl(kind).innerHTML = `<div class="fm-hint">目录尚未加载${kind === "remote" ? "（需连接成功）" : ""}</div>`;
      return;
    }

    const rows = pane.listing.entries
      .map((entry) => {
        const selected = pane.selected?.path === entry.path;
        const icon = entry.is_dir ? "#i-fm-folder" : "#i-fm-file";
        const meta = entry.is_dir ? "" : formatBytes(entry.size);
        return `
        <button type="button" role="option" aria-selected="${selected}"
          class="fm-row${selected ? " is-selected" : ""}"
          data-path="${escapeHtml(entry.path)}" data-dir="${entry.is_dir ? "1" : "0"}"
          data-name="${escapeHtml(entry.name)}" title="${escapeHtml(entry.path)}">
          <svg class="fm-icon fm-row-icon ${entry.is_dir ? "is-dir" : ""}"><use href="${icon}"/></svg>
          <span class="fm-row-name">${escapeHtml(entry.name)}</span>
          <span class="fm-row-size">${meta}</span>
          <span class="fm-row-time">${formatModified(entry.modified_ms)}</span>
        </button>`;
      })
      .join("");

    const newFolderRow = pane.newFolderOpen
      ? `<div class="fm-newfolder">
           <svg class="fm-icon fm-row-icon is-dir"><use href="#i-fm-folder-plus"/></svg>
           <input class="fm-newfolder-input" type="text" placeholder="新文件夹名称" maxlength="200" />
           <button type="button" class="fm-primary fm-newfolder-ok" data-act="${kind}-mkdir-ok">创建</button>
           <button type="button" class="fm-secondary" data-act="${kind}-mkdir-cancel">取消</button>
         </div>`
      : "";

    listEl(kind).innerHTML =
      newFolderRow +
      (rows || `<div class="fm-hint">空文件夹</div>`);
    if (pane.newFolderOpen) {
      const input = listEl(kind).querySelector<HTMLInputElement>(".fm-newfolder-input");
      input?.focus();
    }

    selectedEl(kind).textContent = pane.selected
      ? pane.selected.is_dir
        ? `已选择文件夹：${pane.selected.name}`
        : `已选择：${pane.selected.name}（${formatBytes(pane.selected.size)}）`
      : "未选择文件";
    updateActionState();
  }

  function updateActionState(): void {
    const uploadButton = $('[data-act="upload"]') as HTMLButtonElement;
    const downloadButton = $('[data-act="download"]') as HTMLButtonElement;
    uploadButton.disabled =
      active !== null || !client.ready || !panes.local.selected || panes.local.selected.is_dir;
    downloadButton.disabled =
      active !== null || !client.ready || !panes.remote.selected || panes.remote.selected.is_dir;
    const cancelButton = $('[data-act="task-cancel"]') as HTMLButtonElement;
    cancelButton.disabled = active === null;
  }

  /* ---------------- 目录导航 ---------------- */

  async function navigate(kind: PaneKind, path: string): Promise<void> {
    const pane = panes[kind];
    pane.loading = true;
    pane.newFolderOpen = false;
    renderPane(kind);
    try {
      const listing: DirListing =
        kind === "local"
          ? await invoke<DirListing>("local_list_dir", { path })
          : await client.listDir(path);
      pane.listing = listing;
      pane.selected = null;
    } catch (error) {
      deps.onToast?.(`读取${kind === "local" ? "本机" : "远程"}目录失败：${(error as Error).message}`);
      if (!pane.listing) listEl(kind).innerHTML = `<div class="fm-hint fm-hint-error">目录读取失败</div>`;
    } finally {
      pane.loading = false;
      renderPane(kind);
    }
  }

  async function submitNewFolder(kind: PaneKind): Promise<void> {
    const pane = panes[kind];
    const input = listEl(kind).querySelector<HTMLInputElement>(".fm-newfolder-input");
    const name = input?.value.trim() ?? "";
    const parent = pane.listing?.path ?? "";
    if (!name) {
      input?.focus();
      return;
    }
    try {
      if (kind === "local") {
        await invoke("local_mkdir", { parent, name });
      } else {
        await client.mkdir(parent, name);
      }
      pane.newFolderOpen = false;
      deps.onToast?.("文件夹已创建");
      await navigate(kind, parent);
    } catch (error) {
      deps.onToast?.(`创建失败：${(error as Error).message}`);
    }
  }

  async function revealCurrent(kind: PaneKind): Promise<void> {
    const path = panes[kind].listing?.path;
    try {
      if (kind === "local") {
        await invoke("local_reveal", { path: path ?? null });
      } else if (path) {
        await client.reveal(path);
      }
    } catch (error) {
      deps.onToast?.(`打开失败：${(error as Error).message}`);
    }
  }

  /* ---------------- 任务条 ---------------- */

  const taskbar = $('[data-role="taskbar"]') as HTMLElement;
  const taskName = $('[data-role="task-name"]') as HTMLSpanElement;
  const taskPercent = $('[data-role="task-percent"]') as HTMLSpanElement;
  const taskDetail = $('[data-role="task-detail"]') as HTMLSpanElement;
  const progressBar = $('[data-role="progress-bar"]') as HTMLDivElement;
  const confirmBox = $('[data-role="confirm"]') as HTMLElement;
  const confirmText = $('[data-role="confirm-text"]') as HTMLSpanElement;
  const errorBox = $('[data-role="error"]') as HTMLElement;
  const errorText = $('[data-role="error-text"]') as HTMLSpanElement;

  function clearTaskHideTimer(): void {
    if (taskHideTimer) clearTimeout(taskHideTimer);
    taskHideTimer = null;
  }

  let confirmCallback: (() => void) | null = null;
  ($('[data-act="confirm-replace"]') as HTMLButtonElement).addEventListener("click", () => {
    const callback = confirmCallback;
    confirmCallback = null;
    confirmBox.hidden = true;
    callback?.();
  });

  function showConfirm(text: string, onReplace: () => void): void {
    confirmText.textContent = text;
    confirmCallback = onReplace;
    confirmBox.hidden = false;
  }

  function hideConfirm(): void {
    confirmCallback = null;
    confirmBox.hidden = true;
  }

  function showError(message: string): void {
    errorText.textContent = message;
    errorBox.hidden = false;
  }

  function hideError(): void {
    errorBox.hidden = true;
  }

  function renderProgress(progress: TaskProgress): void {
    clearTaskHideTimer();
    taskbar.hidden = false;
    taskName.textContent = `${progress.direction === "upload" ? "上传" : "下载"} · ${progress.name}`;
    const percent = progressPercent(progress);
    progressBar.style.width = `${percent}%`;

    if (progress.phase === "hashing") {
      taskPercent.textContent = "校验中";
      taskDetail.textContent = "正在计算文件 SHA-256";
    } else if (progress.phase === "connecting") {
      taskPercent.textContent = "准备中";
      taskDetail.textContent = progress.message ?? "等待对端就绪";
    } else if (progress.phase === "finalizing") {
      taskPercent.textContent = `${percent.toFixed(0)}%`;
      taskDetail.textContent = "正在校验并保存";
    } else if (progress.phase === "done") {
      taskPercent.textContent = "完成";
      taskDetail.textContent = progress.targetPath ? `已保存到 ${progress.targetPath}` : "传输完成";
      taskHideTimer = setTimeout(() => {
        if (!active) taskbar.hidden = true;
      }, 4000);
    } else if (progress.phase === "cancelled") {
      taskPercent.textContent = "已取消";
      taskDetail.textContent = "";
      taskHideTimer = setTimeout(() => {
        if (!active) taskbar.hidden = true;
      }, 2500);
    } else if (progress.phase === "error") {
      taskPercent.textContent = "失败";
      taskDetail.textContent = progress.message ?? "传输失败";
      showError(progress.message ?? "传输失败");
    } else {
      taskPercent.textContent = `${percent.toFixed(0)}%`;
      const speed = formatSpeed(
        progress.transferred / Math.max(0.05, (Date.now() - progress.startedAt) / 1000),
      );
      const eta = etaSeconds(progress);
      taskDetail.textContent =
        `${formatBytes(progress.transferred)} / ${formatBytes(progress.total)} · ${speed}` +
        (Number.isFinite(eta) ? ` · 剩余 ${formatEta(eta)}` : "");
    }
    updateActionState();
  }

  /* ---------------- 上传 / 下载动作 ---------------- */

  function runUpload(overwrite: boolean): void {
    const selected = panes.local.selected;
    const remoteParent = panes.remote.listing?.path;
    if (!selected || !remoteParent || active) return;
    hideError();
    hideConfirm();
    const handle = startUpload(client, {
      localPath: selected.path,
      remoteParent,
      overwrite,
      onProgress: renderProgress,
    });
    active = handle;
    updateActionState();
    void handle.done
      .then(() => {
        deps.onToast?.("文件已上传到远程目录");
        if (panes.remote.listing) void navigate("remote", panes.remote.listing.path);
      })
      .catch((error: Error & { code?: string }) => {
        if (error?.code === "exists") {
          showConfirm(`远程目录已存在「${selected.name}」，是否覆盖原文件？`, () => runUpload(true));
        } else if (error?.name !== "AbortError") {
          showError(error.message);
        }
      })
      .finally(() => {
        active = null;
        updateActionState();
      });
  }

  function runDownload(overwrite: boolean): void {
    const entry = panes.remote.selected;
    const localParent = panes.local.listing?.path;
    if (!entry || !localParent || active) return;
    hideError();
    hideConfirm();
    const handle = startDownload(client, {
      entry,
      localParent,
      overwrite,
      onProgress: renderProgress,
    });
    active = handle;
    updateActionState();
    void handle.done
      .then(() => {
        deps.onToast?.("文件已下载到本机目录");
        if (panes.local.listing) void navigate("local", panes.local.listing.path);
      })
      .catch((error: Error & { code?: string }) => {
        if (error?.code === "exists") {
          showConfirm(`本机目录已存在「${entry.name}」，是否覆盖原文件？`, () => runDownload(true));
        } else if (error?.name !== "AbortError") {
          showError(error.message);
        }
      })
      .finally(() => {
        active = null;
        updateActionState();
      });
  }

  /* ---------------- 事件委托 ---------------- */

  overlay.addEventListener("click", (event) => {
    const target = event.target as HTMLElement;
    const actionEl = target.closest<HTMLElement>("[data-act]");
    const rowEl = target.closest<HTMLElement>(".fm-row");

    if (actionEl) {
      const action = actionEl.dataset.act;
      switch (action) {
        case "close":
          close();
          break;
        case "upload":
          runUpload(false);
          break;
        case "download":
          runDownload(false);
          break;
        case "task-cancel":
          active?.abort.abort();
          break;
        case "confirm-replace":
          // 处理器由 showConfirm 注册的一次性按钮监听器负责。
          break;
        case "confirm-cancel":
          hideConfirm();
          break;
        case "local-go":
          void navigate("local", pathInput("local").value.trim());
          break;
        case "remote-go":
          void navigate("remote", pathInput("remote").value.trim());
          break;
        case "local-home":
          void navigate("local", panes.local.listing?.home ?? "");
          break;
        case "remote-home":
          void navigate("remote", panes.remote.listing?.home ?? "");
          break;
        case "local-up":
          if (panes.local.listing?.parent) void navigate("local", panes.local.listing.parent);
          break;
        case "remote-up":
          if (panes.remote.listing?.parent) void navigate("remote", panes.remote.listing.parent);
          break;
        case "local-refresh":
          if (panes.local.listing) void navigate("local", panes.local.listing.path);
          else void navigate("local", "");
          break;
        case "remote-refresh":
          if (panes.remote.listing) void navigate("remote", panes.remote.listing.path);
          else void navigate("remote", "");
          break;
        case "local-mkdir":
          panes.local.newFolderOpen = true;
          renderPane("local");
          break;
        case "remote-mkdir":
          panes.remote.newFolderOpen = true;
          renderPane("remote");
          break;
        case "local-mkdir-ok":
          void submitNewFolder("local");
          break;
        case "remote-mkdir-ok":
          void submitNewFolder("remote");
          break;
        case "local-mkdir-cancel":
          panes.local.newFolderOpen = false;
          renderPane("local");
          break;
        case "remote-mkdir-cancel":
          panes.remote.newFolderOpen = false;
          renderPane("remote");
          break;
        case "local-reveal":
          void revealCurrent("local");
          break;
        case "remote-reveal":
          void revealCurrent("remote");
          break;
        default:
          break;
      }
      return;
    }

    if (rowEl) {
      // 目录行单击不选中、不重渲染（重建节点会让随后的 dblclick 丢失目标）；双击进入目录。
      if (rowEl.dataset.dir === "1") return;
      const kind = rowEl.closest<HTMLElement>(".fm-pane")?.dataset.pane as PaneKind | undefined;
      if (!kind) return;
      const entry: FileEntry = {
        name: rowEl.dataset.name ?? "",
        path: rowEl.dataset.path ?? "",
        is_dir: false,
        size: 0,
        modified_ms: null,
      };
      panes[kind].selected = entry;
      renderPane(kind);
    }
  });

  // 双击目录进入；双击文件等同选中（下载/上传仍需点底部按钮，避免误触传输）。
  overlay.addEventListener("dblclick", (event) => {
    const rowEl = (event.target as HTMLElement).closest<HTMLElement>(".fm-row");
    if (!rowEl || rowEl.dataset.dir !== "1") return;
    const kind = rowEl.closest<HTMLElement>(".fm-pane")?.dataset.pane as PaneKind | undefined;
    if (kind) void navigate(kind, rowEl.dataset.path ?? "");
  });

  overlay.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      const target = event.target as HTMLElement;
      if (target.classList.contains("fm-newfolder-input")) return; // 输入框内 Esc 由下方处理
      close();
      return;
    }
    if (event.key === "Enter" && (event.target as HTMLElement).classList.contains("fm-path-input")) {
      const kind = (event.target as HTMLElement).closest<HTMLElement>(".fm-pane")?.dataset
        .pane as PaneKind | undefined;
      if (kind) void navigate(kind, pathInput(kind).value.trim());
    }
    if (
      event.key === "Enter" &&
      (event.target as HTMLElement).classList.contains("fm-newfolder-input")
    ) {
      const kind = (event.target as HTMLElement).closest<HTMLElement>(".fm-pane")?.dataset
        .pane as PaneKind | undefined;
      if (kind) void submitNewFolder(kind);
    }
    if (
      event.key === "Escape" &&
      (event.target as HTMLElement).classList.contains("fm-newfolder-input")
    ) {
      const kind = (event.target as HTMLElement).closest<HTMLElement>(".fm-pane")?.dataset
        .pane as PaneKind | undefined;
      if (kind) {
        panes[kind].newFolderOpen = false;
        renderPane(kind);
      }
    }
  });

  /* ---------------- 开关与生命周期 ---------------- */

  const channelState = $('[data-role="channel-state"]') as HTMLSpanElement;

  function setChannelOpen(open: boolean): void {
    channelState.textContent = open ? "远程通道已连接" : "文件通道未连接";
    channelState.classList.toggle("is-off", !open);
    updateActionState();
    if (open && !overlay.hidden && !panes.remote.listing) void navigate("remote", "");
  }

  function open(): void {
    overlay.hidden = false;
    if (!panes.local.listing) void navigate("local", "");
    if (!panes.remote.listing && client.ready) void navigate("remote", "");
    setChannelOpen(client.ready);
  }

  function close(): void {
    overlay.hidden = true;
  }

  function dispose(): void {
    active?.abort.abort();
    active = null;
    clearTaskHideTimer();
    client.dispose();
    overlay.hidden = true;
  }

  setChannelOpen(client.ready);

  return {
    open,
    close,
    dispose,
    handleRaw: (data) => client.handleRaw(data),
    setChannelOpen,
  };
}
