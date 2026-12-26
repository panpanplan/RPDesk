const MAX_FILE_BYTES = 32 * 1024 * 1024;
const CHUNK_BYTES = 32 * 1024;

type Reply = { type: "ack"; received: number } | { type: "complete" | "cancelled" } | { type: "error"; message: string };

function exchange(
  channel: RTCDataChannel, data: string | ArrayBuffer, accepts: (reply: Reply) => boolean,
  signal?: AbortSignal, timeout = 60_000,
): Promise<Reply> {
  return new Promise((resolve, reject) => {
    if (channel.readyState !== "open" || signal?.aborted) { reject(new Error("传输已中断")); return; }
    const cleanup = () => {
      clearTimeout(timer);
      channel.removeEventListener("message", onMessage);
      channel.removeEventListener("close", onClose);
      signal?.removeEventListener("abort", onAbort);
    };
    const fail = (message: string) => { cleanup(); reject(new Error(message)); };
    const onClose = () => fail("文件通道已关闭");
    const onAbort = () => fail("传输已取消");
    const onMessage = (event: MessageEvent) => {
      let reply: Reply;
      try { reply = JSON.parse(String(event.data)) as Reply; } catch { fail("文件响应格式无效"); return; }
      if (reply.type === "error") { fail(reply.message); return; }
      if (accepts(reply)) { cleanup(); resolve(reply); }
    };
    const timer = setTimeout(() => fail("文件传输超时"), timeout);
    channel.addEventListener("message", onMessage);
    channel.addEventListener("close", onClose);
    signal?.addEventListener("abort", onAbort, { once: true });
    try {
      if (typeof data === "string") channel.send(data);
      else channel.send(data);
    } catch (error) { fail(String(error)); }
  });
}

export async function sendFile(
  channel: RTCDataChannel, file: File, signal: AbortSignal, progress: (received: number, total: number) => void,
): Promise<void> {
  if (file.size > MAX_FILE_BYTES) throw new Error("文件不能超过 32 MiB");
  if (!crypto.subtle) throw new Error("当前环境无法计算 SHA-256");
  const bytes = await file.arrayBuffer();
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  const sha256 = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join("");
  let started = false;
  let completed = false;
  try {
    if (signal.aborted) throw new Error("传输已取消");
    started = true;
    await exchange(channel, JSON.stringify({ type: "start", name: file.name, size: file.size, sha256 }),
      r => r.type === "ack" && r.received === 0, signal);
    for (let offset = 0; offset < bytes.byteLength;) {
      const end = Math.min(offset + CHUNK_BYTES, bytes.byteLength);
      await exchange(channel, bytes.slice(offset, end), r => r.type === "ack" && r.received === end, signal);
      offset = end;
      progress(offset, bytes.byteLength);
    }
    await exchange(channel, JSON.stringify({ type: "finish" }), r => r.type === "complete", signal);
    completed = true;
  } finally {
    if (started && !completed && channel.readyState === "open") {
      try {
        await exchange(channel, JSON.stringify({ type: "cancel" }), r => r.type === "cancelled", undefined, 10_000);
      } catch { /* The channel may already be unavailable. */ }
    }
  }
}
