import assert from "node:assert/strict";
import test from "node:test";
import { shortcutInput, shortcutRoute } from "../static/player-shortcuts.js";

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
