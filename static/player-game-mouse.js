export function gameMouse({ document, surface, getMode, setMode, send, announce, discardRecenter = false }) {
  let desktopMode = null;
  let captured = false;
  let pending = null;
  let restoring = false;
  let resumeAfterExit = false;
  let ignoreFirstMovement = false;

  function restore() {
    setMode(desktopMode);
    desktopMode = null;
    captured = false;
    pending = null;
    restoring = false;
    announce("desktop");
  }

  document.addEventListener("pointerlockchange", () => {
    if (desktopMode === null) return;
    if (pending && document.pointerLockElement === surface) {
      pending = null;
      captured = true;
      if (restoring) {
        document.exitPointerLock();
        return;
      }
      ignoreFirstMovement = discardRecenter;
      setMode("relative");
      announce("locked");
    } else if (captured && document.pointerLockElement !== surface) {
      captured = false;
      if (restoring) restore();
      else announce("paused");
    }
  });
  document.addEventListener("pointerlockerror", () => {
    if (pending?.legacy) {
      pending = null;
      if (restoring) restore();
      else announce("error");
    }
  });

  function request(attempt, options) {
    const result = options ? surface.requestPointerLock(options) : surface.requestPointerLock();
    attempt.legacy = !result?.then;
    return result;
  }

  function arm() {
    if (desktopMode !== null || typeof surface.requestPointerLock !== "function") return;
    desktopMode = getMode();
    if (desktopMode !== null) announce("armed");
  }

  async function enable() {
    if (captured || pending) return;
    if (typeof surface.requestPointerLock !== "function") {
      announce("unsupported");
      return;
    }
    desktopMode ??= getMode();
    if (desktopMode === null) return;
    resumeAfterExit = false;
    const attempt = { legacy: false };
    pending = attempt;
    announce("pending");
    try {
      try {
        await request(attempt, { unadjustedMovement: true });
      } catch (error) {
        if (pending !== attempt) return;
        if (restoring) {
          restore();
          return;
        }
        if (error?.name !== "NotSupportedError") throw error;
        await request(attempt);
      }
    } catch {
      if (pending === attempt) {
        pending = null;
        if (restoring) restore();
        else announce("error");
      }
    }
  }

  function waiting() {
    return desktopMode !== null && (!captured || restoring || document.pointerLockElement !== surface);
  }

  function move(event) {
    if (desktopMode === null) return false;
    if (!waiting()) {
      // Relative movement is independent of the size of the displayed video.
      const { movementX: x, movementY: y } = event;
      if (Number.isFinite(x) && Number.isFinite(y) && (x || y)) {
        // macOS can fold the browser's pointer recentering into the first
        // nonzero movement after acquiring a lock.
        if (ignoreFirstMovement) {
          ignoreFirstMovement = false;
          return true;
        }
        send(x, y);
      }
    }
    return true;
  }

  function pause() {
    resumeAfterExit = false;
    if (!captured || document.pointerLockElement !== surface) return false;
    document.exitPointerLock();
    return true;
  }

  function exit({ resume = false } = {}) {
    if (!resume) resumeAfterExit = false;
    if (desktopMode === null) return false;
    restoring = true;
    if (pending) return true;
    if (captured && document.pointerLockElement === surface) {
      resumeAfterExit = resume;
      document.exitPointerLock();
    } else {
      restore();
    }
    return true;
  }

  // Chromium can grant another lock when the page released the previous one.
  function canResume() {
    return resumeAfterExit && !captured && !pending && !restoring;
  }

  return { arm, enable, move, waiting, pause, exit, canResume };
}
