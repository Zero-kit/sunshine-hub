const LOCK_SETTLE_MS = 90;
const LOCK_TRANSITION_MS = 240;
export function gameMouse({ document, surface, getMode, setMode, send, announce,
  stable = () => true, now = () => performance.now() }) {
  let desktopMode = null;
  let captured = false;
  let pending = null;
  let restoring = false;
  let lockedAt = 0;
  let acceptMovementAt = 0;
  let settleCoordinatesUntil = 0;
  let lockedPosition = null;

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
      const paused = pending.paused;
      pending = null;
      captured = true;
      if (restoring || paused) {
        document.exitPointerLock();
        return;
      }
      // The browser can emit a burst of recentering events after lock.
      lockedAt = now();
      acceptMovementAt = lockedAt + LOCK_SETTLE_MS;
      settleCoordinatesUntil = lockedAt + LOCK_TRANSITION_MS;
      lockedPosition = null;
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
    if (desktopMode !== null || typeof surface.requestPointerLock !== "function") return false;
    desktopMode = getMode();
    if (desktopMode !== null) announce("armed");
    return desktopMode !== null;
  }

  async function enable() {
    if (captured || pending) return;
    if (typeof surface.requestPointerLock !== "function") {
      announce("unsupported");
      return;
    }
    desktopMode ??= getMode();
    if (desktopMode === null) return;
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
    return desktopMode !== null && (!captured || restoring || document.pointerLockElement !== surface);
  }

  function move(event) {
    if (desktopMode === null) return false;
    if (waiting()) return true;
    const time = now();
    const oldEvent = event.timeStamp < acceptMovementAt;
    const { clientX, clientY } = event;
    let positionChanged = false;
    if (time < settleCoordinatesUntil && !(event.timeStamp < lockedAt) &&
        Number.isFinite(clientX) && Number.isFinite(clientY)) {
      // Pointer lock freezes client coordinates. A change during handoff is a
      // queued position update, not a relative movement to send to the game.
      positionChanged = lockedPosition !== null && (clientX !== lockedPosition.x || clientY !== lockedPosition.y);
      lockedPosition = { x: clientX, y: clientY };
    }
    if (stable() && !positionChanged && time >= acceptMovementAt && !oldEvent) {
      // Relative movement is independent of the size of the displayed video.
      const { movementX: x, movementY: y } = event;
      if (Number.isFinite(x) && Number.isFinite(y) && (x || y)) {
        send(x, y);
      }
    }
    return true;
  }

  function pause() {
    if (pending) {
      pending.paused = true;
      return true;
    }
    if (!captured || document.pointerLockElement !== surface) return false;
    document.exitPointerLock();
    return true;
  }

  function exit(nextMode = desktopMode) {
    if (desktopMode === null) return false;
    desktopMode = nextMode;
    restoring = true;
    if (pending) return true;
    if (captured && document.pointerLockElement === surface) {
      document.exitPointerLock();
    } else {
      restore();
    }
    return true;
  }

  return { arm, enable, move, waiting, pause, exit };
}

// Moving or resizing the local browser can generate mouse events from layout.
export function desktopPointer(view, now = () => performance.now()) {
  let lastGeometry = [view.screenX, view.screenY, view.innerWidth, view.innerHeight];
  let stableAt = 0;

  function stable() {
    const geometry = [view.screenX, view.screenY, view.innerWidth, view.innerHeight];
    if (geometry.some((value, index) => value !== lastGeometry[index])) {
      lastGeometry = geometry;
      stableAt = now() + 180;
    }
    return now() >= stableAt;
  }

  return { stable };
}
