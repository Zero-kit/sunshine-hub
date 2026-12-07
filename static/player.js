import { escapeInput, shortcutInput, shortcutRoute } from "./hub-shortcuts.js";
import { desktopPointer, gameMouse } from "./hub-game-mouse.js";
import { nativeMouse } from "./hub-native-mouse.js";
import { networkReadout, receiveVideo } from "./hub-network.js";

const element = (id) => document.getElementById(id);
const controls = element("hub-player-controls");
const toggle = element("player-toggle");
const inputSurface = element("input");
const dismiss = element("player-dismiss");
const overlay = element("modal-overlay");
const upstreamModal = element("modal-parent");
const menu = element("player-menu");
const network = element("player-network");
const networkPanel = element("player-network-panel");
const lock = element("player-lock");
const mouseFeedback = element("player-mouse-feedback");
const mouseStatus = element("player-mouse-status");
const pausedMouseActions = element("player-mouse-actions");
const fullscreen = element("player-fullscreen");
const advanced = element("player-advanced");
const preferences = element("player-shortcuts");
const mouseMode = element("player-mouse-mode");
const touchMode = element("player-touch-mode");
const keyboard = element("player-keyboard");
const sendKey = element("player-send-key");
const remoteEscape = element("player-send-escape");
const diagnostic = element("player-diagnostics");
const params = new URLSearchParams(location.search);
const gatewayHost = params.get("hostId");
const gameMousePreference = /^\d{1,10}$/.test(gatewayHost || "") ? "hub.player.gameMouse." + gatewayHost : null;
const os = navigator.userAgentData?.platform || navigator.platform || "";
const localPlatform = /mac/i.test(os) ? "macos" : /win/i.test(os) ? "windows" : /linux/i.test(os) ? "linux" : "unknown";
let hostPlatform = "unknown";
let streamReady = false;
let viewedStream = false;
let lastPointer = null;
let previousApp = null;
const debugLines = [];
let connectionDeadline;
let startupPolling;
let networkTimer;
let networkStats;
let receiveMeter;
let ownNetworkStats = false;
let game;
let mouseStatusTimer;
let gameMousePreferred = false;
let captureClick = false;
let streamKeyActivated = false;
let escapeCaptured = false;
let fullscreenRequest = 0;
let automaticMouse;
let automaticMode = null;
let automaticTimer;
const remoteMouseButtons = new Set();
const localMouseButtons = new Set();
const desktopMotion = desktopPointer(window);
const native = nativeMouse(window, (state) => {
  const notice = element("player-native-mouse-status");
  notice.textContent = {
    ready: "原生鼠标已连接",
    permission: "请在 macOS「输入监控」授权原生鼠标，再点扩展重新连接。",
    helper: "原生鼠标组件未连接，当前使用浏览器鼠标。",
  }[state] || "";
  notice.hidden = !notice.textContent;
  if (state === "ready" && automaticMode === "game") tryAutomaticGameMouse();
});

try { preferences.value = localStorage.getItem("hub.player.shortcuts") === "raw" ? "raw" : "auto"; } catch {}
try { gameMousePreferred = gameMousePreference !== null && localStorage.getItem(gameMousePreference) === "1"; } catch {}

function rememberGameMouse(enabled) {
  if (gameMousePreferred === enabled) return;
  gameMousePreferred = enabled;
  if (gameMousePreference === null) return;
  try {
    if (enabled) localStorage.setItem(gameMousePreference, "1");
    else localStorage.removeItem(gameMousePreference);
  } catch {}
}

function input() { return window.app?.getStream()?.getInput(); }

function sendRemoteKey(type, init) {
  const target = input();
  if (!target) return;
  const event = new KeyboardEvent(type, init);
  if (type === "keydown") target.onKeyDown(event);
  else target.onKeyUp(event);
}

function tapRemoteEscape() {
  const escape = { code: "Escape", key: "Escape" };
  sendRemoteKey("keydown", escape);
  sendRemoteKey("keyup", escape);
}

const conversion = shortcutInput(sendRemoteKey);
const escapeKeys = escapeInput({
  tap: () => {
    streamKeyActivated = true;
    tapRemoteEscape();
  },
  hold: () => {
    streamKeyActivated = false;
    if (!game?.pause() && document.pointerLockElement === inputSurface) {
      document.exitPointerLock();
    }
    releaseInput();
    releaseMouse();
    if (document.fullscreenElement) exitPlayerFullscreen();
  },
});

function releaseInput() {
  input()?.raiseAllKeys();
  conversion.clear();
}

function interactive(target) {
  return target instanceof Element && Boolean(target.closest(
    "#hub-player-controls, #player-dismiss, #player-mouse-feedback, #modal-overlay, #player-wait, .stream-keyboard-native, .stream-keyboard-simulated, input, select, textarea, [contenteditable], button, a"
  )) && target.id !== "input";
}

function overVideo(event) {
  if (!event || interactive(event.target)) return false;
  const rect = window.app?.getStreamRect();
  return rect?.width > 0 && event.clientX >= rect.left && event.clientX < rect.right &&
    event.clientY >= rect.top && event.clientY < rect.bottom;
}

function absorbMouseEvent(event) {
  event.preventDefault();
  event.stopImmediatePropagation();
}

// The gateway listens for input on document. Let local controls handle their
// events first, and preserve the destination of a mouse press through release.
for (const surface of [controls, dismiss, mouseFeedback, element("player-wait")]) {
  for (const type of [
    "mousedown", "mouseup", "mousemove", "wheel", "contextmenu", "click", "auxclick", "dblclick",
    "pointerdown", "pointerup", "pointermove", "pointercancel",
    "touchstart", "touchmove", "touchend", "touchcancel", "keydown", "keyup", "keypress", "paste",
  ]) {
    surface.addEventListener(type, (event) => {
      if (event.type === "mousemove" && remoteMouseButtons.size && event.buttons) return;
      event.stopPropagation();
    });
  }
}
window.addEventListener("mousedown", (event) => {
  streamKeyActivated = false;
  if (event.button === 0) captureClick = false;
  if (game?.waiting() && !interactive(event.target)) {
    absorbMouseEvent(event);
    if (event.button === 0 && !event.sourceCapabilities?.firesTouchEvents && overVideo(event)) {
      // This press activates pointer lock locally. Do not click or shoot remotely.
      captureClick = true;
      enableGameMouse();
    }
    return;
  }
  if (interactive(event.target)) localMouseButtons.add(event.button);
  else if (streamReady) remoteMouseButtons.add(event.button);
}, true);
window.addEventListener("mouseup", (event) => {
  if (event.button === 0 && captureClick) {
    captureClick = false;
    absorbMouseEvent(event);
    return;
  }
  if (game?.waiting() && !interactive(event.target)) {
    absorbMouseEvent(event);
    return;
  }
  const localPress = localMouseButtons.delete(event.button);
  const remotePress = remoteMouseButtons.delete(event.button);
  if (interactive(event.target)) {
    if (remotePress) input()?.onMouseUp(event);
  } else if (localPress) {
    event.stopPropagation();
  }
}, true);
window.addEventListener("wheel", (event) => {
  if (game?.waiting() && !interactive(event.target)) absorbMouseEvent(event);
}, { capture: true, passive: false });
window.addEventListener("mousemove", (event) => {
  if (event.buttons === 0 && (remoteMouseButtons.size || localMouseButtons.size)) releaseMouse();
  if (game?.move(event)) {
    event.stopPropagation();
    return;
  }
  if (localMouseButtons.size && !remoteMouseButtons.size && !interactive(event.target)) {
    event.stopPropagation();
    return;
  }
  if (automaticMouse && streamReady && !event.sourceCapabilities?.firesTouchEvents) {
    const physicallyMoved = desktopMotion.moved(event);
    const dragging = remoteMouseButtons.size > 0 && event.buttons !== 0;
    if (!desktopMotion.stable() || !physicallyMoved || (automaticMode === "game" && !dragging)) {
      event.stopPropagation();
    }
  }
}, true);

function releaseMouse() {
  for (const button of remoteMouseButtons) input()?.onMouseUp(new MouseEvent("mouseup", { button }));
  remoteMouseButtons.clear();
  localMouseButtons.clear();
}

function routeKeyboard(event) {
  if (!streamReady || preferences.value === "raw" || document.pointerLockElement ||
    interactive(event.target) || !overlay.classList.contains("modal-disabled") || event.isComposing) return;
  if (conversion.handle(event, shortcutRoute(localPlatform, hostPlatform))) {
    event.preventDefault();
    event.stopImmediatePropagation();
  }
}
function streamKeyboardFocused(target) {
  return streamReady && menu.hidden && !interactive(target) &&
    overlay.classList.contains("modal-disabled");
}

function handlePlayerEscape(event) {
  const canCapture = escapeCaptured || (game?.nativeCaptured() && !document.fullscreenElement);
  if (!escapeKeys.handle(event, canCapture && streamKeyboardFocused(event.target))) return false;
  event.preventDefault();
  event.stopImmediatePropagation();
  return true;
}

window.addEventListener("keydown", (event) => {
  if (handlePlayerEscape(event)) return;
  if (event.isTrusted && !event.repeat) {
    streamKeyActivated = streamKeyboardFocused(event.target) && !event.isComposing &&
      event.key !== "Tab" && !event.ctrlKey && !event.metaKey && !event.altKey &&
      event.key !== "Escape" && navigator.userActivation?.isActive === true;
  }
  if (event.key !== "Escape") return;
  if (game?.pause()) {
    event.preventDefault();
    event.stopImmediatePropagation();
  } else if (!menu.hidden && !document.pointerLockElement) {
    event.preventDefault();
    event.stopImmediatePropagation();
    setControls(false);
    toggle.focus();
  }
}, true);
window.addEventListener("keyup", handlePlayerEscape, true);
window.addEventListener("keydown", routeKeyboard, { capture: true });
window.addEventListener("keyup", routeKeyboard, { capture: true });
window.addEventListener("blur", () => {
  escapeKeys.cancel();
  captureClick = false;
  streamKeyActivated = false;
  game?.pause();
  releaseInput();
  releaseMouse();
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) return;
  escapeKeys.cancel();
  streamKeyActivated = false;
  game?.pause();
  releaseInput();
  releaseMouse();
  restoreCursor();
  setControls(false);
});
preferences.addEventListener("change", () => {
  releaseInput();
  try { localStorage.setItem("hub.player.shortcuts", preferences.value); } catch {}
});

function updateCursor() {
  const inside = streamReady && !game?.waiting() && !document.hidden &&
    !document.pointerLockElement && overVideo(lastPointer);
  document.documentElement.classList.toggle("player-hide-cursor", Boolean(inside));
  document.documentElement.classList.toggle("player-native-cursor", Boolean(game?.nativeCaptured()));
}
function restoreCursor() {
  lastPointer = null;
  streamKeyActivated = false;
  updateCursor();
}
window.addEventListener("pointermove", (event) => {
  if (event.pointerType !== "mouse") return;
  lastPointer = { target: event.target, clientX: event.clientX, clientY: event.clientY };
  updateCursor();
  if (automaticMouse && automaticMode === "game") tryAutomaticGameMouse();
}, { capture: true, passive: true });
document.documentElement.addEventListener("pointerleave", restoreCursor);
document.addEventListener("pointerout", (event) => { if (!event.relatedTarget) restoreCursor(); });
window.addEventListener("blur", restoreCursor);
window.addEventListener("resize", updateCursor);
document.addEventListener("pointerlockchange", () => {
  releaseInput();
  releaseMouse();
  const locked = Boolean(document.pointerLockElement);
  if (locked) setControls(false);
  toggle.hidden = locked;
  updateCursor();
});
function enableGameMouse() {
  if (!streamReady || !game) return;
  releaseInput();
  releaseMouse();
  setControls(false);
  inputSurface.focus({ preventScroll: true });
  game.enable();
  window.app?.onUserInteraction?.();
}
lock.addEventListener("click", () => {
  stopAutomaticMouse();
  enableGameMouse();
});
element("player-resume-mouse").addEventListener("click", enableGameMouse);
function useDesktopMouse() {
  stopAutomaticMouse();
  rememberGameMouse(false);
  game?.exit();
}
element("player-desktop-mouse").addEventListener("click", useDesktopMouse);

function selectAutomaticDesktopMouse() {
  const viewer = window.app;
  if (viewer?.getInputConfig?.()?.mouseMode !== "follow" && viewer?.getInputConfig) {
    viewer.setInputConfig({ ...viewer.getInputConfig(), mouseMode: "follow" });
  }
}

function lockedMouseMessage() {
  if (game?.nativeCaptured() && !document.fullscreenElement) return "短按 Esc 发给游戏 · 长按 Esc 释放鼠标";
  return escapeCaptured ? "短按 Esc 发给游戏 · 长按 Esc 退出全屏" : "游戏鼠标已启用 · Esc 释放鼠标";
}

function announceGameMouse(state) {
  const messages = {
    armed: "点一下画面接管鼠标",
    pending: "正在锁定鼠标…",
    locked: lockedMouseMessage(),
    paused: "点一下画面继续控鼠",
    desktop: "已恢复桌面鼠标",
    error: "鼠标未锁定，请再点一下画面。",
    unsupported: "此浏览器不支持锁定鼠标，请换用支持鼠标锁定的浏览器。",
  };
  clearTimeout(mouseStatusTimer);
  if (game?.nativeCaptured()) {
    toggle.hidden = true;
  } else if (!document.pointerLockElement) {
    toggle.hidden = false;
  }
  if (state === "locked" && !automaticMouse) rememberGameMouse(true);
  mouseStatus.textContent = messages[state];
  const routineSwitch = automaticMouse && (state === "pending" || state === "locked" || state === "desktop");
  mouseFeedback.hidden = !streamReady || routineSwitch;
  pausedMouseActions.hidden = state !== "armed" && state !== "paused" && state !== "error";
  if (state === "locked" || state === "desktop" || state === "unsupported") {
    mouseStatusTimer = setTimeout(() => { mouseFeedback.hidden = true; }, 3500);
  }
  syncInputSettings();
  updateCursor();
  if (state === "desktop" && automaticMouse && streamReady) {
    selectAutomaticDesktopMouse();
    if (automaticMode === "game") tryAutomaticGameMouse();
  }
}
function exitPlayerFullscreen() {
  window.app?.markManualFullscreenExitRequested?.();
  document.exitFullscreen().catch(() => {});
}

fullscreen.addEventListener("click", () => {
  setControls(false);
  if (document.fullscreenElement) {
    exitPlayerFullscreen();
  } else if (typeof document.body.requestFullscreen === "function") {
    inputSurface.focus({ preventScroll: true });
    // The upstream fullscreen action also requests a keyboard lock. Use the
    // browser API here so one handler owns the Escape key for this session.
    document.body.requestFullscreen({ navigationUI: "hide" }).catch(() => {});
  }
});

function setControls(open) {
  menu.hidden = !open;
  dismiss.hidden = !open;
  toggle.setAttribute("aria-expanded", String(open));
  element("player-toggle-label").textContent = open ? "收起" : "控制";
  if (open) {
    escapeKeys.cancel();
    releaseInput();
    syncInputSettings();
  } else {
    setNetwork(false);
    advanced.open = false;
  }
  // A stationary cursor may now be over the newly opened panel or the video.
  if (lastPointer) {
    lastPointer.target = document.elementFromPoint(lastPointer.clientX, lastPointer.clientY);
    updateCursor();
  }
}
function showNetworkStats(protocol) {
  const stats = networkStats.getCurrentStats().transport;
  const { metrics, detail, variation } = networkReadout(stats, protocol, receiveMeter?.sample());
  element("player-network-wait").hidden = metrics.length > 0;
  element("player-network-metrics").replaceChildren(...metrics.map(([label, value]) => {
    const metric = document.createElement("li");
    const term = document.createElement("span");
    const data = document.createElement("strong");
    term.textContent = label;
    data.textContent = value;
    metric.append(term, data);
    return metric;
  }));
  const info = element("player-network-info");
  info.textContent = detail;
  info.hidden = !detail;
  const variationLine = element("player-network-variation");
  variationLine.hidden = variation === null;
  variationLine.querySelector("strong").textContent = variation;
}
function setNetwork(open) {
  clearInterval(networkTimer);
  receiveMeter?.stop();
  receiveMeter = null;
  if (ownNetworkStats) networkStats.setEnabled(false);
  ownNetworkStats = false;
  const stream = open ? window.app?.getStream() : null;
  networkStats = stream?.getStats();
  networkPanel.hidden = !open;
  network.setAttribute("aria-expanded", String(open));
  if (!open) return;
  element("player-network-wait").hidden = false;
  element("player-network-metrics").replaceChildren();
  element("player-network-info").hidden = true;
  element("player-network-variation").hidden = true;
  if (!networkStats) return;
  // Observe the socket already receiving this stream. No extra media transfer.
  const transport = stream.transport;
  const socket = transport?.ws;
  if (socket?.binaryType === "arraybuffer") receiveMeter = receiveVideo(socket);
  const protocol = receiveMeter ? "WebSocket" : transport?.peer ? "WebRTC" : "";
  ownNetworkStats = !networkStats.isEnabled();
  if (ownNetworkStats) networkStats.setEnabled(true);
  showNetworkStats(protocol);
  networkTimer = setInterval(() => showNetworkStats(protocol), 1000);
}
function dismissControls(restoreInput) {
  setControls(false);
  if (restoreInput && streamReady) inputSurface.focus({ preventScroll: true });
}
toggle.addEventListener("click", (event) => {
  if (menu.hidden) setControls(true);
  else dismissControls(event.detail > 0);
});
dismiss.addEventListener("click", () => dismissControls(true));
network.addEventListener("click", () => setNetwork(networkPanel.hidden));

function syncInputSettings() {
  const app = window.app;
  const config = app?.getInputConfig?.();
  mouseMode.disabled = touchMode.disabled = !streamReady || !config;
  if (config) {
    mouseMode.value = game?.waiting() ? "relative" : config.mouseMode;
    touchMode.value = config.touchMode;
  }
  touchMode.options[0].disabled = !input()?.getCapabilities?.()?.touch;
  keyboard.disabled = !streamReady || !app?.getScreenKeyboard;
  sendKey.disabled = !streamReady || !app?.sidebar?.sendKeycodeButton;
  remoteEscape.disabled = !streamReady || !input();
}
for (const [select, name] of [[mouseMode, "mouseMode"], [touchMode, "touchMode"]]) {
  select.addEventListener("change", () => {
    const app = window.app;
    if (!streamReady || !app) return;
    if (name === "mouseMode" && select.value === "relative") {
      stopAutomaticMouse();
      syncInputSettings();
      enableGameMouse();
      return;
    }
    const value = select.value;
    if (name === "mouseMode") useDesktopMouse();
    releaseInput();
    releaseMouse();
    app.setInputConfig({ ...app.getInputConfig(), [name]: value });
    syncInputSettings();
  });
}
keyboard.addEventListener("click", () => {
  setControls(false);
  window.app?.getScreenKeyboard?.()?.setVisible(true);
});
sendKey.addEventListener("click", () => {
  setControls(false);
  // Moonlight Web Stream mounts its shortcut picker on this existing action.
  window.app?.sidebar?.sendKeycodeButton?.click();
});
remoteEscape.addEventListener("click", () => {
  setControls(false);
  inputSurface.focus({ preventScroll: true });
  tapRemoteEscape();
});
document.addEventListener("fullscreenchange", async () => {
  const fullscreenSurface = document.fullscreenElement;
  const change = ++fullscreenRequest;
  escapeKeys.cancel();
  escapeCaptured = false;
  element("player-fullscreen-label").textContent = fullscreenSurface ? "退出全屏" : "全屏";
  setControls(false);
  if (document.pointerLockElement === inputSurface) mouseStatus.textContent = lockedMouseMessage();
  if (!fullscreenSurface) {
    navigator.keyboard?.unlock?.();
    return;
  }
  if (!navigator.keyboard?.lock) return;
  try {
    await navigator.keyboard.lock(["Escape"]);
    if (change !== fullscreenRequest || document.fullscreenElement !== fullscreenSurface) return;
    escapeCaptured = true;
    if (document.pointerLockElement === inputSurface) mouseStatus.textContent = lockedMouseMessage();
  } catch {}
});
element("player-retry").addEventListener("click", () => location.reload());
controls.addEventListener("focusin", releaseInput);

// Keep the upstream player for media, input and advanced controls. Show its
// diagnostics only on request, while reflecting its connection events here.
function paint(state, message, help) {
  streamReady = state === "ready";
  if (streamReady) viewedStream = true;
  document.body.dataset.playerState = state;
  element("player-wait").hidden = streamReady;
  element("player-status").textContent = { ready: "已连接", loading: "正在连接", error: "连接中断" }[state];
  lock.disabled = !streamReady;
  fullscreen.disabled = !streamReady;
  network.disabled = !streamReady;
  syncInputSettings();
  if (!streamReady) {
    escapeKeys.cancel();
    mouseFeedback.hidden = true;
    game?.exit();
    setNetwork(false);
  } else {
    if (automaticMouse === undefined && gatewayHost && matchMedia("(any-pointer: fine)").matches) {
      startCursorPolling();
    } else if (automaticMouse === false && gameMousePreferred && matchMedia("(any-pointer: fine)").matches) {
      game?.arm();
    }
  }
  if (message) element("player-message").textContent = message;
  if (help) element("player-help").textContent = help;
  element("player-retry").hidden = state !== "error";
  diagnostic.hidden = state !== "error";
  updateCursor();
}
function failure() {
  clearTimeout(connectionDeadline);
  paint("error", "暂时无法连接", "确认主机在线后重试。");
}
function activeVideo() {
  const frame = window.app?.getStreamRect();
  return frame?.width > 0 && frame?.height > 0 && Boolean(element("root").querySelector(".video-stream"));
}
function followNativeModal() {
  overlay.classList.toggle("hub-upstream-connection", Boolean(upstreamModal.querySelector(".modal-video-connect")));
  const message = upstreamModal.querySelector(".modal-video-connect p")?.textContent;
  if (message && !debugLines.includes(message)) appendDebug(message);
  if (activeVideo() && overlay.classList.contains("modal-disabled") &&
      document.body.dataset.playerState === "loading") {
    clearTimeout(connectionDeadline);
    paint("ready");
  }
}
function appendDebug(line) {
  if (!line) return;
  debugLines.push(String(line));
  if (debugLines.length > 45) debugLines.shift();
  element("player-log").textContent = debugLines.join("\n");
}
function followInfo(event) {
  const data = event.detail;
  if (data.type === "connectionComplete") {
    clearTimeout(connectionDeadline);
    paint("ready");
  } else if (data.type === "streamEnded") {
    appendDebug(data.message);
    failure();
  } else if (data.type === "addDebugLine") {
    appendDebug(data.line);
    if (data.additional?.type === "fatal" || data.additional?.type === "fatalDescription") failure();
  }
}
function bindPlayer() {
  const app = window.app;
  if (app && app !== previousApp) {
    previousApp = app;
    // Register after the gateway's own lock listener so its desktop-mode reset
    // runs before we restore the selected Hub mode.
    game ??= gameMouse({
      document,
      surface: inputSurface,
      getMode: () => window.app?.getInputConfig?.()?.mouseMode ?? null,
      setMode: (mouseMode) => {
        const viewer = window.app;
        if (viewer) viewer.setInputConfig({ ...viewer.getInputConfig(), mouseMode });
      },
      send: (x, y) => input()?.sendMouseMove(x, y),
      announce: announceGameMouse,
      native,
    });
    app.getStream()?.addInfoListener(followInfo);
    clearInterval(startupPolling);
  }
  followNativeModal();
}
new MutationObserver(bindPlayer).observe(upstreamModal, { childList: true, subtree: true, characterData: true });
new MutationObserver(bindPlayer).observe(overlay, { attributes: true, attributeFilter: ["class"] });
startupPolling = setInterval(bindPlayer, 150);
connectionDeadline = setTimeout(() => {
  clearInterval(startupPolling);
  if (!streamReady) failure();
}, 22_000);
paint("loading");

const streamPage = document.body.dataset.streamPage;
if (/^[0-9a-f]{32}$/.test(streamPage || "")) {
  function reportPage(path, data, keepalive = false) {
    const body = JSON.stringify({ page: streamPage, ...data });
    if (keepalive && navigator.sendBeacon?.("/api/stream-pages/" + path,
      new Blob([body], { type: "application/json" }))) return;
    fetch("/api/stream-pages/" + path, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Hub-Request": "1" },
      body,
      keepalive,
    }).catch(() => {});
  }
  const keepPage = setInterval(() => reportPage("touch", {}), 30_000);
  window.addEventListener("pagehide", () => {
    clearInterval(keepPage);
    reportPage("leave", { connected: viewedStream }, true);
  }, { once: true });
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) location.reload();
  });
}

if (gatewayHost) {
  fetch("/watch/context?hostId=" + encodeURIComponent(gatewayHost)).then((response) => {
    if (!response.ok) throw new Error("Unable to read player context");
    return response.json();
  }).then((context) => {
    hostPlatform = context.platform;
    element("player-host").textContent = context.name;
    document.title = context.name + " · 网页串流";
  }).catch(() => {});
}

function stopAutomaticMouse() {
  automaticMouse = false;
  clearTimeout(automaticTimer);
  delete document.body.dataset.automaticMouse;
}

function startCursorPolling() {
  if (automaticTimer === undefined) automaticTimer = setTimeout(pollCursorState, 0);
}

function tryAutomaticGameMouse() {
  const stable = desktopMotion.stable();
  const overStream = overVideo(lastPointer);
  // A key sent to the focused stream can close a remote menu while the mouse
  // stays still, so the player may have no current pointer coordinates.
  if (game && stable && !localMouseButtons.size && !remoteMouseButtons.size &&
      streamReady && !document.pointerLockElement && document.hasFocus() && !document.hidden &&
      menu.hidden && !interactive(document.activeElement) && overlay.classList.contains("modal-disabled") &&
      (overStream || (!native.available() && streamKeyActivated && !lastPointer))) {
    game.arm();
    const canResume = game.canResume();
    if (canResume || (game.armedForCapture() && (native.available() || navigator.userActivation?.isActive))) {
      enableGameMouse();
    }
  }
}

function followCursorState(status) {
  if (!streamReady || !game || !automaticMouse) return;
  if (status.mode !== "game" && status.mode !== "desktop") return;
  document.body.dataset.automaticMouse = status.mode;
  const changed = status.mode !== automaticMode;
  automaticMode = status.mode;
  if (automaticMode === "game") {
    tryAutomaticGameMouse();
  } else if (changed) {
    releaseMouse();
    if (!game.exit({ resume: true })) selectAutomaticDesktopMouse();
  }
}

async function pollCursorState() {
  if (automaticMouse === false) return;
  if (streamReady && !document.hidden) {
    try {
      const response = await fetch("/watch/cursor-state?hostId=" + encodeURIComponent(gatewayHost));
      if (response.ok && automaticMouse !== false) {
        const status = await response.json();
        if (automaticMouse === undefined) {
          automaticMouse = status.enabled;
          if (!automaticMouse && gameMousePreferred) game?.arm();
        }
        if (automaticMouse) followCursorState(status);
      }
    } catch {}
  }
  if (automaticMouse !== false) automaticTimer = setTimeout(pollCursorState, 160);
}
