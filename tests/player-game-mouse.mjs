import assert from "node:assert/strict";
import test from "node:test";
import { desktopPointer, gameMouse } from "../static/player-game-mouse.js";

function player(request, initialMode = "follow", native) {
  const document = new EventTarget();
  document.pointerLockElement = null;
  const surface = { requestPointerLock: request };
  const states = [];
  const modes = [];
  const movements = [];
  let mode = initialMode;
  let time = 0;
  function changeLock(target) {
    document.pointerLockElement = target;
    document.dispatchEvent(new Event("pointerlockchange"));
  }
  document.exitPointerLock = () => changeLock(null);
  const mouse = gameMouse({
    document, surface,
    getMode: () => mode,
    setMode: (next) => { mode = next; modes.push(next); },
    send: (x, y) => movements.push([x, y]),
    announce: (state) => states.push(state),
    native,
    now: () => time,
  });
  return { mouse, document, surface, changeLock, states, modes, movements,
    advance: (milliseconds) => { time += milliseconds; } };
}

test("game mouse sends one unscaled delta only while its own pointer lock is confirmed", async () => {
  const calls = [];
  const { mouse, document, surface, changeLock, modes, states, movements, advance } = player(async (options) => {
    calls.push(options);
  }, "pointAndDrag");
  const event = { movementX: 12, movementY: -4, clientX: 620, clientY: 400 };
  assert.equal(mouse.move(event), false);
  await mouse.enable();
  assert.deepEqual(calls, [{ unadjustedMovement: true }]);
  assert.equal(mouse.move(event), true);
  assert.deepEqual(movements, []);
  assert.deepEqual(modes, []);
  changeLock(surface);
  advance(100);
  assert.equal(mouse.move(event), true);
  assert.equal(mouse.move({ movementX: NaN, movementY: 120 }), true);
  assert.equal(mouse.move({ movementX: 0, movementY: 0 }), true);
  assert.deepEqual(movements, [[12, -4]]);
  document.pointerLockElement = null;
  assert.equal(mouse.move(event), true);
  assert.deepEqual(movements, [[12, -4]]);
  changeLock(null);
  assert.equal(mouse.waiting(), true);
  assert.equal(mouse.move(event), true);
  assert.equal(mouse.exit(), true);
  assert.equal(mouse.move(event), false);
  assert.deepEqual(modes, ["relative", "pointAndDrag"]);
  assert.deepEqual(states, ["pending", "locked", "paused", "desktop"]);
});

test("native capture forwards the first real delta, ignores browser motion, and releases for desktop", async () => {
  let move;
  let release;
  let requests = 0;
  const native = {
    available: () => true,
    capture: async () => { requests++; return true; },
    listen(movement, released) { move = movement; release = released; },
    release: () => release(),
  };
  const { mouse, movements, modes, states } = player(undefined, "follow", native);
  assert.equal(mouse.arm(), true);
  await mouse.enable();
  assert.equal(mouse.nativeCaptured(), true);
  assert.equal(mouse.waiting(), false);
  assert.equal(mouse.move({ movementX: 1000, movementY: 33 }), true);
  move(8, -3);
  assert.deepEqual(movements, [[8, -3]]);
  assert.equal(mouse.exit({ resume: true }), true);
  assert.equal(mouse.nativeCaptured(), false);
  assert.deepEqual(modes, ["relative", "follow"]);
  assert.equal(mouse.canResume(), true);
  assert.equal(mouse.move({ movementX: 10, movementY: 2 }), false);
  await mouse.enable();
  move(-2, 7);
  assert.deepEqual(movements, [[8, -3], [-2, 7]]);
  assert.equal(requests, 2);
  assert.deepEqual(states, ["armed", "pending", "locked", "desktop", "pending", "locked"]);
});

test("a native capture that completes after pausing is immediately released", async () => {
  let complete;
  let release;
  const native = {
    available: () => true,
    capture: () => new Promise((resolve) => { complete = resolve; }),
    listen(_, released) { release = released; },
    release: () => release(),
  };
  const { mouse, modes, states } = player(undefined, "follow", native);
  const pending = mouse.enable();
  mouse.pause();
  complete(true);
  await pending;
  assert.equal(mouse.nativeCaptured(), false);
  assert.deepEqual(modes, []);
  assert.deepEqual(states, ["pending", "paused"]);
});

test("unsupported raw input falls back to normal pointer lock once", async () => {
  const calls = [];
  const { mouse, surface, changeLock, modes, states } = player(async (...args) => {
    calls.push(args);
    if (args.length) throw new DOMException("Raw input unavailable", "NotSupportedError");
  });
  await mouse.enable();
  assert.deepEqual(calls, [[{ unadjustedMovement: true }], []]);
  changeLock(surface);
  assert.equal(mouse.exit(), true);
  assert.equal(mouse.exit(), false);
  assert.deepEqual(modes, ["relative", "follow"]);
  assert.deepEqual(states, ["pending", "locked", "desktop"]);
});

test("remembered game mode waits for a gesture before requesting capture", async () => {
  const calls = [];
  const { mouse, surface, changeLock, states, movements } = player(() => { calls.push("lock"); });
  mouse.arm();
  mouse.arm();
  assert.equal(mouse.armedForCapture(), true);
  assert.equal(mouse.waiting(), true);
  assert.equal(mouse.move({ movementX: 80, movementY: 50 }), true);
  assert.deepEqual(movements, []);
  assert.deepEqual(calls, []);
  await mouse.enable();
  assert.equal(mouse.armedForCapture(), false);
  changeLock(surface);
  assert.deepEqual(calls, ["lock"]);
  assert.deepEqual(states, ["armed", "pending", "locked"]);
  assert.equal(mouse.waiting(), false);
});

test("a rejected lock blocks mouse input until a retry or explicit desktop switch", async () => {
  const cases = [
    player(async () => { throw new DOMException("Denied", "NotAllowedError"); }),
    player(() => undefined),
  ];
  for (const setup of cases) {
    await setup.mouse.enable();
    setup.document.dispatchEvent(new Event("pointerlockerror"));
    assert.deepEqual(setup.modes, []);
    assert.deepEqual(setup.movements, []);
    assert.equal(setup.mouse.waiting(), true);
    assert.equal(setup.mouse.move({ movementX: 5, movementY: 3 }), true);
    assert.equal(setup.states.at(-1), "error");
    assert.equal(setup.mouse.exit(), true);
    assert.equal(setup.mouse.move({ movementX: 5, movementY: 3 }), false);
  }

  const unsupported = player(undefined);
  await unsupported.mouse.enable();
  assert.deepEqual(unsupported.states, ["unsupported"]);
  assert.equal(unsupported.mouse.waiting(), false);
});

test("each pointer lock drops the recenter burst and preserves the first later movement", async () => {
  const { mouse, surface, changeLock, movements, advance } = player(async () => {});
  const zero = { movementX: 0, movementY: 0 };
  const recenter = { movementX: -740, movementY: 285 };
  const aim = { movementX: -13, movementY: 6 };
  for (let lock = 0; lock < 2; lock++) {
    await mouse.enable();
    changeLock(surface);
    mouse.move(zero);
    mouse.move(recenter);
    advance(40);
    mouse.move(recenter);
    advance(60);
    mouse.move({ ...recenter, timeStamp: lock * 100 + 40 });
    mouse.move(aim);
    assert.equal(mouse.pause(), true);
    assert.equal(mouse.waiting(), true);
    mouse.move(recenter);
  }
  assert.deepEqual(movements, [[-13, 6], [-13, 6]]);
});

test("browser window geometry changes defer capture and stationary desktop events are ignored", () => {
  const view = { screenX: 0, screenY: 0, innerWidth: 1280, innerHeight: 720 };
  let now = 100;
  const mouse = desktopPointer(view, () => now);
  assert.equal(mouse.stable(), true);
  assert.equal(mouse.moved({ screenX: 400, screenY: 350, clientX: 400 }), true);
  view.screenX = 20;
  assert.equal(mouse.stable(), false);
  assert.equal(mouse.moved({ screenX: 400, screenY: 350, clientX: 380 }), false);
  now += 160;
  view.innerHeight = 680;
  assert.equal(mouse.stable(), false);
  now += 180;
  assert.equal(mouse.stable(), true);
  assert.equal(mouse.moved({ screenX: 402, screenY: 350 }), true);
});

test("a cancelled request releases a late lock and keeps the desktop mode", async () => {
  const { mouse, surface, changeLock, states, movements } = player(() => undefined);
  await mouse.enable();
  assert.equal(mouse.exit(), true);
  changeLock(surface);
  assert.equal(mouse.waiting(), false);
  assert.deepEqual(states, ["pending", "desktop"]);
  assert.deepEqual(movements, []);
});

test("a local pause releases a late lock without sending movement or requesting another lock", async () => {
  const { mouse, surface, changeLock, movements, states } = player(() => undefined);
  await mouse.enable();
  assert.equal(mouse.pause(), true);
  changeLock(surface);
  assert.equal(mouse.move({ movementX: 10, movementY: 2 }), true);
  assert.deepEqual(movements, []);
  assert.deepEqual(states, ["pending", "paused"]);
  assert.equal(mouse.canResume(), false);
});

test("automatic desktop mode permits one relock after the player releases the mouse", async () => {
  let requests = 0;
  const { mouse, document, surface, changeLock, movements } = player(async () => {
    if (++requests === 2) throw new DOMException("Denied", "NotAllowedError");
  });
  document.exitPointerLock = () => { document.pointerLockElement = null; };
  await mouse.enable();
  changeLock(surface);
  mouse.exit({ resume: true });
  assert.equal(mouse.canResume(), false);
  changeLock(null);
  assert.equal(mouse.canResume(), true);
  assert.equal(mouse.move({ movementX: 10, movementY: 2 }), false);

  mouse.arm();
  await mouse.enable();
  assert.equal(requests, 2);
  assert.equal(mouse.canResume(), false);
  assert.equal(mouse.waiting(), true);
  assert.deepEqual(movements, []);
});

test("browser unlocks and explicit pauses do not permit automatic relock", async () => {
  const { mouse, surface, changeLock } = player(async () => {});
  await mouse.enable();
  changeLock(surface);
  changeLock(null);
  mouse.exit({ resume: true });
  assert.equal(mouse.canResume(), false);

  await mouse.enable();
  changeLock(surface);
  mouse.exit({ resume: true });
  assert.equal(mouse.canResume(), true);
  mouse.pause();
  assert.equal(mouse.canResume(), false);
});
