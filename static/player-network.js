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

export function networkSampler({ getStream, getVideo = () => null, paint, now = () => performance.now() }) {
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
        previousVideoStats: null,
        playback: null,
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
      const stats = await source.transport.getStats() ?? {};
      if (source === current && matches(source, getStream())) {
        const video = source.peer ? webRtcVideoStats(source.previousVideoStats, stats) : {};
        source.previousVideoStats = stats;
        const playback = samplePlayback(source, getVideo());
        paint(networkReadout({ ...stats, ...video, ...playback }, source.protocol, source.meter?.sample()));
      }
    } catch {
      if (source === current) paint(null);
    } finally {
      source.pending = null;
    }
  }

  return { update, stop };
}

function samplePlayback(source, element) {
  const previous = source.playback;
  const quality = element?.getVideoPlaybackQuality?.();
  source.playback = quality ? { element, quality } : null;
  if (!quality || previous?.element !== element) return {};

  const elapsed = quality.creationTime - previous.quality.creationTime;
  const total = quality.totalVideoFrames - previous.quality.totalVideoFrames;
  const dropped = quality.droppedVideoFrames - previous.quality.droppedVideoFrames;
  if (!(elapsed > 0 && elapsed <= STATS_STALE_MS) || !(dropped >= 0 && total >= dropped)) return {};
  return { displayFps: (total - dropped) * 1000 / elapsed, playbackDroppedFps: dropped * 1000 / elapsed };
}

function webRtcVideoStats(previous, current) {
  if (!previous || !current.videoSampleId || previous.videoSampleId !== current.videoSampleId) return {};
  const elapsed = current.videoSampleTimestamp - previous.videoSampleTimestamp;
  if (!(elapsed > 0 && elapsed <= STATS_STALE_MS)) return {};

  function change(key) {
    const delta = current[key] - previous[key];
    return measured(delta) ? delta : undefined;
  }
  const framesDecoded = change("framesDecoded");
  const bufferedFrames = change("jitterBufferEmittedCount");
  const packetsLost = change("packetsLost");
  const packets = change("packetsReceived") + packetsLost;
  return {
    videoMbps: change("videoBytesReceived") * 8 / elapsed / 1000,
    receiveFps: change("framesReceived") * 1000 / elapsed,
    droppedFps: change("framesDropped") * 1000 / elapsed,
    decodeFps: measured(current.currentFps) ? current.currentFps : framesDecoded * 1000 / elapsed,
    decodeMs: framesDecoded > 0 ? change("totalDecodeTime") * 1000 / framesDecoded : undefined,
    bufferMs: bufferedFrames > 0 ? change("jitterBufferDelay") * 1000 / bufferedFrames : undefined,
    lossPercent: packets > 0 ? 100 * packetsLost / packets : undefined,
  };
}

function measured(value) {
  return Number.isFinite(value) && value >= 0;
}

function fps(value) {
  return measured(value) ? Math.round(value) + " 帧/秒" : null;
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
  const bitrate = received?.mbps ?? stats.videoMbps;
  const metrics = [
    ["网关接收帧率", fps(stats.relayVideoFps)],
    ["视频接收码率", measured(bitrate) ? bitrate.toFixed(bitrate >= 10 ? 1 : 2) + " Mbps" : null],
    ["视频接收帧率", fps(received?.fps ?? stats.receiveFps)],
    ["浏览器解码帧率", fps(stats.decodeFps ?? stats.currentFps)],
    ["浏览器播放帧率", fps(stats.displayFps)],
    ["浏览器 ↔ 网关", ms(stats.relayToClientRttMs)],
    ["网关 ↔ Sunshine", ms(stats.hostToRelayRttMs)],
    ["链路排队估算", ms(stats.wsQueueDelayMs)],
    ["本次网关跳帧", measured(stats.wsSkippedFrames) ? stats.wsSkippedFrames + " 帧" : null],
    ["视频丢包率", measured(stats.lossPercent) ? stats.lossPercent.toFixed(1) + "%" : null],
    ["浏览器丢帧", fps(stats.playbackDroppedFps ?? stats.droppedFps)],
    ["视频缓冲等待", ms(stats.bufferMs)],
    ["平均解码耗时", ms(stats.decodeMs)],
  ].filter(([, value]) => value !== null);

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
