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
  assert.deepEqual(fittedVideoRect(wide, aspect, true), new DOMRect(0, -61.875, 1500, 843.75));
  assert.deepEqual(fittedVideoRect(narrow, aspect, false), new DOMRect(0, 297.5, 720, 405));
  const filled = fittedVideoRect(narrow, aspect, true);
  assert.equal(filled.height, 1000);
  assert.equal(filled.width / filled.height, aspect);
  assert.equal(filled.x + filled.width / 2, 360);
});

test("covering a viewport matching the decoded frame requires no crop", () => {
  const viewport = new DOMRect(0, 0, 1600, 900);
  const aspect = videoAspect({ videoWidth: 1920, videoHeight: 1080 }, () => viewport);
  assert.deepEqual(fittedVideoRect(viewport, aspect, true), viewport);
});

test("covers the viewport with a 16:10 capture inside a 16:9 frame", () => {
  const viewport = new DOMRect(0, 0, 1600, 900);
  const frame = fittedVideoRect(viewport, 16 / 9, true, 16 / 10);
  assert.ok(Math.abs(frame.width - 16000 / 9) < 1e-9);
  assert.equal(frame.height, 1000);
  assert.equal(frame.y, -50);
  // The left desktop edge is 5% into the encoded frame.
  assert.ok(Math.abs(frame.x + frame.width * 0.05) < 1e-9);
});

test("fits a padded desktop correctly in a viewport wider than the encoded frame", () => {
  const viewport = new DOMRect(0, 0, 3582, 1896);
  const aspect = 16 / 9;
  const captureAspect = 16 / 10;
  const frame = fittedVideoRect(viewport, aspect, true, captureAspect);
  assert.ok(Math.abs(frame.width * 0.9 - viewport.width) < 1e-9);
  assert.ok(Math.abs(frame.height - viewport.width / captureAspect) < 1e-9);
  const complete = fittedVideoRect(viewport, aspect, false, captureAspect);
  assert.equal(complete.height, viewport.height);
  assert.ok(Math.abs(complete.width * 0.9 - viewport.height * captureAspect) < 1e-9);
});

test("uses the entire viewport to show a complete desktop matching its aspect ratio", () => {
  const viewport = new DOMRect(0, 0, 1600, 1000);
  const frame = fittedVideoRect(viewport, 16 / 9, false, 16 / 10);
  assert.equal(frame.height, viewport.height);
  assert.ok(Math.abs(frame.x + frame.width * 0.05) < 1e-9);
  assert.ok(Math.abs(frame.width * 0.9 - viewport.width) < 1e-9);
});

test("covers resized viewports with a wider desktop padded above and below", () => {
  const aspect = 16 / 9;
  const captureAspect = 3440 / 1440;
  for (const viewport of [new DOMRect(0, 0, 1600, 900), new DOMRect(0, 0, 2160, 800)]) {
    const frame = fittedVideoRect(viewport, aspect, true, captureAspect);
    const captureHeight = frame.width / captureAspect;
    assert.ok(frame.width >= viewport.width && captureHeight >= viewport.height - 1e-9);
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
