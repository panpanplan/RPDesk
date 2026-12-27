import { invoke } from "@tauri-apps/api/core";

type Device = { id: string; name: string; online: boolean; current: boolean };
type AccountData =
  | { kind: "profile"; username: string }
  | { kind: "devices"; devices: Device[] }
  | { kind: "done" };
type Action =
  | { action: "login" | "register"; username: string; password: string }
  | { action: "logout" | "list" }
  | { action: "link_current"; name: string }
  | { action: "rename"; id: string; name: string }
  | { action: "remove"; id: string };

const element = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const call = (action: Action) => invoke<AccountData>("account_action", { action });
let username: string | null = null;
let online = false;
let busy = false;
let generation = 0;
let devices: Device[] = [];
let selectDevice: (id: string) => void;

function status(message: string, error = false) {
  const node = element("account-status");
  node.textContent = message;
  node.classList.toggle("error", error);
}

function updateControls() {
  element("account-user").textContent = username ?? (online ? "未登录" : "信令离线");
  element("account-form").hidden = !!username;
  element("account-panel").hidden = !username;
  document.querySelectorAll<HTMLButtonElement | HTMLInputElement>(".account-card button, .account-card input")
    .forEach(node => {
      node.disabled = busy || !online || node.dataset.unavailable === "true";
    });
}

function makeButton(label: string, handler: () => void, style = "secondary-button") {
  const button = document.createElement("button");
  button.type = "button";
  button.className = style;
  button.textContent = label;
  button.addEventListener("click", handler);
  return button;
}

function renderDevices() {
  const list = element("account-devices");
  const query = element<HTMLInputElement>("device-search").value.trim().toLowerCase();
  const visible = devices.filter(d => (d.name + " " + d.id).toLowerCase().includes(query));
  element("device-count").textContent = String(devices.length);
  list.replaceChildren();
  if (!visible.length) {
    const empty = document.createElement("div");
    empty.className = "device-empty";
    empty.textContent = query ? "没有匹配的设备，请尝试其他名称或识别码。" : "还没有绑定设备。请在各设备上登录并绑定本机。";
    list.append(empty);
    return;
  }
  for (const device of visible) {
    const row = document.createElement("article");
    row.className = "account-device";
    const header = document.createElement("div");
    header.className = "device-card-header";
    const icon = document.createElement("span");
    icon.className = "device-card-icon";
    icon.innerHTML = '<svg class="icon" aria-hidden="true"><use href="#i-monitor"/></svg>';
    const identity = document.createElement("div");
    identity.className = "device-identity";
    const title = document.createElement("strong");
    title.textContent = device.name + (device.current ? "（本机）" : "");
    const detail = document.createElement("small");
    detail.textContent = device.id.replace(/(\d{3})(?=\d)/g, "$1 ");
    identity.append(title, detail);
    header.append(icon, identity);
    const state = document.createElement("span");
    state.className = "device-presence " + (device.online ? "is-online" : "");
    state.textContent = device.online ? "在线" : "离线";
    header.append(state);
    const actions = document.createElement("div");
    actions.className = "device-card-actions";
    const editor = document.createElement("div");
    editor.className = "device-editor";
    editor.hidden = true;
    const edit = makeButton("重命名", () => {
      editor.replaceChildren();
      editor.hidden = false;
      const form = document.createElement("form");
      form.className = "device-edit-form";
      const input = document.createElement("input");
      input.value = device.name;
      input.maxLength = 64;
      input.required = true;
      input.setAttribute("aria-label", "设备名称");
      const save = document.createElement("button");
      save.type = "submit";
      save.className = "secondary-button";
      save.textContent = "保存";
      form.append(input, save, makeButton("取消", () => { editor.hidden = true; }));
      form.addEventListener("submit", e => {
        e.preventDefault();
        void run(async () => { await call({ action: "rename", id: device.id, name: input.value }); await refresh(); });
      });
      editor.append(form);
      input.focus();
      input.select();
    });
    const remove = makeButton("解绑", () => {
      editor.replaceChildren();
      editor.hidden = false;
      const text = document.createElement("p");
      text.textContent = "确认从账号解绑此设备？";
      const controls = document.createElement("div");
      controls.className = "settings-save";
      controls.append(makeButton("确认解绑", () => {
        void run(async () => { await call({ action: "remove", id: device.id }); await refresh(); });
      }, "danger-button"), makeButton("取消", () => { editor.hidden = true; }));
      editor.append(text, controls);
    });
    if (!device.current) {
      const connect = makeButton("连接", () => selectDevice(device.id), "device-connect");
      connect.dataset.unavailable = String(!device.online);
      actions.append(connect);
    }
    actions.append(edit, remove);
    row.append(header, actions, editor);
    list.append(row);
  }
  updateControls();
}

async function refresh() {
  const data = await call({ action: "list" });
  if (data.kind === "devices") {
    devices = data.devices;
    renderDevices();
  }
}

async function run(work: () => Promise<void>) {
  if (busy || !online) return;
  busy = true;
  const version = generation;
  updateControls();
  status("处理中…");
  try {
    await work();
    if (version === generation) status("");
  } catch (error) {
    if (version === generation) status(String(error), true);
  } finally {
    busy = false;
    updateControls();
  }
}

export function setAccountOnline(value: boolean) {
  if (online === value) return;
  online = value;
  if (!value) {
    generation++;
    username = null;
    devices = [];
    element("account-devices").replaceChildren();
    element<HTMLInputElement>("account-password").value = "";
    element<HTMLInputElement>("device-search").value = "";
    status("信令连接已断开，重新连接后请登录。");
  } else {
    status("");
  }
  updateControls();
}

export function initAccount(onSelect: (id: string) => void) {
  selectDevice = onSelect;
  element<HTMLFormElement>("account-form").addEventListener("submit", e => {
    e.preventDefault();
    const submitter = (e as SubmitEvent).submitter as HTMLButtonElement | null;
    const name = element<HTMLInputElement>("account-name").value;
    const passwordField = element<HTMLInputElement>("account-password");
    const password = passwordField.value;
    const action = submitter?.value === "register" ? "register" : "login";
    const version = generation;
    void run(async () => {
      try {
        const data = await call({ action, username: name, password });
        if (version !== generation) return;
        if (data.kind === "profile") {
          username = data.username;
          await refresh();
        }
      } finally { passwordField.value = ""; }
    });
  });
  element<HTMLFormElement>("link-form").addEventListener("submit", e => {
    e.preventDefault();
    const name = element<HTMLInputElement>("device-name").value;
    void run(async () => { await call({ action: "link_current", name }); await refresh(); });
  });
  element("device-search").addEventListener("input", renderDevices);
  element("refresh-devices").addEventListener("click", () => void run(refresh));
  element("account-logout").addEventListener("click", () => void run(async () => {
    await call({ action: "logout" });
    username = null;
    devices = [];
    element("account-devices").replaceChildren();
    element<HTMLInputElement>("device-search").value = "";
  }));
  updateControls();
}
