const OFFICE_KEYS = new Set(["KeyA", "KeyC", "KeyF", "KeyS", "KeyV", "KeyX", "KeyZ"]);
const MODIFIERS = new Set(["MetaLeft", "MetaRight", "ControlLeft", "ControlRight", "ShiftLeft", "ShiftRight", "AltLeft", "AltRight"]);

export function escapeInput({ tap, hold, delay = 700 }) {
  let started = null;
  let timer;
  let swallowRelease = false;
  let fallbackPressed = false;

  function cancel() {
    clearTimeout(timer);
    started = null;
  }

  function handle(event, { focused, browserOwnsEscape = false }) {
    if (event.key === "F8") {
      if (event.type === "keyup") {
        const handled = fallbackPressed;
        fallbackPressed = false;
        return handled;
      }
      if (event.repeat) return fallbackPressed;
      fallbackPressed = focused && browserOwnsEscape &&
        !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey;
      if (!fallbackPressed) return false;
      tap();
      return true;
    }
    if (event.key !== "Escape") return false;
    const capture = focused && !browserOwnsEscape;
    const browserEscape = focused && browserOwnsEscape;
    if (event.type === "keydown") {
      if (event.repeat) {
        // The browser may have consumed the initial press while unlocking.
        swallowRelease ||= focused;
        if (browserEscape) return "browser";
        return swallowRelease;
      }
      cancel();
      swallowRelease = focused;
      if (capture) {
        started = event.timeStamp;
        timer = setTimeout(() => {
          started = null;
          hold();
        }, delay);
      }
      return browserEscape ? "browser" : capture;
    }
    if (!swallowRelease) return browserEscape ? "browser" : focused;
    swallowRelease = false;
    const down = started;
    cancel();
    if (down !== null && capture) {
      if (event.timeStamp - down >= delay) hold();
      else tap();
    }
    return browserEscape ? "browser" : true;
  }

  return { handle, cancel };
}

export function shortcutRoute(client, host) {
  if (host === "macos" && (client === "windows" || client === "linux")) return { from: "Control", to: "Meta" };
  if (client === "macos" && (host === "windows" || host === "linux")) return { from: "Meta", to: "Control" };
  return null;
}

export function shortcutInput(send) {
  let modifier = null;
  let forwarded = false;
  let used = false;
  const converted = new Map();
  const suppressedReleases = new Set();

  function of(event) {
    return { code: event.code, key: event.key, location: event.location,
      ctrlKey: event.ctrlKey, metaKey: event.metaKey, shiftKey: event.shiftKey, altKey: event.altKey };
  }

  function adapt(event, to) {
    return { ...event, metaKey: to === "Meta", ctrlKey: to === "Control" };
  }

  function destination(route, pressed, event) {
    const side = modifier.code.endsWith("Right") ? "Right" : "Left";
    return { ...event, code: route.to + side, key: route.to, location: side === "Right" ? 2 : 1,
      metaKey: pressed && route.to === "Meta", ctrlKey: pressed && route.to === "Control" };
  }

  function releaseConverted(event, suppressPhysicalRelease) {
    if (!converted.size) return;
    let route;
    for (const [code, value] of converted) {
      route = value.route;
      send("keyup", adapt(value.event, route.to));
      if (suppressPhysicalRelease) suppressedReleases.add(code);
    }
    converted.clear();
    send("keyup", destination(route, false, event));
  }

  function clear() {
    modifier = null;
    forwarded = false;
    used = false;
    converted.clear();
    suppressedReleases.clear();
  }

  function handle(event, route) {
    if (!route) return false;
    const { code, type } = event;
    const down = type === "keydown";
    const plain = of(event);

    if (!down && suppressedReleases.delete(code)) return true;
    if (down && !event.repeat) suppressedReleases.delete(code);

    if (down && !modifier && (code === route.from + "Left" || code === route.from + "Right") &&
      !event.altKey && !(route.from === "Control" ? event.metaKey : event.ctrlKey)) {
      modifier = plain;
      return true;
    }
    if (!modifier) return false;

    if (code === modifier.code) {
      if (down) return !forwarded;
      releaseConverted(plain, true);
      if (!forwarded && !used) {
        send("keydown", modifier);
        send("keyup", plain);
      }
      const swallow = !forwarded;
      modifier = null;
      forwarded = false;
      used = false;
      return swallow;
    }

    const active = converted.get(code);
    if (active) {
      if (down) return true;
      send("keyup", adapt(plain, route.to));
      converted.delete(code);
      if (!converted.size) send("keyup", destination(route, false, plain));
      return true;
    }

    if (!down || forwarded) return false;
    if (code === "ShiftLeft" || code === "ShiftRight") return false;
    const destinationIsHeld = route.to === "Meta" ? event.metaKey : event.ctrlKey;
    if (!event.altKey && !destinationIsHeld && OFFICE_KEYS.has(code) && !(event.shiftKey && code === "KeyV")) {
      if (!converted.size) send("keydown", destination(route, true, plain));
      converted.set(code, { route, event: plain });
      used = true;
      send("keydown", adapt(plain, route.to));
      return true;
    }

    if (!MODIFIERS.has(code) || !event.repeat) {
      releaseConverted(plain, true);
      send("keydown", modifier);
      forwarded = true;
    }
    return false;
  }

  return { handle, clear };
}
