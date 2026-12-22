import { invoke } from "@tauri-apps/api/core";

const video = document.getElementById("screen") as HTMLVideoElement;
const connectBtn = document.getElementById("connect") as HTMLButtonElement;
const disconnectBtn = document.getElementById("disconnect") as HTMLButtonElement;
const statusEl = document.getElementById("status") as HTMLSpanElement;

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;

function send(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

function waitIceComplete(pc: RTCPeerConnection): Promise<void> {
  if (pc.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const check = () => {
      if (pc.iceGatheringState === "complete") {
        pc.removeEventListener("icegatheringstatechange", check);
        resolve();
      }
    };
    pc.addEventListener("icegatheringstatechange", check);
    setTimeout(resolve, 3000); // 兜底：3s 后带着已有候选继续
  });
}

async function connect() {
  statusEl.textContent = "连接中…";
  pc = new RTCPeerConnection({ iceServers: [] });
  pc.addTransceiver("video", { direction: "recvonly" });
  dc = pc.createDataChannel("input");
  dc.onopen = () => (statusEl.textContent = "已连接（输入通道就绪）");
  pc.ontrack = (e) => {
    video.srcObject = e.streams[0];
    video.play().catch(() => {});
  };
  pc.oniceconnectionstatechange = () => {
    if (pc?.iceConnectionState === "failed" || pc?.iceConnectionState === "disconnected") {
      statusEl.textContent = "连接断开";
    }
  };

  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await waitIceComplete(pc);
  const answer = await invoke<string>("loopback_connect", { sdp: pc.localDescription!.sdp });
  await pc.setRemoteDescription({ type: "answer", sdp: answer });

  connectBtn.disabled = true;
  disconnectBtn.disabled = false;
}

function disconnect() {
  invoke("loopback_stop").catch(() => {});
  pc?.close();
  pc = null;
  dc = null;
  video.srcObject = null;
  connectBtn.disabled = false;
  disconnectBtn.disabled = true;
  statusEl.textContent = "未连接";
}

connectBtn.addEventListener("click", () => connect().catch((e) => (statusEl.textContent = `失败: ${e}`)));
disconnectBtn.addEventListener("click", disconnect);

// 输入捕获：仅在会话激活时发送
video.addEventListener("mousemove", (e) => {
  const r = video.getBoundingClientRect();
  send({ type: "mouse_move", x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height });
});
video.addEventListener("mousedown", (e) => {
  e.preventDefault();
  send({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: true });
});
video.addEventListener("mouseup", (e) => {
  send({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: false });
});
video.addEventListener("wheel", (e) => {
  e.preventDefault();
  send({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY });
}, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());

window.addEventListener("keydown", (e) => {
  if (!dc || dc.readyState !== "open") return;
  e.preventDefault();
  send({ type: "key", code: e.code, pressed: true });
});
window.addEventListener("keyup", (e) => {
  if (!dc || dc.readyState !== "open") return;
  e.preventDefault();
  send({ type: "key", code: e.code, pressed: false });
});