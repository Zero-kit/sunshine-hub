(() => {
  const port = chrome.runtime.connect({ name: "hub-native-mouse" });
  const origin = location.origin;
  let captured = false;
  const send = (data) => window.postMessage({ ...data, source: "hub-native-mouse" }, origin);
  function release() {
    captured = false;
    port.postMessage({ type: "release" });
  }
  function onPage(event) {
    const message = event.data;
    if (event.source !== window || event.origin !== origin || message?.source !== "hub-player-mouse") return;
    if (message.type === "release") release();
    else if (message.type === "status") port.postMessage({ type: "status" });
    else if (message.type === "capture") {
      if (document.hasFocus() && !document.hidden && document.body?.dataset.playerState === "ready") {
        port.postMessage({ type: "capture" });
      } else {
        send({ type: "state", captured: false });
      }
    }
  }
  function onVisibility() {
    if (document.hidden) release();
  }
  const heartbeat = setInterval(() => {
    if (!captured) return;
    if (document.hasFocus() && !document.hidden && document.body?.dataset.playerState === "ready") {
      port.postMessage({ type: "ping" });
    } else {
      release();
    }
  }, 200);
  port.onMessage.addListener((message) => {
    if (message.type === "state") captured = message.captured === true;
    send(message);
  });
  port.onDisconnect.addListener(() => {
    clearInterval(heartbeat);
    window.removeEventListener("message", onPage);
    window.removeEventListener("blur", release);
    window.removeEventListener("pagehide", release);
    document.removeEventListener("visibilitychange", onVisibility);
    send({ type: "state", captured: false });
    send({ type: "connected", connected: false });
  });
  window.addEventListener("message", onPage);
  window.addEventListener("blur", release);
  window.addEventListener("pagehide", release);
  document.addEventListener("visibilitychange", onVisibility);
  send({ type: "connected", connected: true });
})();
