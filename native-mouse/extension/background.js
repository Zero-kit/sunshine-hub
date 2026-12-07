const hostName = "io.github.zero_kit.sunshine_hub_mouse";
const authorized = new Set();
let current;

function isPlayer(value) {
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && url.pathname === "/watch/stream.html";
  } catch {
    return false;
  }
}

function badge(tabId, text) {
  chrome.action.setBadgeText({ tabId, text }).catch(() => {});
}

chrome.action.onClicked.addListener(async (tab) => {
  if (!isPlayer(tab.url) || tab.id === undefined) {
    if (tab.id !== undefined) badge(tab.id, "–");
    return;
  }
  if (current?.tabId === tab.id) {
    current.close();
    return;
  }
  authorized.add(tab.id);
  try {
    await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ["bridge.js"] });
  } catch {
    authorized.delete(tab.id);
    badge(tab.id, "!");
  }
});

chrome.runtime.onConnect.addListener((page) => {
  const tabId = page.sender?.tab?.id;
  if (page.name !== "hub-native-mouse" || page.sender?.frameId !== 0 ||
      !authorized.delete(tabId) || !isPlayer(page.sender.url)) {
    page.disconnect();
    return;
  }
  if (current) current.close();
  const native = chrome.runtime.connectNative(hostName);
  const session = { tabId, close };
  current = session;
  let closed = false;
  function close() {
    if (closed) return;
    closed = true;
    if (current === session) current = undefined;
    native.disconnect();
    page.disconnect();
    badge(tabId, "");
  }
  page.onDisconnect.addListener(close);
  native.onDisconnect.addListener(() => {
    if (closed) return;
    page.postMessage({ type: "status", available: false, reason: chrome.runtime.lastError ? "helper" : "closed" });
    close();
  });
  native.onMessage.addListener((message) => {
    page.postMessage(message);
    if (message.type === "status") badge(tabId, message.available ? "ON" : "!");
  });
  page.onMessage.addListener(({ type }) => {
    if (["status", "capture", "release", "ping"].includes(type)) native.postMessage({ type });
  });
  native.postMessage({ type: "status" });
});
