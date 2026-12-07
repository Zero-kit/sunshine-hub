export function nativeMouse(window, status) {
  const origin = window.location.origin;
  let available = false;
  let pending;
  let timer;
  let handleMove;
  let handleRelease;

  function post(type) {
    window.postMessage({ source: "hub-player-mouse", type }, origin);
  }

  function settle(captured) {
    if (!pending) return;
    clearTimeout(timer);
    const resolve = pending;
    pending = undefined;
    resolve(captured);
  }

  window.addEventListener("message", (event) => {
    const message = event.data;
    if (event.source !== window || event.origin !== origin || message?.source !== "hub-native-mouse") return;
    switch (message.type) {
      case "connected":
        if (message.connected) post("status");
        else {
          if (available) status("closed");
          available = false;
          settle(false);
          handleRelease?.();
        }
        break;
      case "status":
        available = message.available === true;
        status(available ? "ready" : message.reason);
        break;
      case "state":
        if (message.captured === true && !pending) {
          post("release");
          break;
        }
        settle(message.captured === true);
        if (!message.captured) handleRelease?.();
        break;
      case "move":
        if (Number.isSafeInteger(message.x) && Number.isSafeInteger(message.y)) {
          handleMove?.(message.x, message.y);
        }
        break;
    }
  });
  post("status");

  return {
    available: () => available,
    listen(move, release) {
      handleMove = move;
      handleRelease = release;
    },
    capture() {
      return new Promise((resolve) => {
        pending = resolve;
        timer = setTimeout(() => {
          settle(false);
          post("release");
        }, 1100);
        post("capture");
      });
    },
    release: () => post("release"),
  };
}
