export const streamCleanup = {
  waiting: { label: "等待重连", message: "网页串流已断开。Hub 会短暂等待重连，再检查能否结束会话。" },
  ending: { label: "检查会话", message: "Hub 正在确认 Sunshine 会话是否可以结束。" },
  requested: { label: "正在结束", message: "Sunshine 已接受结束请求，正在等待状态更新。" },
  retained: { label: "会话仍占用", message: "网页串流已断开，Sunshine 仍保留会话。确认没有其他客户端使用后，可以手动结束。" },
  failed: { label: "自动结束失败", message: "Hub 未能自动结束会话。确认没有其他客户端使用后，可以手动结束。" },
};

export function status(host) {
  if (host.restart_status === "waiting") return ["正在重连", "unknown"];
  if (!host.online) return ["离线", "offline"];
  if (host.restart_status === "unavailable") return ["重连未确认", "unknown"];
  const cleanup = streamCleanup[host.stream_cleanup];
  if (cleanup) return [cleanup.label, "busy"];
  if (host.state === "busy") return ["会话占用", "busy"];
  if (host.state === "free") return ["空闲", "free"];
  return ["状态未知", "unknown"];
}

export function paintHostState(badge, host) {
  const [label, state] = status(host);
  const text = badge.querySelector("span");
  if (text.textContent !== label) text.textContent = label;
  badge.querySelector(".dot").className = "dot " + state;
}
