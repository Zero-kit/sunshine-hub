import assert from "node:assert/strict";
import test from "node:test";
import { networkReadout, receiveVideo } from "../static/player-network.js";

function media(channel, bytes) {
  const packet = new Uint8Array(6 + bytes);
  packet[0] = channel;
  return new MessageEvent("message", { data: packet.buffer });
}

test("counts only received video payload over the elapsed interval", () => {
  const socket = new EventTarget();
  socket.readyState = 1;
  let now = 0;
  const video = receiveVideo(socket, () => now);
  socket.dispatchEvent(media(1, 90_000));
  socket.dispatchEvent(media(1, 60_000));
  socket.dispatchEvent(media(2, 100_000));
  socket.dispatchEvent(media(1, 0));
  socket.dispatchEvent(new MessageEvent("message", { data: '{"Stats":{"Pong":1}}' }));
  assert.equal(video.sample(), null);
  now = 1200;
  assert.deepEqual(video.sample(), { mbps: 1, fps: 2 / 1.2 });
  now = 2200;
  assert.deepEqual(video.sample(), { mbps: 0, fps: 0 });
  video.stop();
  socket.dispatchEvent(media(1, 1_000_000));
  now = 3200;
  assert.deepEqual(video.sample(), { mbps: 0, fps: 0 });
  socket.readyState = 3;
  now = 4200;
  assert.equal(video.sample(), null);
});

test("keeps receive measurements separate from requested frame rate and the two RTTs", () => {
  const readout = networkReadout({
    codec: "h264",
    resolution: "Width: 1920, Height: 1080, Fps: 60",
    relayToClientRttMs: 11.7,
    hostToRelayRttMs: 7,
    hostToRelayRttVarianceMs: 2,
  }, "WebSocket", { mbps: 8.42, fps: 38 });
  assert.deepEqual(readout, {
    metrics: [
      ["视频接收码率", "8.42 Mbps"],
      ["视频接收帧率", "38 帧/秒"],
      ["浏览器 ↔ 网关", "12 ms"],
      ["网关 ↔ Sunshine", "7 ms"],
    ],
    detail: "WebSocket · H264 · 1920 × 1080 · 目标 60 帧/秒",
    variation: "2 ms",
  });
});

test("omits metrics the transport did not report", () => {
  assert.deepEqual(networkReadout({
    resolution: "Width: 0, Height: 0",
    relayToClientRttMs: NaN,
    currentFps: 30,
  }, "WebRTC", null), {
    metrics: [["浏览器视频帧率", "30 帧/秒"]],
    detail: "WebRTC",
    variation: null,
  });
});
