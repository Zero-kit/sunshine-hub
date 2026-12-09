import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

test("the player correlates only its same-origin streaming transports", () => {
  const source = readFileSync(new URL("../static/player-transport.js", import.meta.url), "utf8");
  const page = "a".repeat(32);
  const requests = [];
  const document = new EventTarget();
  document.body = { dataset: { streamPage: page } };
  let confirmations = 0;
  document.addEventListener("hub-stream-confirmed", () => { confirmations += 1; });
  const window = {
    WebSocket: class WebSocket extends EventTarget {
      constructor(url) { super(); this.url = url; }
    },
    fetch(url, options) { requests.push([String(url), options]); },
  };
  runInNewContext(source, {
    document,
    Event,
    location: new URL("https://hub.local/watch/stream.html"),
    URL,
    window,
  });

  const socket = new window.WebSocket("wss://hub.local/watch/api/host/stream/web_socket");
  assert.equal(new URL(socket.url).searchParams.get("hubPage"), page);
  const other = "wss://another.local/watch/api/host/stream/web_socket";
  const unrelated = new window.WebSocket(other);
  assert.equal(unrelated.url, other);
  const response = JSON.stringify({ Response: { video_codec: 1 } });
  unrelated.dispatchEvent(new MessageEvent("message", { data: response }));
  socket.dispatchEvent(new MessageEvent("message", { data: '{"Stats":{}}' }));
  assert.equal(confirmations, 0);
  for (let i = 0; i < 2; i += 1) {
    socket.dispatchEvent(new MessageEvent("message", { data: response }));
  }
  assert.equal(confirmations, 1);
  assert.equal(document.body.dataset.streamConfirmed, "true");

  const offer = "https://hub.local/watch/api/host/stream/webrtc";
  const options = { method: "POST", body: "fixture-sdp" };
  window.fetch(offer, options);
  assert.deepEqual(requests.pop(), [offer + "?hubPage=" + page, options]);
  const probe = { method: "OPTIONS" };
  window.fetch(offer, probe);
  assert.deepEqual(requests.pop(), [offer, probe]);
});
