// Moonlight Web Stream v3.0.2 sends one video frame per binary message, with
// a channel byte, keyframe flag, and four-byte timestamp before the frame.
const VIDEO_CHANNEL = 1;
const VIDEO_HEADER = 6;
const STATS_STALE_MS = 3000;

export function receiveVideo(socket, now = () => performance.now()) {
  let bytes = 0;
  let frames = 0;
  let lastSample = now();

  function count({ data }) {
    if (!(data instanceof ArrayBuffer) || data.byteLength <= VIDEO_HEADER) return;
    if (new DataView(data).getUint8(0) !== VIDEO_CHANNEL) return;
    bytes += data.byteLength - VIDEO_HEADER;
    frames += 1;
  }

  socket.addEventListener("message", count);
  return {
    sample() {
      const time = now();
      const seconds = (time - lastSample) / 1000;
      if (seconds < 0.5 || socket.readyState !== 1) return null;
      const received = { mbps: bytes * 8 / seconds / 1_000_000, fps: frames / seconds };
      bytes = frames = 0;
      lastSample = time;
      return received;
    },
    stop() {
      socket.removeEventListener("message", count);
    },
  };
}

export function networkSampler({ getStream, paint, now = () => performance.now() }) {
  let current;

  function stop() {
    current?.meter?.stop();
    current = undefined;
  }

  function matches(source, stream) {
    const transport = stream?.transport;
    return stream === source.stream && transport === source.transport &&
      transport.ws === source.socket && transport.peer === source.peer &&
      (!source.socket || source.socket.readyState === 1) &&
      (!source.peer || source.peer.connectionState === "connected");
  }

  async function update() {
    const stream = getStream();
    const transport = stream?.transport;
    if (!current || !matches(current, stream)) {
      stop();
      paint(null);
      const socket = transport?.ws;
      const peer = transport?.peer;
      const connected = socket ? socket.readyState === 1 : peer?.connectionState === "connected";
      if (!connected || typeof transport.getStats !== "function") return;
      current = {
        stream, transport, socket, peer,
        meter: socket?.binaryType === "arraybuffer" ? receiveVideo(socket, now) : null,
        protocol: socket ? "WebSocket" : "WebRTC",
        pending: null,
      };
    }
    const source = current;
    const time = now();
    if (source.pending !== null) {
      if (time - source.pending >= STATS_STALE_MS) paint(null);
      return;
    }
    source.pending = time;
    try {
      // The viewer's shared stats cache can retain fields from a previous transport.
      const stats = await source.transport.getStats();
      if (source === current && matches(source, getStream())) {
        paint(networkReadout(stats ?? {}, source.protocol, source.meter?.sample()));
      }
    } catch {
      if (source === current) paint(null);
    } finally {
      source.pending = null;
    }
  }

  return { update, stop };
}

function measured(value) {
  return Number.isFinite(value) && value >= 0;
}

function ms(value) {
  if (!measured(value)) return null;
  return (value > 0 && value < 1 ? "<1" : Math.round(value)) + " ms";
}

const codecNames = new Map([
  ["H264", "H.264"],
  ["H264HIGH8444", "H.264 4:4:4"],
  ["H265", "H.265"],
  ["H265MAIN10", "H.265 Main 10"],
  ["H265REXT8444", "H.265 4:4:4"],
  ["H265REXT10444", "H.265 Main 10 4:4:4"],
  ["AV1MAIN8", "AV1"],
  ["AV1MAIN10", "AV1 Main 10"],
]);

export function networkReadout(stats, protocol, received) {
  const resolution = String(stats.resolution || "").match(/Width: (\d+), Height: (\d+)(?:, Fps: (\d+))?/);
  const targetFps = Number(resolution?.[3]);
  const bitrate = received?.mbps;
  const metrics = [
    ["视频接收码率", measured(bitrate) ? bitrate.toFixed(bitrate >= 10 ? 1 : 2) + " Mbps" : null],
    ["视频接收帧率", measured(received?.fps) ? Math.round(received.fps) + " 帧/秒" : null],
    ["浏览器 ↔ 网关", ms(stats.relayToClientRttMs)],
    ["网关 ↔ Sunshine", ms(stats.hostToRelayRttMs)],
  ].filter(([, value]) => value !== null);
  if (!received && measured(stats.currentFps)) metrics.unshift(["浏览器视频帧率", Math.round(stats.currentFps) + " 帧/秒"]);

  const variation = ms(stats.hostToRelayRttVarianceMs);
  const codec = typeof stats.codec === "string" ? stats.codec.toUpperCase() : "";
  const detail = [
    protocol,
    codecNames.get(codec) ?? codec,
    Number(resolution?.[1]) > 0 && Number(resolution?.[2]) > 0 ? resolution[1] + " × " + resolution[2] : "",
    targetFps > 0 ? "目标 " + targetFps + " 帧/秒" : "",
  ].filter(Boolean).join(" · ");

  return { metrics, detail, variation };
}
