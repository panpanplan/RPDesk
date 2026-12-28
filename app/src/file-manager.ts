/**
 * 文件管理 IO 层：封装 files DataChannel 的请求/响应路由，以及上传/下载单任务编排。
 * 视图层（file-manager-panel.ts）只与本模块的类和函数打交道。
 */
import { invoke } from "@tauri-apps/api/core";
import {
  baseName,
  bytesToHex,
  hexToBytes,
  type DirListing,
  type FileEntry,
  type FileErrorMessage,
  type TaskProgress,
} from "./file-manager-core";

interface PendingRequest {
  resolve: (message: Record<string, unknown>) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

type DownloadEvent =
  | { kind: "started"; reqId: number; name: string; size: number }
  | { kind: "chunk"; bytes: Uint8Array }
  | { kind: "completed"; reqId: number; sha256: string };

export interface TransferHandle {
  abort: AbortController;
  done: Promise<void>;
}

/** 包装 files 通道：JSON RPC（req_id 匹配）、下载事件串行队列、上传 ACK 等待。 */
export class RemoteFileClient {
  private nextId = 1;
  private readonly pending = new Map<number, PendingRequest>();
  private ackWaiter: { resolve: () => void; reject: (error: Error) => void } | null = null;
  private readonly downloadQueue: DownloadEvent[] = [];
  private downloadPumping = false;

  /** 下载事件接收器（由 startDownload 设置）；事件经串行队列逐个 await，保证落盘顺序。 */
  downloadSink: ((event: DownloadEvent) => Promise<void> | void) | null = null;
  /** 不匹配任何 RPC 的全局错误（传输级错误）。 */
  onGlobalError: ((error: FileErrorMessage) => void) | null = null;

  constructor(private readonly getChannel: () => RTCDataChannel | null) {}

  get ready(): boolean {
    return this.getChannel()?.readyState === "open";
  }

  private channel(): RTCDataChannel {
    const channel = this.getChannel();
    if (!channel || channel.readyState !== "open") {
      throw new Error("文件通道尚未就绪，请连接成功后再试");
    }
    return channel;
  }

  sendJson(payload: unknown): void {
    this.channel().send(JSON.stringify(payload));
  }

  sendBinary(bytes: Uint8Array): void {
    // 复制到由普通 ArrayBuffer 支撑的新视图，规避 SharedArrayBuffer 泛型不匹配，也避免共享缓冲。
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    this.channel().send(copy);
  }

  /** session.ts 把 files.onmessage 的 event.data 原样转发到这里。 */
  handleRaw(data: unknown): void {
    if (data instanceof ArrayBuffer) {
      this.enqueueDownload({ kind: "chunk", bytes: new Uint8Array(data) });
      return;
    }
    if (typeof data !== "string") return;
    let message: Record<string, unknown>;
    try {
      message = JSON.parse(data) as Record<string, unknown>;
    } catch {
      return;
    }
    switch (message.type) {
      case "dir_listing":
      case "operation_ok": {
        const reqId = Number(message.req_id);
        const pending = this.pending.get(reqId);
        if (pending) {
          clearTimeout(pending.timer);
          this.pending.delete(reqId);
          pending.resolve(message);
        }
        break;
      }
      case "download_started":
        this.enqueueDownload({
          kind: "started",
          reqId: Number(message.req_id),
          name: String(message.name ?? ""),
          size: Number(message.size ?? 0),
        });
        break;
      case "download_completed":
        this.enqueueDownload({
          kind: "completed",
          reqId: Number(message.req_id),
          sha256: String(message.sha256 ?? ""),
        });
        break;
      case "ack":
        this.ackWaiter?.resolve();
        this.ackWaiter = null;
        break;
      case "error": {
        const error = message as unknown as FileErrorMessage;
        const pending = error.req_id ? this.pending.get(error.req_id) : undefined;
        if (pending) {
          clearTimeout(pending.timer);
          this.pending.delete(error.req_id);
          pending.reject(Object.assign(new Error(error.message), { code: error.code ?? null }));
        } else {
          this.ackWaiter?.reject(new Error(error.message));
          this.ackWaiter = null;
          this.onGlobalError?.(error);
        }
        break;
      }
      default:
        break;
    }
  }

  request<T = DirListing>(payload: Record<string, unknown>, timeoutMs = 20_000): Promise<T> {
    const reqId = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.delete(reqId)) reject(new Error("远程文件服务响应超时"));
      }, timeoutMs);
      this.pending.set(reqId, {
        resolve: (message) => resolve(message as unknown as T),
        reject,
        timer,
      });
      try {
        this.sendJson({ ...payload, req_id: reqId });
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(reqId);
        reject(error as Error);
      }
    });
  }

  /** 分配一个线协议 req_id（用于不走 RPC 回执表的下载启动消息）。 */
  allocateId(): number {
    return this.nextId++;
  }

  listDir(path: string): Promise<DirListing> {
    return this.request<DirListing>({ type: "list_dir", path });
  }

  mkdir(parent: string, name: string): Promise<{ path?: string }> {
    return this.request({ type: "mkdir", parent, name });
  }

  reveal(path: string): Promise<void> {
    return this.request({ type: "reveal_path", path });
  }

  /** 停等：等待被控端对当前分块累计字节的 Ack。 */
  waitForAck(signal?: AbortSignal): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      if (signal?.aborted) {
        reject(new DOMException("传输已取消", "AbortError"));
        return;
      }
      const onAbort = () => {
        this.ackWaiter = null;
        reject(new DOMException("传输已取消", "AbortError"));
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      this.ackWaiter = {
        resolve: () => {
          signal?.removeEventListener("abort", onAbort);
          resolve();
        },
        reject: (error) => {
          signal?.removeEventListener("abort", onAbort);
          reject(error);
        },
      };
    });
  }

  cancelRemote(): void {
    try {
      this.sendJson({ type: "cancel_transfer", req_id: 0 });
    } catch {
      /* 通道已关闭时无需取消。 */
    }
  }

  dispose(): void {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(new Error("会话已关闭"));
    }
    this.pending.clear();
    this.ackWaiter = null;
    this.downloadSink = null;
    this.downloadQueue.length = 0;
  }

  private enqueueDownload(event: DownloadEvent): void {
    this.downloadQueue.push(event);
    void this.pumpDownload();
  }

  private async pumpDownload(): Promise<void> {
    if (this.downloadPumping) return;
    this.downloadPumping = true;
    try {
      while (this.downloadQueue.length > 0) {
        const event = this.downloadQueue.shift();
        if (event && this.downloadSink) await this.downloadSink(event);
      }
    } finally {
      this.downloadPumping = false;
    }
  }
}

/* ---------------- 上传：本机文件 → 远程目录 ---------------- */

export interface UploadParams {
  localPath: string;
  remoteParent: string;
  overwrite: boolean;
  onProgress: (progress: TaskProgress) => void;
}

export function startUpload(client: RemoteFileClient, params: UploadParams): TransferHandle {
  const abort = new AbortController();
  const name = baseName(params.localPath);
  const startedAt = Date.now();
  const emit = (patch: Partial<TaskProgress> & { phase: TaskProgress["phase"] }) =>
    params.onProgress({
      direction: "upload",
      name,
      startedAt,
      transferred: 0,
      total: 0,
      ...patch,
    });

  const done = (async () => {
    emit({ phase: "hashing", message: "正在校验本机文件" });
    const sha256 = await invoke<string>("local_hash_file", { path: params.localPath });
    if (abort.signal.aborted) throw new DOMException("传输已取消", "AbortError");

    const handle = await invoke<{ id: number; size: number }>("local_open_read", {
      path: params.localPath,
    });
    let readClosed = false;
    const closeRead = () => {
      if (readClosed) return;
      readClosed = true;
      void invoke("local_close_read", { id: handle.id }).catch(() => {});
    };

    try {
      emit({ phase: "connecting", total: handle.size });
      await client.request({
        type: "begin_upload",
        parent: params.remoteParent,
        name,
        size: handle.size,
        sha256,
        overwrite: params.overwrite,
      });

      let offset = 0;
      emit({ phase: "transferring", transferred: 0, total: handle.size });
      while (!abort.signal.aborted) {
        const hex = await invoke<string>("local_read_chunk", { id: handle.id });
        if (!hex) break;
        const bytes = hexToBytes(hex);
        client.sendBinary(bytes);
        offset += bytes.length;
        await client.waitForAck(abort.signal);
        emit({ phase: "transferring", transferred: offset, total: handle.size });
      }
      if (abort.signal.aborted) {
        client.cancelRemote();
        throw new DOMException("传输已取消", "AbortError");
      }
      emit({ phase: "finalizing", transferred: offset, total: handle.size });
      await client.request({ type: "end_upload" });
      emit({
        phase: "done",
        transferred: handle.size,
        total: handle.size,
        targetPath: params.remoteParent,
      });
    } catch (error) {
      if (abort.signal.aborted) {
        client.cancelRemote();
        emit({ phase: "cancelled", message: "已取消" });
      } else {
        emit({ phase: "error", message: (error as Error).message });
      }
      throw error;
    } finally {
      closeRead();
    }
  })();

  return { abort, done };
}

/* ---------------- 下载：远程文件 → 本机目录 ---------------- */

export interface DownloadParams {
  entry: FileEntry;
  localParent: string;
  overwrite: boolean;
  onProgress: (progress: TaskProgress) => void;
}

export function startDownload(client: RemoteFileClient, params: DownloadParams): TransferHandle {
  const abort = new AbortController();
  const { entry } = params;
  const startedAt = Date.now();
  const emit = (patch: Partial<TaskProgress> & { phase: TaskProgress["phase"] }) =>
    params.onProgress({
      direction: "download",
      name: entry.name,
      startedAt,
      transferred: 0,
      total: entry.size,
      ...patch,
    });

  const done = (async () => {
    emit({ phase: "connecting", message: "准备本机保存位置" });
    // 先在本机创建写会话：重名且未确认覆盖时这里以 code=exists reject。
    let writeId = await invoke<number>("local_open_write", {
      parent: params.localParent,
      name: entry.name,
      overwrite: params.overwrite,
    });

    let received = 0;
    let settleCompleted: () => void = () => {};
    let rejectCompleted: (error: unknown) => void = () => {};
    const completed = new Promise<void>((resolve, reject) => {
      settleCompleted = resolve;
      rejectCompleted = reject;
    });

    const onAbort = () => {
      client.cancelRemote();
      void invoke("local_cancel_write", { id: writeId }).catch(() => {});
      rejectCompleted(new DOMException("传输已取消", "AbortError"));
    };
    abort.signal.addEventListener("abort", onAbort, { once: true });

    client.downloadSink = async (event) => {
      if (abort.signal.aborted) return;
      if (event.kind === "started") {
        emit({ phase: "transferring", transferred: 0, total: event.size || entry.size });
        return;
      }
      if (event.kind === "chunk") {
        await invoke("local_write_chunk", {
          id: writeId,
          dataHex: bytesToHex(event.bytes),
        });
        received += event.bytes.length;
        // 落盘成功后才 ACK，对被控端形成停等流控。
        client.sendJson({ type: "ack", received });
        emit({ phase: "transferring", transferred: received, total: entry.size });
        return;
      }
      // completed：校验并原子发布到左栏选定目录。
      const finalPath = await invoke<string>("local_finish_write", {
        id: writeId,
        expectedSha256: event.sha256,
      });
      writeId = -1;
      client.downloadSink = null;
      emit({
        phase: "done",
        transferred: received,
        total: entry.size,
        targetPath: finalPath,
        message: finalPath,
      });
      settleCompleted();
    };

    client.onGlobalError = (error) => {
      client.downloadSink = null;
      rejectCompleted(new Error(error.message));
    };

    try {
      // BeginDownload 必须带 req_id；其响应是 DownloadStarted + 二进制块流，不走 request() 回执表。
      client.sendJson({ type: "begin_download", req_id: client.allocateId(), path: entry.path });
      await completed;
    } catch (error) {
      if (writeId !== -1) {
        await invoke("local_cancel_write", { id: writeId }).catch(() => {});
      }
      if (abort.signal.aborted || (error as Error).name === "AbortError") {
        emit({ phase: "cancelled", message: "已取消" });
      } else {
        emit({ phase: "error", message: (error as Error).message });
      }
      throw error;
    } finally {
      abort.signal.removeEventListener("abort", onAbort);
      if (client.onGlobalError) client.onGlobalError = null;
      if (client.downloadSink) client.downloadSink = null;
    }
  })();

  return { abort, done };
}
