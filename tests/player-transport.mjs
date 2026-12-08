import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

test("the player correlates only its same-origin streaming transports", () => {
  const source = readFileSync(new URL("../static/player-transport.js", import.meta.url), "utf8");
  const page = "a".repeat(32);
  const requests = [];
  const window = {
    WebSocket: class WebSocket {
      constructor(url) { this.url = url; }
    },
    fetch(url, options) { requests.push([String(url), options]); },
  };
  runInNewContext(source, {
    document: { body: { dataset: { streamPage: page } } },
    location: new URL("https://hub.local/watch/stream.html"),
    URL,
    window,
  });

  const socket = new window.WebSocket("wss://hub.local/watch/api/host/stream/web_socket");
  assert.equal(new URL(socket.url).searchParams.get("hubPage"), page);
  const other = "wss://another.local/watch/api/host/stream/web_socket";
  assert.equal(new window.WebSocket(other).url, other);

  const offer = "https://hub.local/watch/api/host/stream/webrtc";
  const options = { method: "POST", body: "fixture-sdp" };
  window.fetch(offer, options);
  assert.deepEqual(requests.pop(), [offer + "?hubPage=" + page, options]);
  const probe = { method: "OPTIONS" };
  window.fetch(offer, probe);
  assert.deepEqual(requests.pop(), [offer, probe]);
});
