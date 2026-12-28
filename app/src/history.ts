/**
 * 连接记录的唯一持久化入口。主窗口负责渲染，会话窗口在认证成功后写入；
 * 两个 Tauri 窗口同源，共享同一份 localStorage。
 */
export type Peer = { id: string; last: number; favorite: boolean };

export const HISTORY_KEY = "rpdesk.connectionHistory";
const MAX_RECENT = 30;

export function loadPeers(): Peer[] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(HISTORY_KEY) ?? "[]");
    if (!Array.isArray(stored)) return [];
    return stored.filter((p): p is Peer =>
      p && typeof p.id === "string" && /^\d{9}$/.test(p.id)
      && typeof p.last === "number" && typeof p.favorite === "boolean");
  } catch {
    return [];
  }
}

export function persistPeers(peers: Peer[]): void {
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(peers));
  } catch { /* Storage may be unavailable. */ }
}

/** 新增/刷新一条连接记录，收藏项永久保留，普通记录最多保留 MAX_RECENT 条。 */
export function rememberPeer(id: string): Peer[] {
  const peers = loadPeers();
  const old = peers.find(p => p.id === id);
  const next = [{ id, last: Date.now(), favorite: old?.favorite ?? false }, ...peers.filter(p => p.id !== id)];
  const trimmed = [
    ...next.filter(p => p.favorite),
    ...next.filter(p => !p.favorite).slice(0, MAX_RECENT),
  ].sort((a, b) => b.last - a.last);
  persistPeers(trimmed);
  return trimmed;
}

export function togglePeerFavorite(id: string): Peer[] {
  const peers = loadPeers().map(p => p.id === id ? { ...p, favorite: !p.favorite } : p);
  persistPeers(peers);
  return peers;
}
