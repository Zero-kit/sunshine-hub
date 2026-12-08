import assert from "node:assert/strict";
import test from "node:test";
import { chooseWebSocketOptions } from "../vendor/moonlight-web-stream/web/stream/transport/web_socket_options.ts";

function probe(supported) {
  const attempts = [];
  return {
    attempts,
    read: async (codec, hdr) => {
      attempts.push([codec, hdr]);
      return {
        hostId: 5, appId: 8, width: 1920, height: 1080, fps: 60, bitrate: 12000, hdr,
        supportedCodecs: supported[codec] ?? {}, preferredCodecs: supported[codec] ?? {},
      };
    },
  };
}

test("keeps HEVC and HDR when the browser supports them over WebSocket", async () => {
  const decoder = probe({ h265: { h265Main10: true } });
  const selected = await chooseWebSocketOptions("h265", true, true, decoder.read);
  assert.equal(selected.fallback, false);
  assert.equal(selected.options.hdr, true);
  assert.equal(selected.options.supportedCodecs.h265Main10, true);
  assert.deepEqual(decoder.attempts, [["h265", true]]);
});

test("uses H.264 SDR once when the chosen WebSocket codec has no decoder", async () => {
  const decoder = probe({ h264: { h264: true } });
  const selected = await chooseWebSocketOptions("h265", true, true, decoder.read);
  assert.equal(selected.fallback, true);
  assert.equal(selected.options.hdr, false);
  assert.equal(selected.options.supportedCodecs.h264, true);
  assert.equal(selected.options.width, 1920);
  assert.equal(selected.options.bitrate, 12000);
  assert.deepEqual(decoder.attempts, [["h265", true], ["h264", false]]);
});

test("excludes AV1 from WebSocket without changing the probed codecs", async () => {
  const codecs = { av1Main8: true, h264: true };
  const decoder = probe({ auto: codecs });
  const selected = await chooseWebSocketOptions("auto", false, true, decoder.read);
  assert.equal(selected.fallback, false);
  assert.equal(selected.options.supportedCodecs.av1Main8, false);
  assert.equal(codecs.av1Main8, true);
});

test("does not retry an unavailable H.264 decoder or use a disallowed codec", async () => {
  const decoder = probe({});
  assert.equal(await chooseWebSocketOptions("h264", false, true, decoder.read), null);
  assert.equal(await chooseWebSocketOptions("h265", false, false, decoder.read), null);
  assert.deepEqual(decoder.attempts, [["h264", false], ["h265", false]]);
});

test("reports an unsupported browser when the compatible decoder is also unavailable", async () => {
  const decoder = probe({ av1: { av1Main8: true } });
  assert.equal(await chooseWebSocketOptions("av1", false, true, decoder.read), null);
  assert.deepEqual(decoder.attempts, [["av1", false], ["h264", false]]);
});
