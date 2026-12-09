import assert from "node:assert/strict";
import test from "node:test";
import { escapeInput, shortcutInput, shortcutRoute } from "../static/player-shortcuts.js";

const escape = (type, timeStamp, repeat = false) => ({ type, key: "Escape", timeStamp, repeat });
const stream = { focused: true };
const browser = { focused: true, browserOwnsEscape: true };
const outside = { focused: false };

test("short Escape is forwarded once on release, and long Escape only exits local control", (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const events = [];
  const keys = escapeInput({ tap: () => events.push("remote"), hold: () => events.push("local") });
  assert.equal(keys.handle(escape("keydown", 0), stream), true);
  assert.deepEqual(events, []);
  assert.equal(keys.handle(escape("keyup", 180), stream), true);
  assert.deepEqual(events, ["remote"]);

  assert.equal(keys.handle(escape("keydown", 500), stream), true);
  assert.equal(keys.handle(escape("keydown", 800, true), stream), true);
  context.mock.timers.tick(700);
  assert.deepEqual(events, ["remote", "local"]);
  assert.equal(keys.handle(escape("keyup", 1300), outside), true);
  assert.deepEqual(events, ["remote", "local"]);
});

test("cancelling a captured Escape consumes its release and leaves keys outside the stream alone", (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const events = [];
  const keys = escapeInput({ tap: () => events.push("remote"), hold: () => events.push("local") });
  assert.equal(keys.handle(escape("keydown", 0), stream), true);
  keys.cancel();
  context.mock.timers.tick(900);
  assert.equal(keys.handle(escape("keyup", 900), outside), true);
  assert.deepEqual(events, []);
  assert.equal(keys.handle(escape("keydown", 1000), outside), false);
  assert.equal(keys.handle(escape("keyup", 1100), outside), false);

  keys.handle(escape("keydown", 1200), stream);
  assert.equal(keys.handle(escape("keyup", 2000), stream), true);
  assert.deepEqual(events, ["local"]);
});

test("Escape repeats after a native pointer unlock never become a remote Escape", (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const events = [];
  const keys = escapeInput({ tap: () => events.push("remote"), hold: () => events.push("local") });
  assert.equal(keys.handle(escape("keyup", 100), stream), true);
  assert.equal(keys.handle(escape("keydown", 400, true), stream), true);
  assert.equal(keys.handle(escape("keyup", 600), stream), true);
  assert.equal(keys.handle(escape("keydown", 800), browser), "browser");
  assert.equal(keys.handle(escape("keydown", 850, true), browser), "browser");
  assert.equal(keys.handle(escape("keyup", 900), stream), true);
  assert.deepEqual(events, []);
  assert.equal(keys.handle(escape("keydown", 950), browser), "browser");
  assert.equal(keys.handle(escape("keyup", 970), browser), "browser");
  assert.equal(keys.handle(escape("keydown", 1100), stream), true);
  assert.equal(keys.handle(escape("keyup", 1200), stream), true);
  assert.deepEqual(events, ["remote"]);
});

test("F8 sends a single remote Escape only while the browser controls Escape", () => {
  const events = [];
  const keys = escapeInput({ tap: () => events.push("remote"), hold: () => events.push("local") });
  const f8 = (type, options = {}) => ({ type, key: "F8", ...options });
  assert.equal(keys.handle(f8("keydown"), stream), false);
  assert.equal(keys.handle(f8("keyup"), stream), false);
  assert.equal(keys.handle(f8("keydown", { shiftKey: true }), browser), false);
  assert.equal(keys.handle(f8("keydown"), browser), true);
  assert.equal(keys.handle(f8("keydown", { repeat: true }), browser), true);
  assert.equal(keys.handle(f8("keyup"), outside), true);
  assert.deepEqual(events, ["remote"]);
});

function recorder(client, host) {
  const events = [];
  const input = shortcutInput((type, event) => events.push([type, event.code, Boolean(event.ctrlKey), Boolean(event.metaKey)]));
  const route = shortcutRoute(client, host);
  return {
    events, input,
    key(type, code, state = {}) { return input.handle({ type, code, ...state }, route); }
  };
}

test("Mac Command+C maps to Windows or Linux Control+C without a Windows-key press", () => {
  for (const host of ["windows", "linux"]) {
    const { key, events } = recorder("macos", host);
    assert.equal(key("keydown", "MetaLeft", { metaKey: true }), true);
    assert.equal(key("keydown", "KeyC", { metaKey: true }), true);
    // macOS can release Command before the browser delivers keyup for C.
    assert.equal(key("keyup", "MetaLeft"), true);
    assert.equal(key("keyup", "KeyC"), true);
    assert.deepEqual(events, [
      ["keydown", "ControlLeft", true, false],
      ["keydown", "KeyC", true, false],
      ["keyup", "KeyC", true, false],
      ["keyup", "ControlLeft", false, false],
    ]);
  }
});

test("Windows and Linux Control+C map to Command+C on macOS", () => {
  for (const client of ["windows", "linux"]) {
    const { key, events } = recorder(client, "macos");
    key("keydown", "ControlRight", { ctrlKey: true });
    key("keydown", "KeyC", { ctrlKey: true });
    key("keyup", "KeyC", { ctrlKey: true });
    key("keyup", "ControlRight");
    assert.deepEqual(events, [
      ["keydown", "MetaRight", false, true],
      ["keydown", "KeyC", false, true],
      ["keyup", "KeyC", false, true],
      ["keyup", "MetaRight", false, false],
    ]);
  }
});

test("non-office chords, physical modifiers and same-OS input keep their original key", () => {
  const { key, events, input } = recorder("macos", "windows");
  assert.equal(key("keydown", "MetaLeft", { metaKey: true }), true);
  assert.equal(key("keydown", "Tab", { metaKey: true }), false);
  assert.equal(key("keyup", "MetaLeft"), false);
  assert.deepEqual(events, [["keydown", "MetaLeft", false, true]]);
  assert.equal(key("keydown", "MetaLeft", { metaKey: true }), true);
  input.clear();
  assert.equal(key("keyup", "MetaLeft"), false);
  assert.equal(shortcutRoute("windows", "linux"), null);
  assert.equal(shortcutRoute("macos", "macos"), null);
  assert.equal(shortcutRoute("macos", "unknown"), null);
});
