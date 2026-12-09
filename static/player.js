import { mountDropdowns } from "/dropdown.js";
import { escapeInput, shortcutInput, shortcutRoute } from "./hub-shortcuts.js";
import { automaticCursorState, desktopPointer, gameMouse } from "./hub-game-mouse.js";
import { networkSampler } from "./hub-network.js";
import { fittedVideoRect, videoAspect } from "./hub-player-frame.js";

const element = (id) => document.getElementById(id);
const controls = element("hub-player-controls");
const toggle = element("player-toggle");
const inputSurface = element("input");
const streamRoot = element("root");
const dismiss = element("player-dismiss");
const overlay = element("modal-overlay");
const upstreamModal = element("modal-parent");
const menu = element("player-menu");
const videoFitButtons = menu.querySelectorAll("button[data-video-fit]");
const videoFitPreferenceKey = "hub.player.videoFit";
const network = element("player-network");
const networkPanel = element("player-network-panel");
const networkSettings = element("player-network-settings");
const networkPositions = networkSettings.querySelectorAll("[data-network-position]");
const networkPreferenceKey = "hub.player.network";
const lock = element("player-lock");
const mouseFeedback = element("player-mouse-feedback");
const mouseStatus = element("player-mouse-status");
const pausedMouseActions = element("player-mouse-actions");
const pausedEscape = element("player-paused-escape");
const resumeMouse = element("player-resume-mouse");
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
const streamPage = document.body.dataset.streamPage;
const trackedPage = /^[0-9a-f]{32}$/.test(streamPage || "");
const gameMousePreference = /^\d{1,10}$/.test(gatewayHost || "") ? "hub.player.gameMouse." + gatewayHost : null;
const os = navigator.userAgentData?.platform || navigator.platform || "";
const localPlatform = /mac/i.test(os) ? "macos" : /win/i.test(os) ? "windows" : /linux/i.test(os) ? "linux" : "unknown";
// The Hub refreshes Sunshine's cursor state at most once every 100 ms.
const CURSOR_POLL_MS = 115;
// MouseEvent.button and MouseEvent.buttons use different orders for right and middle.
const MOUSE_BUTTON_MASKS = [1, 4, 2, 8, 16];
let hostPlatform = "unknown";
let streamReady = false;
let viewedStream = false;
let lastPointer = null;
let pointerOutsidePage = false;
let streamKeyboardActive = false;
let previousApp = null;
const debugLines = [];
let connectionDeadline;
let startupPolling;
let networkTimer;
let getGatewayVideoRect;
let captureAspect;
let game;
let videoDecodeUnavailable = false;
let mouseStatusTimer;
let gameMousePreferred = false;
let captureClick = false;
let streamKeyActivated = false;
let streamClickActivated = false;
let escapeCaptured = false;
let escapeFallbackShown = false;
let fullscreenRequest = 0;
let escapeCapturePending = false;
let automaticMouse;
let automaticMode = null;
let automaticTimer;
const remoteMouseButtons = new Set();
const localMouseButtons = new Set();
const desktopMotion = desktopPointer(window);
const automaticCursor = automaticCursorState();
const networkPreference = { enabled: false, position: "right" };
const sampler = networkSampler({
  getStream: () => streamReady ? window.app?.getStream() : null,
  paint: paintNetworkStats,
});

try { preferences.value = localStorage.getItem("hub.player.shortcuts") === "raw" ? "raw" : "auto"; } catch {}
try { gameMousePreferred = gameMousePreference !== null && localStorage.getItem(gameMousePreference) === "1"; } catch {}
try { if (localStorage.getItem(videoFitPreferenceKey) === "contain") setVideoFit("contain"); } catch {}
try {
  const saved = JSON.parse(localStorage.getItem(networkPreferenceKey));
  networkPreference.enabled = saved?.enabled === true;
  if (saved?.position === "left") networkPreference.position = "left";
} catch {}
const dropdowns = mountDropdowns(menu, "select");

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
  if (automaticMouse) automaticCursor.remoteAction();
  const escape = { code: "Escape", key: "Escape" };
  sendRemoteKey("keydown", escape);
  sendRemoteKey("keyup", escape);
}

const conversion = shortcutInput(sendRemoteKey);
const escapeKeys = escapeInput({
  tap: () => {
    streamKeyActivated = game?.canResume() === true;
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
  if (!(rect?.width > 0 && rect.height > 0)) return false;
  const viewport = streamRoot.getBoundingClientRect();
  return event.clientX >= Math.max(viewport.left, rect.left) &&
    event.clientX < Math.min(viewport.right, rect.right) &&
    event.clientY >= Math.max(viewport.top, rect.top) &&
    event.clientY < Math.min(viewport.bottom, rect.bottom);
}

function outsideStream(event) {
  return streamReady && !document.pointerLockElement && !interactive(event.target) && !overVideo(event);
}

function absorbMouseEvent(event) {
  event.preventDefault();
  event.stopImmediatePropagation();
}

function cursorUnavailable() {
  return automaticMouse && automaticMode === "unavailable";
}

function mouseInputWaiting() {
  return game?.waiting() || (cursorUnavailable() && !automaticCursor.desktopFallback());
}

// The gateway listens for input on document. Let local controls handle their
// events first, and preserve the destination of a mouse press through release.
for (const surface of [controls, dismiss, mouseFeedback, element("player-wait")]) {
  for (const type of [
    "mousedown", "mouseup", "mousemove", "wheel", "contextmenu", "click", "auxclick", "dblclick",
    "pointerdown", "pointerup", "pointermove", "pointercancel",
    "touchstart", "touchmove", "touchend", "touchcancel", "keydown", "keyup", "keypress", "paste",
  ]) {
    surface.addEventListener(type, (event) => event.stopPropagation());
  }
}
window.addEventListener("mousedown", (event) => {
  streamKeyActivated = false;
  streamClickActivated = false;
  if (event.button === 0) captureClick = false;
  const localControl = interactive(event.target);
  if (localControl || outsideStream(event)) {
    localMouseButtons.add(event.button);
    if (!localControl) event.stopPropagation();
    return;
  }
  if (mouseInputWaiting()) {
    absorbMouseEvent(event);
    if (event.button === 0 && game?.waiting() && !event.sourceCapabilities?.firesTouchEvents && overVideo(event)) {
      // This press activates pointer lock locally. Do not click or shoot remotely.
      captureClick = true;
      enableGameMouseFromGesture();
    }
    return;
  }
  if (streamReady) {
    remoteMouseButtons.add(event.button);
    // A click can be the first event at this position after the cursor probe stops.
    if (cursorUnavailable() && automaticCursor.desktopFallback() && !document.pointerLockElement) {
      const rect = window.app?.getStreamRect();
      if (rect?.width > 0 && rect.height > 0) {
        input()?.sendMousePositionClientCoordinates(event.clientX, event.clientY, rect);
      }
    }
  }
}, true);
window.addEventListener("mouseup", (event) => {
  if (event.button === 0 && captureClick) {
    captureClick = false;
    absorbMouseEvent(event);
    return;
  }
  localMouseButtons.delete(event.button);
  const remotePress = remoteMouseButtons.delete(event.button);
  if (automaticMouse && remotePress && event.button === 0) {
    streamClickActivated = event.isTrusted && overVideo(event);
    automaticCursor.remoteAction();
  }
  const localControl = interactive(event.target);
  if (localControl || outsideStream(event)) {
    // Finish a remote press even when the release belongs to local UI.
    if (remotePress) input()?.onMouseUp(event);
    if (!localControl) event.stopPropagation();
  } else if (streamReady && !remotePress) {
    if (mouseInputWaiting()) absorbMouseEvent(event);
    else event.stopPropagation();
  }
}, true);
window.addEventListener("contextmenu", (event) => {
  if (outsideStream(event)) event.stopPropagation();
}, true);
window.addEventListener("wheel", (event) => {
  if (interactive(event.target)) return;
  if (outsideStream(event)) event.stopPropagation();
  else if (mouseInputWaiting()) absorbMouseEvent(event);
}, { capture: true, passive: false });
window.addEventListener("mousemove", (event) => {
  if (remoteMouseButtons.size || localMouseButtons.size) releaseMouse(event.buttons);
  if (game?.move(event)) {
    event.stopPropagation();
    return;
  }
  if (localMouseButtons.size && !remoteMouseButtons.size && !interactive(event.target)) {
    event.stopPropagation();
    return;
  }
  if (outsideStream(event)) {
    event.stopPropagation();
    return;
  }
  if (automaticMouse && streamReady && !event.sourceCapabilities?.firesTouchEvents) {
    const physicallyMoved = desktopMotion.moved(event);
    const dragging = remoteMouseButtons.size > 0 && event.buttons !== 0;
    if (!desktopMotion.stable() || !physicallyMoved || !automaticCursor.canSendAbsolute(dragging)) {
      event.stopPropagation();
    }
  }
}, true);

function releaseMouse(buttons = 0) {
  for (const button of remoteMouseButtons) {
    if (buttons & MOUSE_BUTTON_MASKS[button]) continue;
    remoteMouseButtons.delete(button);
    input()?.onMouseUp(new MouseEvent("mouseup", { button }));
  }
  for (const button of localMouseButtons) {
    if (!(buttons & MOUSE_BUTTON_MASKS[button])) localMouseButtons.delete(button);
  }
}

function routeKeyboard(event) {
  if (!streamReady || interactive(event.target)) return;
  if (!keyboardOverStream()) {
    event.stopPropagation();
    return;
  }
  if (preferences.value === "raw" || document.pointerLockElement || event.isComposing || event.type === "paste") return;
  if (conversion.handle(event, shortcutRoute(localPlatform, hostPlatform))) {
    event.preventDefault();
    event.stopImmediatePropagation();
  }
}
function keyboardOverStream(overStream = lastPointer ? overVideo(lastPointer) : !pointerOutsidePage) {
  return streamReady && menu.hidden && overlay.classList.contains("modal-disabled") &&
    (document.pointerLockElement === inputSurface || overStream);
}
function streamKeyboardFocused(target) {
  return keyboardOverStream() && !interactive(target);
}

function handlePlayerEscape(event) {
  const browserOwnsEscape = !escapeCaptured && Boolean(document.pointerLockElement || document.fullscreenElement);
  const handled = escapeKeys.handle(event, { focused: streamKeyboardFocused(event.target), browserOwnsEscape });
  if (!handled) return false;
  if (handled !== "browser") event.preventDefault();
  event.stopImmediatePropagation();
  return true;
}

window.addEventListener("keydown", (event) => {
  if (event.isTrusted) streamClickActivated = false;
  if (handlePlayerEscape(event)) return;
  if (event.isTrusted && !event.repeat) {
    const streamAction = streamKeyboardFocused(event.target) && !event.isComposing &&
      !["Tab", "Shift", "Control", "Meta", "Alt"].includes(event.key) &&
      !event.ctrlKey && !event.metaKey && !event.altKey;
    const resuming = game?.canResume() === true;
    if (automaticMouse && streamAction) automaticCursor.remoteAction(resuming || event.key === "Escape" || event.key === "Enter");
    streamKeyActivated = resuming && streamAction && event.key !== "Escape" && navigator.userActivation?.isActive === true;
  }
  if (event.key !== "Escape") return;
  if (event.target === menu.querySelector(".dropdown-trigger[aria-expanded='true']")) return;
  if (!menu.hidden && !document.pointerLockElement) {
    event.preventDefault();
    event.stopImmediatePropagation();
    setControls(false);
    toggle.focus();
  } else if (streamKeyboardFocused(event.target)) {
    event.stopImmediatePropagation();
  }
}, true);
window.addEventListener("keyup", handlePlayerEscape, true);
window.addEventListener("keydown", routeKeyboard, { capture: true });
window.addEventListener("keyup", routeKeyboard, { capture: true });
window.addEventListener("paste", routeKeyboard, { capture: true });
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
  const canFollow = !cursorUnavailable() || automaticCursor.desktopFallback();
  const overStream = overVideo(lastPointer);
  const inside = streamReady && !game?.waiting() && canFollow && !document.hidden &&
    !document.pointerLockElement && overStream;
  document.documentElement.classList.toggle("player-hide-cursor", Boolean(inside));

  const keyboardActive = keyboardOverStream(lastPointer ? overStream : !pointerOutsidePage);
  if (streamKeyboardActive === keyboardActive) return;
  streamKeyboardActive = keyboardActive;
  if (!keyboardActive) {
    escapeKeys.cancel();
    releaseInput();
  } else if (lastPointer) {
    const focused = document.activeElement;
    if (controls.contains(focused) || mouseFeedback.contains(focused)) {
      inputSurface.focus({ preventScroll: true });
    }
  }
}
function restoreCursor() {
  lastPointer = null;
  pointerOutsidePage = true;
  streamKeyActivated = false;
  streamClickActivated = false;
  controls.removeAttribute("data-edge-hover");
  updateCursor();
}
window.addEventListener("pointerdown", (event) => {
  if (event.pointerType === "mouse") {
    pointerOutsidePage = false;
    lastPointer = { target: event.target, clientX: event.clientX, clientY: event.clientY };
  } else if (overVideo(event)) {
    // Touch and pen users can still type with a connected keyboard.
    pointerOutsidePage = false;
    lastPointer = null;
  }
  updateCursor();
}, { capture: true, passive: true });
window.addEventListener("pointermove", (event) => {
  if (event.pointerType !== "mouse") return;
  pointerOutsidePage = false;
  lastPointer = { target: event.target, clientX: event.clientX, clientY: event.clientY };
  // Detect the top edge without placing a hit target over the video.
  const nearEdge = streamReady && menu.hidden && !document.pointerLockElement && !remoteMouseButtons.size &&
    (toggle.contains(event.target) || (event.buttons === 0 && event.clientY < 52 &&
      Math.abs(event.clientX - window.innerWidth / 2) < 72));
  if (nearEdge !== controls.hasAttribute("data-edge-hover")) {
    controls.toggleAttribute("data-edge-hover", nearEdge);
    lastPointer.target = document.elementFromPoint(event.clientX, event.clientY);
  }
  updateCursor();
  if (automaticMouse && automaticMode === "game") tryAutomaticGameMouse();
}, { capture: true, passive: true });
document.documentElement.addEventListener("pointerleave", (event) => {
  if (event.pointerType !== "mouse" || document.pointerLockElement) return;
  // Browser chrome and other apps may receive the actual button release.
  releaseMouse();
  restoreCursor();
});
document.addEventListener("pointerout", (event) => {
  if (event.pointerType === "mouse" && !event.relatedTarget && !document.pointerLockElement) restoreCursor();
});
window.addEventListener("pointercancel", (event) => {
  if (event.pointerType === "mouse") releaseMouse();
}, true);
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
function enableGameMouseFromGesture() {
  enableGameMouse();
  requestEscapeCapture();
}
lock.addEventListener("click", () => {
  stopAutomaticMouse();
  enableGameMouseFromGesture();
});
resumeMouse.addEventListener("click", enableGameMouseFromGesture);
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
  if (escapeCaptured) return "短按 Esc 发给游戏 · 长按 Esc 退出控制";
  return "Esc 释放鼠标 · F8 向游戏发送 Esc";
}

function announceGameMouse(state) {
  const visibleState = cursorUnavailable() ? "unavailable" : state;
  const needsManualMouse = visibleState === "unavailable" && !automaticCursor.desktopFallback();
  const messages = {
    armed: "点一下画面接管鼠标",
    pending: "正在锁定鼠标…",
    locked: lockedMouseMessage(),
    paused: escapeCaptured ? "点一下画面继续控鼠" : "鼠标已释放，可直接向游戏发送 Esc",
    desktop: "已恢复桌面鼠标",
    unavailable: needsManualMouse ? "自动鼠标暂不可用，已释放光标。" : "自动鼠标暂不可用，已切到桌面鼠标。",
    error: "鼠标未锁定，请再点一下画面。",
    unsupported: "此浏览器不支持锁定鼠标，请换用支持鼠标锁定的浏览器。",
  };
  clearTimeout(mouseStatusTimer);
  if (state === "locked" && !automaticMouse) rememberGameMouse(true);
  mouseStatus.textContent = messages[visibleState];
  const showEscapeFallback = visibleState === "locked" && !escapeCaptured && !escapeFallbackShown;
  if (showEscapeFallback) escapeFallbackShown = true;
  const routineSwitch = automaticMouse && !showEscapeFallback &&
    (visibleState === "pending" || visibleState === "locked" || visibleState === "desktop");
  mouseFeedback.hidden = !streamReady || routineSwitch;
  const showPauseActions = ["armed", "paused", "error"].includes(visibleState);
  pausedMouseActions.hidden = !showPauseActions && !needsManualMouse;
  pausedEscape.hidden = resumeMouse.hidden = !showPauseActions;
  if (visibleState === "locked" || visibleState === "desktop" || visibleState === "unsupported" ||
      (visibleState === "unavailable" && !needsManualMouse)) {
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
    controls.removeAttribute("data-edge-hover");
    advanced.open = false;
    for (const sync of dropdowns.values()) sync();
  }
  // A stationary cursor may now be over the newly opened panel or the video.
  if (lastPointer) {
    lastPointer.target = document.elementFromPoint(lastPointer.clientX, lastPointer.clientY);
  }
  updateCursor();
}
function paintNetworkStats(readout) {
  const { metrics = [], detail = "", variation = null } = readout ?? {};
  const wait = element("player-network-wait");
  wait.hidden = metrics.length > 0;
  if (!wait.hidden) wait.textContent = streamReady ? "正在更新网络数据…" : "等待串流连接…";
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
function stopNetworkSampling() {
  clearInterval(networkTimer);
  networkTimer = undefined;
  sampler.stop();
}
function syncNetworkPanel() {
  const { enabled, position } = networkPreference;
  networkPanel.hidden = !enabled;
  networkSettings.hidden = !enabled;
  networkPanel.dataset.position = position;
  network.setAttribute("aria-pressed", String(enabled));
  for (const button of networkPositions) {
    button.setAttribute("aria-pressed", String(button.dataset.networkPosition === position));
  }
  if (!enabled || !streamReady) {
    stopNetworkSampling();
    paintNetworkStats(null);
  } else if (networkTimer === undefined) {
    sampler.update();
    networkTimer = setInterval(sampler.update, 1000);
  }
}
function saveNetworkPreference() {
  try { localStorage.setItem(networkPreferenceKey, JSON.stringify(networkPreference)); } catch {}
  syncNetworkPanel();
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
function setVideoFit(fit) {
  document.body.dataset.videoFit = fit;
  for (const button of videoFitButtons) {
    button.setAttribute("aria-pressed", String(button.dataset.videoFit === fit));
  }
  syncVideoFit();
  updateCursor();
}
for (const button of videoFitButtons) {
  button.addEventListener("click", () => {
    const fit = button.dataset.videoFit;
    setVideoFit(fit);
    try { localStorage.setItem(videoFitPreferenceKey, fit); } catch {}
  });
}
network.addEventListener("click", () => {
  networkPreference.enabled = !networkPreference.enabled;
  saveNetworkPreference();
  dismissControls(true);
});
for (const button of networkPositions) {
  button.addEventListener("click", () => {
    networkPreference.position = button.dataset.networkPosition;
    saveNetworkPreference();
  });
}
window.addEventListener("pagehide", stopNetworkSampling);
window.addEventListener("pageshow", (event) => {
  if (!trackedPage && event.persisted) syncNetworkPanel();
});
advanced.addEventListener("toggle", () => {
  if (!advanced.open) for (const sync of dropdowns.values()) sync();
});

function syncInputSettings() {
  const app = window.app;
  const config = app?.getInputConfig?.();
  mouseMode.disabled = touchMode.disabled = !streamReady || !config;
  if (config) {
    mouseMode.value = game?.waiting() ? "relative" : config.mouseMode;
    touchMode.value = config.touchMode;
  }
  touchMode.options[0].disabled = !input()?.getCapabilities?.()?.touch;
  dropdowns.get(mouseMode)?.();
  dropdowns.get(touchMode)?.();
  keyboard.disabled = !streamReady || !app?.getScreenKeyboard;
  sendKey.disabled = !streamReady || !app?.sidebar?.sendKeycodeButton;
  pausedEscape.disabled = remoteEscape.disabled = !streamReady || !input();
}
for (const [select, name] of [[mouseMode, "mouseMode"], [touchMode, "touchMode"]]) {
  select.addEventListener("change", () => {
    const app = window.app;
    if (!streamReady || !app) return;
    if (name === "mouseMode" && select.value === "relative") {
      stopAutomaticMouse();
      syncInputSettings();
      enableGameMouseFromGesture();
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
function sendEscapeFromControls() {
  setControls(false);
  inputSurface.focus({ preventScroll: true });
  tapRemoteEscape();
}
remoteEscape.addEventListener("click", sendEscapeFromControls);
pausedEscape.addEventListener("click", sendEscapeFromControls);
async function requestEscapeCapture() {
  const fullscreenSurface = document.fullscreenElement;
  if (!fullscreenSurface || escapeCaptured || escapeCapturePending || !navigator.keyboard?.lock) return;
  const change = fullscreenRequest;
  escapeCapturePending = true;
  try {
    await navigator.keyboard.lock(["Escape"]);
    if (change === fullscreenRequest && document.fullscreenElement === fullscreenSurface) escapeCaptured = true;
  } catch {
    // A subsequent user gesture can retry a dismissed keyboard-lock prompt.
  } finally {
    if (change === fullscreenRequest) {
      escapeCapturePending = false;
      if (document.pointerLockElement === inputSurface) mouseStatus.textContent = lockedMouseMessage();
    }
  }
}
document.addEventListener("fullscreenchange", () => {
  fullscreenRequest += 1;
  escapeKeys.cancel();
  escapeCaptured = false;
  escapeCapturePending = false;
  const isFullscreen = Boolean(document.fullscreenElement);
  element("player-fullscreen-label").textContent = isFullscreen ? "退出全屏" : "全屏";
  setControls(false);
  if (document.pointerLockElement === inputSurface) mouseStatus.textContent = lockedMouseMessage();
  if (isFullscreen) requestEscapeCapture();
  else navigator.keyboard?.unlock?.();
});
element("player-retry").addEventListener("click", () => location.reload());
const retryH264 = element("player-retry-h264");
const selectedCodec = params.get("videoCodec");
retryH264.hidden = !["auto", "h265", "av1"].includes(selectedCodec);
retryH264.addEventListener("click", () => {
  const url = new URL(location.href);
  url.searchParams.set("videoCodec", "h264");
  url.searchParams.set("hdr", "false");
  url.searchParams.set("dataTransport", "auto");
  location.replace(url.href);
});
controls.addEventListener("focusin", releaseInput);

function syncVideoFit() {
  const media = streamRoot.querySelector(".video-stream");
  const aspect = media && getGatewayVideoRect ? videoAspect(media, getGatewayVideoRect) : 0;
  streamRoot.toggleAttribute("data-frame-sized", aspect > 0);
  if (!(aspect > 0)) {
    streamRoot.style.removeProperty("--player-frame-width");
    streamRoot.style.removeProperty("--player-frame-height");
    return;
  }
  const viewport = streamRoot.getBoundingClientRect();
  const frame = fittedVideoRect(viewport, aspect, document.body.dataset.videoFit === "cover", captureAspect);
  streamRoot.style.setProperty("--player-frame-width", `${frame.width}px`);
  streamRoot.style.setProperty("--player-frame-height", `${frame.height}px`);
}

async function loadCaptureAspect() {
  if (!trackedPage) return;
  for (const delay of [0, 900, 1800]) {
    if (delay) await new Promise((resolve) => setTimeout(resolve, delay));
    if (!streamReady) return;
    try {
      const response = await fetch(`/watch/capture?hubPage=${streamPage}`, { cache: "no-store" });
      if (!response.ok) return;
      const capture = await response.json();
      if (!streamReady) return;
      if (capture?.width > 0 && capture.height > 0) {
        captureAspect = capture.width / capture.height;
        syncVideoFit();
        updateCursor();
        return;
      }
    } catch {
      // Keep fitting the encoded frame while capture dimensions are unavailable.
    }
  }
}

// Reflect the gateway's connection events in the Hub controls.
function paint(state, message, help) {
  streamReady = state === "ready";
  if (streamReady && !viewedStream) {
    viewedStream = true;
    reportStreamPage("touch");
    loadCaptureAspect();
  }
  if (streamReady) syncVideoFit();
  document.body.dataset.playerState = state;
  element("player-wait").hidden = streamReady;
  const status = element("player-status");
  status.textContent = { ready: "已连接", loading: "正在连接", error: "连接中断" }[state];
  status.removeAttribute("title");
  lock.disabled = !streamReady;
  fullscreen.disabled = !streamReady;
  syncNetworkPanel();
  syncInputSettings();
  if (!streamReady) {
    escapeKeys.cancel();
    mouseFeedback.hidden = true;
    automaticCursor.reset();
    automaticMode = null;
    delete document.body.dataset.automaticMouse;
    game?.exit();
  } else {
    if (automaticMouse === undefined && gatewayHost && matchMedia("(any-pointer: fine)").matches) {
      startCursorPolling();
    } else if (automaticMouse === false && gameMousePreferred && matchMedia("(any-pointer: fine)").matches) {
      game?.arm();
    }
  }
  if (message) element("player-message").textContent = message;
  if (help) element("player-help").textContent = help;
  element("player-recovery").hidden = state !== "error";
  diagnostic.hidden = state !== "error";
  updateCursor();
}
function failure() {
  clearTimeout(connectionDeadline);
  if (videoDecodeUnavailable) {
    retryH264.hidden = false;
    paint("error", "浏览器无法解码当前串流", "可以用 H.264 和自动连接方式重试。");
  } else {
    paint("error", "暂时无法连接", "确认主机在线后重试。");
  }
}
function activeVideo() {
  const frame = window.app?.getStreamRect();
  return frame?.width > 0 && frame?.height > 0 && Boolean(streamRoot.querySelector(".video-stream"));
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
    if (data.videoFallback === "h264") {
      const status = element("player-status");
      status.textContent = "已连接 · H.264";
      status.title = "浏览器无法通过 WebSocket 解码所选格式，本次使用 H.264。";
    }
  } else if (data.type === "videoDecodeUnavailable") {
    videoDecodeUnavailable = true;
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
    const getContainedRect = getGatewayVideoRect = app.getStreamRect.bind(app);
    // Input uses the entire encoded frame, including regions clipped by the viewport.
    app.getStreamRect = () => {
      const media = streamRoot.querySelector(".video-stream");
      if (!media) return getContainedRect();
      const aspect = videoAspect(media, getContainedRect);
      return aspect > 0
        ? fittedVideoRect(media.getBoundingClientRect(), aspect, document.body.dataset.videoFit === "cover")
        : getContainedRect();
    };
    syncVideoFit();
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
      stable: desktopMotion.stable,
    });
    app.getStream()?.addInfoListener(followInfo);
    clearInterval(startupPolling);
  }
  followNativeModal();
}
streamRoot.addEventListener("loadedmetadata", syncVideoFit, true);
streamRoot.addEventListener("resize", syncVideoFit, true);
new ResizeObserver(syncVideoFit).observe(streamRoot);
new MutationObserver(syncVideoFit).observe(streamRoot, {
  childList: true, subtree: true, attributeFilter: ["width", "height"],
});
new MutationObserver(bindPlayer).observe(upstreamModal, { childList: true, subtree: true, characterData: true });
new MutationObserver(bindPlayer).observe(overlay, { attributes: true, attributeFilter: ["class"] });
startupPolling = setInterval(bindPlayer, 150);
connectionDeadline = setTimeout(() => {
  clearInterval(startupPolling);
  if (!streamReady) failure();
}, 22_000);
paint("loading");

function reportStreamPage(action) {
  if (!trackedPage) return;
  const path = "/api/stream-pages/" + action;
  const keepalive = action === "leave";
  const connected = viewedStream || document.body.dataset.streamConfirmed === "true";
  const body = JSON.stringify({ page: streamPage, connected });
  if (keepalive && navigator.sendBeacon?.(path, new Blob([body], { type: "application/json" }))) return;
  fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Hub-Request": "1" },
    body,
    keepalive,
  }).catch(() => {});
}

if (trackedPage) {
  const touch = () => reportStreamPage("touch");
  const touchWhenVisible = () => { if (!document.hidden) touch(); };
  const keepPage = setInterval(touch, 30_000);
  document.addEventListener("hub-stream-confirmed", touch);
  if (document.body.dataset.streamConfirmed === "true") touch();
  window.addEventListener("online", touch);
  document.addEventListener("visibilitychange", touchWhenVisible);
  window.addEventListener("pagehide", () => {
    clearInterval(keepPage);
    document.removeEventListener("hub-stream-confirmed", touch);
    window.removeEventListener("online", touch);
    document.removeEventListener("visibilitychange", touchWhenVisible);
    reportStreamPage("leave");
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
  if (cursorUnavailable()) mouseFeedback.hidden = true;
  automaticMouse = false;
  automaticMode = null;
  automaticCursor.reset();
  clearTimeout(automaticTimer);
  delete document.body.dataset.automaticMouse;
}

function startCursorPolling() {
  if (automaticTimer === undefined) automaticTimer = setTimeout(pollCursorState, 0);
}

function tryAutomaticGameMouse() {
  if (!automaticCursor.canCapture()) return;
  const stable = desktopMotion.stable();
  const overStream = overVideo(lastPointer);
  // A key sent to the focused stream can close a remote menu while the mouse
  // stays still, so the player may have no current pointer coordinates.
  if (game && stable && !localMouseButtons.size && !remoteMouseButtons.size &&
      streamReady && !document.pointerLockElement && document.hasFocus() && !document.hidden &&
      !controls.hasAttribute("data-edge-hover") &&
      menu.hidden && !interactive(document.activeElement) && overlay.classList.contains("modal-disabled") &&
      (overStream || (streamKeyActivated && !lastPointer))) {
    game.arm();
    const canResume = game.canResume();
    if (canResume || (streamClickActivated && game.armedForCapture() && navigator.userActivation?.isActive)) {
      streamClickActivated = false;
      enableGameMouse();
    }
  }
}

function followCursorState(status, requestedAt) {
  if (!streamReady || !game || !automaticMouse) return;
  // The Hub reports how far before this request it started the upstream check.
  // Use the browser's request clock as a lower bound without synchronizing clocks.
  const age = status?.checked_before_request_ms;
  const checkedAt = Number.isFinite(age) && age >= 0 ? requestedAt - age : null;
  const sampleAt = Number.isSafeInteger(status?.sample_at) ? status.sample_at : null;
  const next = automaticCursor.update(status?.mode, checkedAt, sampleAt, status?.probe_version);
  if (!next) return;
  const previous = automaticMode;
  automaticMode = next;
  document.body.dataset.automaticMouse = next;
  if (automaticMode === "game") {
    if (previous === "unavailable") mouseFeedback.hidden = true;
    tryAutomaticGameMouse();
  } else if (next !== previous) {
    if (previous === "game") releaseMouse();
    if (next === "unavailable") announceGameMouse("unavailable");
    else if (previous === "unavailable") mouseFeedback.hidden = true;
    if (!game.exit({ resume: true })) selectAutomaticDesktopMouse();
  }
}

async function pollCursorState() {
  if (automaticMouse === false) return;
  const requestedAt = performance.now();
  if (streamReady && !document.hidden) {
    let status;
    const controller = new AbortController();
    const deadline = setTimeout(() => controller.abort(), 1200);
    try {
      const response = await fetch("/watch/cursor-state?hostId=" + encodeURIComponent(gatewayHost), { signal: controller.signal });
      if (response.ok) status = await response.json();
    } catch {} finally { clearTimeout(deadline); }
    if (automaticMouse === undefined && typeof status?.enabled === "boolean") {
      automaticMouse = status.enabled;
      if (!automaticMouse && gameMousePreferred) game?.arm();
    }
    if (automaticMouse && status?.setup_failed) {
      stopAutomaticMouse();
      releaseMouse();
      if (!game?.exit()) selectAutomaticDesktopMouse();
    }
    if (automaticMouse) followCursorState(status, requestedAt);
  }
  if (automaticMouse !== false) {
    // Count request time as part of the interval while keeping the requests serial.
    const delay = Math.max(0, CURSOR_POLL_MS - (performance.now() - requestedAt));
    automaticTimer = setTimeout(pollCursorState, delay);
  }
}
