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

test("uses decoded dimensions and falls back for a transferred canvas placeholder", () => {
  const rect = () => new DOMRect(0, 0, 1600, 1000);
  assert.equal(videoAspect({ videoWidth: 1920, videoHeight: 1080, width: 300, height: 150 }, rect), 16 / 9);
  assert.equal(videoAspect({ width: 2560, height: 1080 }, rect), 2560 / 1080);
  assert.equal(videoAspect({ width: 300, height: 150 }, rect), 1.6);
});
