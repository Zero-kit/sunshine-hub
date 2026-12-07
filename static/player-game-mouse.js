const LOCK_SETTLE_MS = 90;

export function gameMouse({ document, surface, getMode, setMode, send, announce, native, now = () => performance.now() }) {
  let desktopMode = null;
  let captured = false;
  let pending = null;
  let restoring = false;
  let resumeAfterExit = false;
  let armedForCapture = false;
  let acceptMovementAt = 0;
  let nativeLocked = false;

  function restore() {
    setMode(desktopMode);
    desktopMode = null;
    captured = false;
    pending = null;
    restoring = false;
    armedForCapture = false;
    announce("desktop");
  }

  function lostCapture() {
    captured = false;
    if (restoring) restore();
    else announce("paused");
  }

  native?.listen((x, y) => {
    if (nativeLocked && captured && !restoring && (x || y)) send(x, y);
  }, () => {
    if (!nativeLocked) return;
    nativeLocked = false;
    lostCapture();
  });

  document.addEventListener("pointerlockchange", () => {
    if (desktopMode === null) return;
    if (pending && document.pointerLockElement === surface) {
      const paused = pending.paused;
      pending = null;
      captured = true;
      if (restoring || paused) {
        document.exitPointerLock();
        return;
      }
      // The browser can emit a burst of recentering events after lock.
      acceptMovementAt = now() + LOCK_SETTLE_MS;
      setMode("relative");
      announce("locked");
    } else if (captured && !nativeLocked && document.pointerLockElement !== surface) {
      lostCapture();
    }
  });
  document.addEventListener("pointerlockerror", () => {
    if (pending?.legacy) {
      const paused = pending.paused;
      pending = null;
      if (restoring) restore();
      else announce(paused ? "paused" : "error");
    }
  });

  function request(attempt, options) {
    const result = options ? surface.requestPointerLock(options) : surface.requestPointerLock();
    attempt.legacy = !result?.then;
    return result;
  }

  function arm() {
    if (desktopMode !== null || (!native?.available() && typeof surface.requestPointerLock !== "function")) return false;
    desktopMode = getMode();
    armedForCapture = desktopMode !== null;
    if (desktopMode !== null) announce("armed");
    return desktopMode !== null;
  }

  async function enable() {
    if (captured || pending) return;
    const useNative = native?.available();
    if (!useNative && typeof surface.requestPointerLock !== "function") {
      announce("unsupported");
      return;
    }
    desktopMode ??= getMode();
    if (desktopMode === null) return;
    resumeAfterExit = false;
    armedForCapture = false;
    const attempt = { legacy: false };
    pending = attempt;
    announce("pending");
    if (useNative) {
      const locked = await native.capture();
      pending = null;
      if (locked) {
        captured = nativeLocked = true;
        if (restoring || attempt.paused) native.release();
        else {
          setMode("relative");
          announce("locked");
        }
      } else if (restoring) restore();
      else announce(attempt.paused ? "paused" : "error");
      return;
    }
    try {
      try {
        await request(attempt, { unadjustedMovement: true });
      } catch (error) {
        if (pending !== attempt) return;
        if (restoring) {
          restore();
          return;
        }
        if (attempt.paused) throw error;
        if (error?.name !== "NotSupportedError") throw error;
        await request(attempt);
      }
    } catch {
      if (pending === attempt) {
        pending = null;
        if (restoring) restore();
        else announce(attempt.paused ? "paused" : "error");
      }
    }
  }

  function waiting() {
    return desktopMode !== null && (!captured || restoring || (!nativeLocked && document.pointerLockElement !== surface));
  }

  function move(event) {
    if (desktopMode === null) return false;
    if (!nativeLocked && !waiting() && now() >= acceptMovementAt &&
        !(event.timeStamp < acceptMovementAt)) {
      // Relative movement is independent of the size of the displayed video.
      const { movementX: x, movementY: y } = event;
      if (Number.isFinite(x) && Number.isFinite(y) && (x || y)) {
        send(x, y);
      }
    }
    return true;
  }

  function pause() {
    resumeAfterExit = false;
    armedForCapture = false;
    if (pending) {
      pending.paused = true;
      return true;
    }
    if (!captured || (!nativeLocked && document.pointerLockElement !== surface)) return false;
    if (nativeLocked) {
      captured = false;
      native.release();
    } else document.exitPointerLock();
    return true;
  }

  function exit({ resume = false } = {}) {
    if (!resume) resumeAfterExit = false;
    if (desktopMode === null) return false;
    restoring = true;
    if (pending) return true;
    if (nativeLocked || (captured && document.pointerLockElement === surface)) {
      resumeAfterExit = resume;
      if (nativeLocked) native.release();
      else document.exitPointerLock();
    } else {
      restore();
    }
    return true;
  }

  // Chromium can grant another lock when the page released the previous one.
  function canResume() {
    return resumeAfterExit && !captured && !pending && !restoring;
  }

  return {
    arm, enable, move, waiting, pause, exit, canResume,
    armedForCapture: () => armedForCapture,
    nativeCaptured: () => nativeLocked,
  };
}

// Moving or resizing the local browser can generate mouse events from layout.
export function desktopPointer(view, now = () => performance.now()) {
  let lastGeometry = [view.screenX, view.screenY, view.innerWidth, view.innerHeight];
  let lastPosition = null;
  let stableAt = 0;

  function stable() {
    const geometry = [view.screenX, view.screenY, view.innerWidth, view.innerHeight];
    if (geometry.some((value, index) => value !== lastGeometry[index])) {
      lastGeometry = geometry;
      stableAt = now() + 180;
    }
    return now() >= stableAt;
  }

  function moved({ screenX, screenY }) {
    const changed = !lastPosition || screenX !== lastPosition.x || screenY !== lastPosition.y;
    lastPosition = { x: screenX, y: screenY };
    return changed;
  }

  return { stable, moved };
}
