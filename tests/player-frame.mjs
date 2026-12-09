import assert from "node:assert/strict";
import test from "node:test";
import { fittedVideoRect, videoAspect } from "../static/player-frame.js";

globalThis.DOMRect = class {
  constructor(x, y, width, height) {
    Object.assign(this, { x, y, width, height });
  }
};

test("fits the frame to the changing viewport without changing its aspect ratio", () => {
  const wide = new DOMRect(0, 0, 1500, 720);
  const narrow = new DOMRect(0, 0, 720, 1000);
  const aspect = 16 / 9;
  assert.deepEqual(fittedVideoRect(wide, aspect), new DOMRect(110, 0, 1280, 720));
  assert.deepEqual(fittedVideoRect(narrow, aspect), new DOMRect(0, 297.5, 720, 405));
});

test("scales a 720p frame to the full 4K viewport", () => {
  const viewport = new DOMRect(0, 0, 3840, 2160);
  const aspect = videoAspect({ videoWidth: 1280, videoHeight: 720 }, () => viewport);
  assert.deepEqual(fittedVideoRect(viewport, aspect), viewport);
  assert.deepEqual(fittedVideoRect(viewport, aspect, 3840 / 2160), viewport);
});

test("fits a padded desktop correctly in a viewport wider than the encoded frame", () => {
  const viewport = new DOMRect(0, 0, 3582, 1896);
  const aspect = 16 / 9;
  const captureAspect = 16 / 10;
  const complete = fittedVideoRect(viewport, aspect, captureAspect);
  assert.equal(complete.y, 0);
  assert.equal(complete.height, viewport.height);
  assert.ok(Math.abs(complete.width * 0.9 - viewport.height * captureAspect) < 1e-9);
});

test("uses the entire viewport to show a complete desktop matching its aspect ratio", () => {
  const viewport = new DOMRect(0, 0, 1600, 1000);
  const frame = fittedVideoRect(viewport, 16 / 9, 16 / 10);
  assert.equal(frame.height, viewport.height);
  // The left desktop edge is 5% into the encoded frame.
  assert.ok(Math.abs(frame.x + frame.width * 0.05) < 1e-9);
  assert.ok(Math.abs(frame.width * 0.9 - viewport.width) < 1e-9);
});

test("fits a wider desktop padded above and below with at most one axis of margins", () => {
  const aspect = 16 / 9;
  const captureAspect = 3440 / 1440;
  for (const viewport of [new DOMRect(0, 0, 1600, 900), new DOMRect(0, 0, 2160, 800)]) {
    const frame = fittedVideoRect(viewport, aspect, captureAspect);
    const captureHeight = frame.width / captureAspect;
    assert.ok(frame.width <= viewport.width && captureHeight <= viewport.height + 1e-9);
    assert.ok(Math.abs(frame.width - viewport.width) < 1e-9 || Math.abs(captureHeight - viewport.height) < 1e-9);
    assert.ok(Math.abs(frame.width / frame.height - aspect) < 1e-9);
    assert.equal(frame.x + frame.width / 2, viewport.width / 2);
    assert.equal(frame.y + frame.height / 2, viewport.height / 2);
  }
});

test("uses decoded dimensions and falls back for a transferred canvas placeholder", () => {
  const rect = () => new DOMRect(0, 0, 1600, 1000);
  assert.equal(videoAspect({ videoWidth: 1920, videoHeight: 1080, width: 300, height: 150 }, rect), 16 / 9);
  assert.equal(videoAspect({ width: 2560, height: 1080 }, rect), 2560 / 1080);
  assert.equal(videoAspect({ width: 300, height: 150 }, rect), 1.6);
});
