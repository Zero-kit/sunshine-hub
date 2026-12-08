import assert from "node:assert/strict";
import test from "node:test";
import { coverSize, fittedVideoRect, videoAspect } from "../static/player-frame.js";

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

test("fills the viewport with the capture, preserving the encoded input coordinates", () => {
  const viewport = new DOMRect(0, 0, 1600, 900);
  for (const capture of [{ width: 2560, height: 1600 }, { width: 3440, height: 1440 }]) {
    const aspect = 16 / 9;
    const [width, height] = coverSize(aspect, capture);
    const box = new DOMRect(
      viewport.width * (100 - width) / 200,
      viewport.height * (100 - height) / 200,
      viewport.width * width / 100,
      viewport.height * height / 100,
    );
    const frame = fittedVideoRect(box, aspect, true);
    assert.ok(frame.width > viewport.width && frame.height > viewport.height);
    assert.ok(frame.width * 100 / width >= viewport.width - 1e-10);
    assert.ok(frame.height * 100 / height >= viewport.height - 1e-10);
    assert.equal(frame.width / frame.height, aspect);
    assert.ok(Math.abs((800 - frame.x) / frame.width - 0.5) < 1e-10);
    assert.ok(Math.abs((450 - frame.y) / frame.height - 0.5) < 1e-10);
  }
});

test("uses decoded dimensions and falls back for a transferred canvas placeholder", () => {
  const rect = () => new DOMRect(0, 0, 1600, 1000);
  assert.equal(videoAspect({ videoWidth: 1920, videoHeight: 1080, width: 300, height: 150 }, rect), 16 / 9);
  assert.equal(videoAspect({ width: 2560, height: 1080 }, rect), 2560 / 1080);
  assert.equal(videoAspect({ width: 300, height: 150 }, rect), 1.6);
  assert.deepEqual(coverSize(16 / 9), [100, 100]);
});
