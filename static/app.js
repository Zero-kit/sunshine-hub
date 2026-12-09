import { mountDropdowns } from "./dropdown.js";
import { api, byId, confirmHostRemoval, pairWebStream, updateMessage } from "./panel/shared.js";
import { paintHostState, status, streamCleanupMessage } from "./panel/host-state.js";
import { bindDiscoverySettings, paintDiscoveryStatus } from "./panel/discovery.js";
import { bindPairingDialogs } from "./panel/pairing.js";
import { bindSunshineManagement } from "./panel/sunshine.js";

const feedback = byId("feedback");
const hostsPanel = byId("hosts");
const hostSummary = document.querySelector(".summary");
const hostTemplate = byId("host-template");
const addDialog = byId("add-dialog");
const hubAccountDialog = byId("hub-account-dialog");
const hubAccountForm = byId("hub-account-form");
const hubAccountFields = hubAccountForm.querySelector("fieldset");
const manageHubAccount = byId("manage-hub-account");
const renameDialog = byId("rename-dialog");
const renameForm = byId("rename-form");
const addForm = byId("add-form");
const resolutionDialog = byId("resolution-dialog");
const resolutionForm = byId("resolution-form");
const resolutionChoice = byId("resolution-choice");
const resolutionCustom = byId("resolution-custom");
const resolutionWidth = byId("resolution-width");
const resolutionHeight = byId("resolution-height");
const enableWatchDialog = byId("enable-watch-dialog");
const enableWatchForm = byId("enable-watch-form");
const enableWatchSubmit = enableWatchForm.querySelector(".submit");
const watchAppsDialog = byId("watch-apps-dialog");
const watchAppsList = byId("watch-apps-list");
const watchAppsMessage = byId("watch-apps-message");
const watchAppsRepair = byId("watch-apps-repair");
const watchAppsRetry = byId("watch-apps-retry");
const scanButton = byId("scan");
const logout = byId("logout");
const time = new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "short" });
const sources = { mdns: "mDNS", scan: "网段扫描", manual: "手动添加" };
let resolutionHostId = null;
let enableWatchHost = null;
let watchPairing = false;
let watchAppsRequest;
let returnFromWatchApps;
let accountLookup = null;
let renaming = null;
let hostRequest = 0;
let refreshTimer = null;
const streamChoices = new Map();
const streamQualities = new Map();
const cardHosts = new WeakMap();
const dropdowns = mountDropdowns();
const videoCodecs = new Set(["auto", "h264", "h265", "av1"]);

function empty(title, description) {
  const element = document.createElement("div");
  element.className = "empty";
  const icon = hostTemplate.content.querySelector(".device").cloneNode(true);
  const heading = document.createElement("h3");
  const detail = document.createElement("p");
  heading.textContent = title;
  detail.textContent = description;
  element.append(icon, heading, detail);
  hostsPanel.replaceChildren(element);
}

function desktopPath(id) {
  return "/watch/desktop/" + encodeURIComponent(id);
}

function streamChoice(id) {
  let value;
  try { value = localStorage.getItem("hub.stream.resolution." + id); } catch {}
  value = streamChoices.get(id) ?? value;
  return /^(720p|1080p|1440p|4k|\d{3,4}x\d{3,4})$/.test(value) ? value : "1080p";
}

function streamLink(id, choice) {
  const query = new URLSearchParams({ resolution: choice });
  const quality = streamQuality(id);
  if (quality.fps) query.set("fps", quality.fps);
  if (quality.bitrate) query.set("bitrate", quality.bitrate * 1000);
  if (videoCodecs.has(quality.codec)) query.set("codec", quality.codec);
  if (quality.transport) query.set("transport", quality.transport);
  if (quality.hdr) query.set("hdr", "true");
  return desktopPath(id) + "?" + query;
}

function streamQuality(id) {
  if (streamQualities.has(id)) return streamQualities.get(id);
  try { return JSON.parse(localStorage.getItem("hub.stream.quality." + id)) || {}; }
  catch { return {}; }
}

function paintStreamChoice(group, id, choice) {
  group.querySelector(".action-watch").href = streamLink(id, choice);
  const button = group.querySelector(".action-resolution");
  const label = choice === "4k" ? "4K" : choice.replace("x", " × ");
  button.textContent = label;
  button.setAttribute("aria-label", "串流画质，当前 " + label);
}

function paintResolutionDialog() {
  const custom = resolutionChoice.value === "custom";
  resolutionCustom.hidden = !custom;
  resolutionCustom.disabled = !custom;
}

function paintCodecSettings() {
  const { codec, transport, hdr } = resolutionForm.elements;
  const av1 = codec.value === "av1";
  if (av1 && transport.value === "websocket") transport.value = "webrtc";
  transport.querySelector('option[value="websocket"]').disabled = av1;
  dropdowns.get(transport)?.();
  hdr.disabled = av1 || codec.value === "h264";
  const hint = byId("stream-codec-hint");
  hint.textContent = av1 ? "AV1 使用 WebRTC 和 SDR，需要浏览器与 Sunshine 都支持。"
    : codec.value === "h265" ? "H.265 需要浏览器与 Sunshine 都支持。WebSocket 无法解码时，本次自动改用 H.264。" : "";
  hint.hidden = !hint.textContent;
}

function openResolution(host) {
  const selected = streamChoice(host.id);
  const [width = "1920", height = "1080"] = selected.includes("x") ? selected.split("x") : [];
  resolutionHostId = host.id;
  resolutionChoice.value = selected.includes("x") ? "custom" : selected;
  dropdowns.get(resolutionChoice)?.();
  resolutionWidth.value = width;
  resolutionHeight.value = height;
  resolutionWidth.setCustomValidity("");
  const quality = streamQuality(host.id);
  const fields = resolutionForm.elements;
  fields.fps.value = quality.fps || "60";
  fields.bitrate.value = quality.bitrate || "";
  fields.codec.value = videoCodecs.has(quality.codec) ? quality.codec : "h264";
  fields.transport.value = quality.transport || "";
  fields.hdr.checked = !!quality.hdr;
  dropdowns.get(fields.fps)?.();
  dropdowns.get(fields.codec)?.();
  resolutionForm.querySelector(".stream-quality").open = false;
  byId("resolution-host").textContent = host.name;
  paintResolutionDialog();
  paintCodecSettings();
  resolutionDialog.showModal();
}

resolutionChoice.addEventListener("change", paintResolutionDialog);
resolutionForm.elements.codec.addEventListener("change", paintCodecSettings);
const resolutionPixels = { "720p": 1280 * 720, "1080p": 1920 * 1080, "1440p": 2560 * 1440, "4k": 3840 * 2160 };
for (const button of resolutionForm.querySelectorAll("[data-bitrate-multiplier]")) {
  button.addEventListener("click", () => {
    const selected = resolutionChoice.value;
    if (selected === "custom" && (!resolutionWidth.reportValidity() || !resolutionHeight.reportValidity())) return;
    const pixels = selected === "custom" ? resolutionWidth.valueAsNumber * resolutionHeight.valueAsNumber : resolutionPixels[selected];
    const fields = resolutionForm.elements;
    const estimate = 12 * (pixels / resolutionPixels["1080p"]) ** 0.75 * Math.sqrt(Number(fields.fps.value) / 60);
    fields.bitrate.value = Math.max(1, Math.round(estimate * Number(button.dataset.bitrateMultiplier)));
  });
}
for (const field of [resolutionWidth, resolutionHeight]) {
  field.addEventListener("input", () => resolutionWidth.setCustomValidity(""));
}
resolutionForm.addEventListener("submit", (event) => {
  event.preventDefault();
  const id = resolutionHostId;
  if (id === null) return;
  let selected = resolutionChoice.value;
  if (selected === "custom") {
    const width = resolutionWidth.valueAsNumber;
    const height = resolutionHeight.valueAsNumber;
    if (width * height > 7680 * 4320) {
      resolutionWidth.setCustomValidity("总像素数不能超过 7680 × 4320。");
      resolutionWidth.reportValidity();
      return;
    }
    selected = width + "x" + height;
  }
  streamChoices.set(id, selected);
  const fields = resolutionForm.elements;
  const quality = {
    fps: fields.fps.value,
    bitrate: fields.bitrate.value,
    codec: fields.codec.value,
    transport: fields.transport.value,
    hdr: !fields.hdr.disabled && fields.hdr.checked,
  };
  streamQualities.set(id, quality);
  try {
    localStorage.setItem("hub.stream.resolution." + id, selected);
    localStorage.setItem("hub.stream.quality." + id, JSON.stringify(quality));
  } catch {}
  for (const group of document.querySelectorAll(".watch-actions[data-stream-host]")) {
    if (group.dataset.streamHost === id) paintStreamChoice(group, id, selected);
  }
  resolutionDialog.close();
});
resolutionDialog.addEventListener("close", () => {
  if (!resolutionDialog.open) resolutionHostId = null;
});

function editHostName(host) {
  renaming = host;
  renameForm.elements.alias.value = host.alias || "";
  renameForm.elements.alias.placeholder = host.hostname;
  renameForm.querySelector(".submit").disabled = false;
  updateMessage(renameForm, "");
  renameDialog.showModal();
}

function showFeedback(message) {
  feedback.textContent = message;
}

function paintWatch(group, host) {
  group.dataset.streamHost = host.id;
  paintStreamChoice(group, host.id, streamChoice(host.id));
  group.querySelector(".action-watch-apps").onclick = () => {
    if (group.id !== "manage-watch") return openWatchApps(host);
    const restore = sunshine.suspendForAppPicker();
    if (restore) return openWatchApps(host, { restore });
  };
}

async function openWatchApps(host, { sameTab = false, restore } = {}) {
  watchAppsRequest?.abort();
  const request = new AbortController();
  watchAppsRequest = request;
  watchAppsMessage.textContent = "正在读取应用…";
  watchAppsList.replaceChildren();
  watchAppsRetry.hidden = true;
  watchAppsRetry.onclick = () => openWatchApps(host, { sameTab });
  watchAppsRepair.hidden = true;
  watchAppsRepair.disabled = false;
  watchAppsRepair.onclick = async () => {
    watchAppsRepair.disabled = true;
    watchAppsMessage.textContent = "正在修复网页串流配对…";
    try {
      await pairWebStream(host.id);
      scheduleHosts(0, true);
      if (!request.signal.aborted) openWatchApps(host, { sameTab });
    } catch (error) {
      if (request.signal.aborted) return;
      watchAppsMessage.textContent = error.message;
      watchAppsRepair.disabled = false;
    }
  };
  if (!watchAppsDialog.open) {
    returnFromWatchApps = restore;
    watchAppsDialog.showModal();
  }
  try {
    const path = "/api/hosts/" + encodeURIComponent(host.id) + "/web-stream/apps";
    const { apps } = await api(path, undefined, request.signal);
    if (request.signal.aborted) return;
    for (const app of apps) {
      const row = document.createElement("li");
      const link = document.createElement("a");
      link.className = "secondary";
      link.href = streamLink(host.id, streamChoice(host.id)) + "&app=" + encodeURIComponent(app.app_id);
      if (!sameTab) {
        link.target = "_blank";
        link.rel = "noopener";
      }
      link.textContent = app.title;
      row.append(link);
      watchAppsList.append(row);
    }
    watchAppsMessage.textContent = apps.length ? "" : "Sunshine 暂无可串流的应用。";
  } catch (error) {
    if (!request.signal.aborted) {
      watchAppsMessage.textContent = error.message;
      const repairable = ["gateway_pairing_required", "gateway_host_unavailable", "gateway_address_changed"].includes(error.code);
      const retryable = !error.status || error.status >= 500 || [408, 429].includes(error.status)
        || error.code === "sunshine_offline";
      watchAppsRepair.hidden = !repairable;
      watchAppsRetry.hidden = repairable || !retryable;
    }
  }
}

watchAppsDialog.addEventListener("close", () => {
  if (watchAppsDialog.open) return;
  watchAppsRequest?.abort();
  const restore = returnFromWatchApps;
  returnFromWatchApps = undefined;
  restore?.();
});

function openEnableWatch(host) {
  enableWatchHost = host;
  byId("enable-watch-title").textContent = host.web_stream ? "修复网页串流配对" : "启用网页串流";
  enableWatchSubmit.textContent = host.web_stream ? "修复配对" : "开始配对";
  byId("enable-watch-guide").textContent = host.web_stream_configured
    ? "Hub 会验证「" + host.name + "」的配对信息，并在需要时自动提交新的 PIN。"
    : "此 Hub 尚未配置网页串流网关。部署完成后，在这里为「" + host.name + "」开始配对。";
  byId("enable-watch-help").hidden = !!host.web_stream_configured;
  enableWatchSubmit.hidden = !host.web_stream_configured;
  enableWatchSubmit.disabled = false;
  updateMessage(enableWatchForm, "");
  enableWatchDialog.showModal();
}

enableWatchForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (watchPairing || !enableWatchHost?.web_stream_configured) return;
  const host = enableWatchHost;
  watchPairing = true;
  enableWatchSubmit.disabled = true;
  enableWatchDialog.querySelector(".dismiss").disabled = true;
  updateMessage(enableWatchForm, "正在与 Sunshine 配对…");
  try {
    await pairWebStream(host.id);
    enableWatchDialog.close();
    showFeedback(host.web_stream ? "已更新「" + host.name + "」的网页串流配对。"
      : "「" + host.name + "」已启用网页串流。");
    scheduleHosts(0, true);
  } catch (error) {
    updateMessage(enableWatchForm, error.message, "error");
  } finally {
    watchPairing = false;
    enableWatchSubmit.disabled = false;
    enableWatchDialog.querySelector(".dismiss").disabled = false;
  }
});
enableWatchDialog.addEventListener("cancel", (event) => {
  if (watchPairing) event.preventDefault();
});

async function removeSavedHost(host) {
  await api("/api/hosts/" + encodeURIComponent(host.id) + "/remove", {});
  streamChoices.delete(host.id);
  streamQualities.delete(host.id);
  sunshine.forgetHost(host.id);
  try {
    localStorage.removeItem("hub.stream.resolution." + host.id);
    localStorage.removeItem("hub.stream.quality." + host.id);
  } catch {}
  showFeedback("已删除「" + host.name + "」。");
  scheduleHosts(0, true);
}

async function removeHost(host, button) {
  if (!confirmHostRemoval(host)) return;
  button.disabled = true;
  try {
    await removeSavedHost(host);
  } catch (error) {
    showFeedback(error.message);
  } finally {
    button.disabled = false;
  }
}

function paintHostCardStatus(card, host) {
  const [label, state] = status(host);
  const badge = card.querySelector(".host-state");
  const session = card.querySelector(".action-session");
  session.hidden = !host.pairing_configured || state !== "busy";
  badge.hidden = !session.hidden;
  paintHostState(session.hidden ? badge : session, host);
  if (!session.hidden) session.setAttribute("aria-label", label + "，查看「" + host.name + "」的会话");
  const hint = card.querySelector(".pairing-hint");
  let message = "";
  let error = false;
  if (!host.online) {
    message = "主机离线。请确认 Sunshine 正在运行。";
  } else if (!host.pairing_configured) {
    const messages = {
      required: "首次使用，请先创建 Sunshine 管理账号。",
      initialized: "Sunshine 已初始化，请连接已有管理账号。",
      checking: "正在检查 Sunshine 是否需要初始化…",
    };
    message = messages[host.setup_status] || "连接管理账号后即可管理 Sunshine 和 PIN 配对。";
  } else if (host.pairing_check && !host.pairing_check.ok) {
    message = host.pairing_check.error;
    error = true;
  } else if (host.stream_cleanup === "retained" || host.stream_cleanup === "failed") {
    message = streamCleanupMessage(host) || "";
  }
  if (hint.textContent !== message) hint.textContent = message;
  hint.classList.toggle("error", error);
  hint.hidden = !message;
}

function makeCard(id) {
  const card = hostTemplate.content.firstElementChild.cloneNode(true);
  card.dataset.hostId = id;
  const host = () => cardHosts.get(card);
  const address = card.querySelector(".connect-address");
  const copy = card.querySelector(".copy");
  const copyNote = card.querySelector(".copy-note");
  let copyTimer;
  copy.addEventListener("click", async () => {
    clearTimeout(copyTimer);
    try {
      await navigator.clipboard.writeText(host().connect_address);
      copy.textContent = "已复制";
      copyNote.textContent = "";
      copyTimer = setTimeout(() => { copy.textContent = "复制"; }, 1800);
    } catch {
      const selection = window.getSelection();
      const range = document.createRange();
      range.selectNodeContents(address);
      selection?.removeAllRanges();
      selection?.addRange(range);
      copy.textContent = "复制";
      copyNote.textContent = "地址已选中，请手动复制。";
    }
  });
  const remove = card.querySelector(".remove-host");
  remove.addEventListener("click", () => removeHost(host(), remove));
  card.querySelector(".rename-host").addEventListener("click", () => editHostName(host()));
  card.querySelector(".action-resolution").addEventListener("click", () => openResolution(host()));
  card.querySelector(".action-enable-watch").addEventListener("click", () => openEnableWatch(host()));
  card.querySelector(".action-session").addEventListener("click", () => sunshine.openManagement(host(), { viewSession: true }));
  card.querySelector(".action-settings").addEventListener("click", () => {
    const current = host();
    if (current.pairing_configured) sunshine.openManagement(current);
    else openSettings(current);
  });
  card.querySelector(".action-pair").addEventListener("click", () => openPairing(host()));
  return card;
}

function updateCard(card, host) {
  cardHosts.set(card, host);
  const contents = {
    h3: host.name,
    ".hostname": host.hostname,
    ".host-id": host.id,
    ".sources": host.sources.map((source) => sources[source]).filter(Boolean).join(" · ") || "—",
    ".app-id": String(host.currentgame || "—"),
    ".last-seen": time.format(new Date(host.last_seen * 1000)),
    ".connect-address": host.connect_address,
  };
  for (const [selector, value] of Object.entries(contents)) {
    const element = card.querySelector(selector);
    if (element.textContent !== value) element.textContent = value;
  }
  paintHostCardStatus(card, host);
  card.querySelector(".host-detail-actions").hidden = host.online && host.pairing_configured;
  card.querySelector(".rename-host").setAttribute("aria-label", "编辑「" + host.name + "」的名称");
  const button = card.querySelector(".action-pair");
  const settings = card.querySelector(".action-settings");
  const watch = card.querySelector(".watch-actions");
  watch.hidden = !host.online || !host.web_stream;
  if (!watch.hidden) paintWatch(watch, host);
  const enableWatch = card.querySelector(".action-enable-watch");
  const repairWatch = host.web_stream_pairing_unverified;
  enableWatch.hidden = !host.online || !host.pairing_configured || (host.web_stream && !repairWatch);
  enableWatch.textContent = repairWatch ? "修复网页串流配对" : "启用网页串流";
  const settingsLabel = host.pairing_configured ? "管理 Sunshine"
    : host.setup_status === "required" ? "初始化 Sunshine" : "连接 Sunshine";
  if (settings.textContent !== settingsLabel) settings.textContent = settingsLabel;
  settings.disabled = !host.online;
  button.hidden = !host.pairing_configured;
  button.disabled = !host.online || !host.pairing_configured;
}

async function loadHosts(repaint = false) {
  const request = ++hostRequest;
  try {
    const data = await api("/api/hosts");
    if (request !== hostRequest) return;
    const connection = byId("connection");
    connection.classList.add("connected");
    connection.textContent = "Hub 在线";
    const gateway = byId("gateway-status");
    const gatewayMessage = {
      starting: "网页串流正在启动…",
      unavailable: "网页串流暂不可用，仍可发现和管理 Sunshine 主机。",
    }[data.gateway_status] || "";
    if (gateway.textContent !== gatewayMessage) gateway.textContent = gatewayMessage;
    gateway.hidden = !gatewayMessage;
    scanButton.disabled = data.scanning;
    scanButton.textContent = data.scanning ? "扫描中…" : "扫描主机";
    paintDiscoveryStatus(data.mdns, data.auto_scan);
    byId("last-scan").textContent = data.scanning ? "正在扫描"
      : data.last_scan ? time.format(new Date(data.last_scan * 1000)) : "暂无记录";
    const hosts = data.hosts.sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name, "zh-CN"));
    sunshine.updateHosts(hosts);
    const counts = { free: 0, busy: 0, offline: 0, unknown: 0 };
    for (const host of hosts) counts[status(host)[1]] += 1;
    for (const [state, count] of Object.entries(counts)) byId(state).textContent = count;
    byId("unknown-stat").hidden = counts.unknown === 0;
    hostSummary.hidden = hosts.length === 0;
    const signature = JSON.stringify(hosts.length ? hosts : data.scanning);
    if (hostsPanel.dataset.signature !== signature || repaint) {
      hostsPanel.dataset.signature = signature;
      if (hosts.length) {
        const cards = new Map(Array.from(hostsPanel.children, (card) => [card.dataset.hostId, card]));
        const focused = document.activeElement;
        for (const [index, host] of hosts.entries()) {
          const card = cards.get(host.id) || makeCard(host.id);
          cards.delete(host.id);
          updateCard(card, host);
          const current = hostsPanel.children[index];
          if (current !== card) hostsPanel.insertBefore(card, current ?? null);
        }
        for (const card of cards.values()) card.remove();
        if (document.activeElement !== focused && hostsPanel.contains(focused)) focused.focus({ preventScroll: true });
      }
      else if (data.scanning) empty("正在查找 Sunshine 主机", "发现的主机会自动出现在这里。");
      else empty("尚未发现主机", "可以扫描内网，也可以手动添加 Sunshine 主机。");
    }
    const url = new URL(location.href);
    const choiceHost = url.searchParams.get("choose-app");
    if (choiceHost !== null) {
      url.searchParams.delete("choose-app");
      history.replaceState(history.state, "", url);
      const host = hosts.find(({ id }) => id === choiceHost);
      if (host) openWatchApps(host, { sameTab: true });
      else showFeedback("找不到原来的主机，请从列表重新选择。");
    }
    if (data.scanning || data.gateway_status === "starting" || hosts.some((host) => host.setup_status === "checking")) return 900;
    if (!document.hidden && hosts.some((host) => host.restart_status === "waiting" || (host.web_stream && status(host)[1] === "busy"))) return 2000;
  } catch (error) {
    if (request !== hostRequest) return;
    byId("connection").classList.remove("connected");
    byId("connection").textContent = "Hub 未连接";
    feedback.textContent = error.message;
    scanButton.disabled = false;
  }
}

function scheduleHosts(delay, repaint = false) {
  clearTimeout(refreshTimer);
  const timer = setTimeout(async () => {
    const nextDelay = await loadHosts(repaint);
    if (refreshTimer === timer) scheduleHosts(nextDelay ?? 8000);
  }, delay);
  refreshTimer = timer;
}

scanButton.addEventListener("click", async () => {
  scanButton.disabled = true;
  try {
    const result = await api("/api/scan", {});
    feedback.textContent = result.started ? "已开始扫描配置的网段。" : "扫描任务正在运行。";
    scheduleHosts(0);
  } catch (error) {
    feedback.textContent = error.message;
    scanButton.disabled = false;
  }
});

byId("add").addEventListener("click", () => {
  addForm.reset();
  updateMessage(addForm, "");
  addDialog.showModal();
});

for (const dialog of [addDialog, resolutionDialog, hubAccountDialog, renameDialog, enableWatchDialog, watchAppsDialog]) {
  dialog.querySelector(".dismiss").addEventListener("click", () => dialog.close());
}

renameDialog.addEventListener("close", () => {
  if (!renameDialog.open) renaming = null;
});
renameForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const host = renaming;
  if (!host) return;
  const submit = renameForm.querySelector(".submit");
  submit.disabled = true;
  updateMessage(renameForm, "正在保存名称…");
  try {
    const updated = await api("/api/hosts/" + encodeURIComponent(host.id) + "/rename", {
      alias: renameForm.elements.alias.value.trim(),
    });
    if (!sunshine.applyRename(host.id, updated)) {
      showFeedback("已保存主机名称「" + updated.name + "」。");
    }
    if (renaming === host) renameDialog.close();
    scheduleHosts(0, true);
  } catch (error) {
    if (renaming !== host) return;
    updateMessage(renameForm, error.message, "error");
    submit.disabled = false;
  }
});

addForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = addForm.querySelector(".submit");
  button.disabled = true;
  updateMessage(addForm, "正在验证主机…");
  try {
    const values = new FormData(addForm);
    const host = await api("/api/hosts", {
      address: values.get("address").trim(), port: Number(values.get("port")), alias: values.get("alias")
    });
    addDialog.close();
    feedback.textContent = "已添加或更新「" + host.name + "」。";
    scheduleHosts(0);
  } catch (error) {
    updateMessage(addForm, error.message, "error");
  } finally {
    button.disabled = false;
  }
});

bindDiscoverySettings(scheduleHosts);
const { openPairing, openSettings } = bindPairingDialogs({ scheduleHosts, showFeedback });
const sunshine = bindSunshineManagement({
  scheduleHosts, openSettings, editHostName, removeSavedHost, showFeedback, openResolution, paintWatch,
});

empty("正在读取主机", "Hub 正在加载发现记录。");
api("/api/session").then(({ mode }) => {
  logout.hidden = mode !== "web";
  manageHubAccount.hidden = mode === "local";
}).catch(() => {});
manageHubAccount.addEventListener("click", async () => {
  hubAccountForm.reset();
  hubAccountFields.disabled = true;
  updateMessage(hubAccountForm, "正在读取账号…");
  hubAccountDialog.showModal();
  const lookup = new AbortController();
  accountLookup = lookup;
  try {
    const account = await api("/api/account", undefined, lookup.signal);
    if (accountLookup !== lookup) return;
    hubAccountForm.elements.username.value = account.username;
    hubAccountFields.disabled = false;
    hubAccountForm.elements.username.focus();
    updateMessage(hubAccountForm, "");
  } catch (error) {
    if (accountLookup === lookup) updateMessage(hubAccountForm, error.message, "error");
  }
});
hubAccountDialog.addEventListener("close", () => {
  if (hubAccountDialog.open) return;
  accountLookup?.abort();
  accountLookup = null;
  hubAccountForm.reset();
});
hubAccountForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const values = Object.fromEntries(new FormData(hubAccountForm));
  const lookup = accountLookup;
  hubAccountFields.disabled = true;
  updateMessage(hubAccountForm, "正在保存账号…");
  try {
    const result = await api("/api/account", values);
    if (result.changed !== false) return location.replace("/login");
    if (accountLookup === lookup) updateMessage(hubAccountForm, "账号信息没有变化。");
  } catch (error) {
    if (accountLookup === lookup) updateMessage(hubAccountForm, error.message, "error");
  } finally {
    if (accountLookup === lookup) hubAccountFields.disabled = false;
  }
});
logout.addEventListener("click", async () => {
  logout.disabled = true;
  try {
    await api("/api/logout", {});
    location.replace("/login");
  } catch (error) {
    feedback.textContent = error.message;
    logout.disabled = false;
  }
});
window.addEventListener("pageshow", (event) => {
  if (event.persisted) location.reload();
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) scheduleHosts(0);
});
scheduleHosts(0);
