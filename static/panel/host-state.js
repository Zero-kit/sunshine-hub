const streamCleanup = {
  waiting: { label: "等待重连", message: "网页串流已断开。Hub 会短暂等待重连，再检查能否结束会话。" },
  ending: { label: "检查会话", message: "Hub 正在确认 Sunshine 会话是否可以结束。" },
  retrying: { label: "等待确认", message: "Hub 将重试读取 Sunshine 的串流状态。" },
  requested: { label: "正在结束", message: "Sunshine 已接受结束请求，正在等待状态更新。" },
  retained: { label: "会话仍占用", message: "网页串流已断开，Sunshine 仍保留会话。确认没有其他客户端使用后，可以手动结束。" },
  failed: { label: "自动结束失败", message: "Hub 未能自动结束会话。确认没有其他客户端使用后，可以手动结束。" },
};

const retainedMessages = {
  activity_unconfirmed: "Sunshine 日志暂未确认所有串流均已断开，会话已保留。",
  clients_active: "Sunshine 仍有串流客户端连接中，会话已保留。",
  clients_unconfirmed: "Hub 暂未确认 Sunshine 启用了哪些配对客户端，会话已保留。",
  client_unverified: "Hub 未能在启用的配对客户端中确认网页串流网关，已保留会话。",
  session_unconfirmed: "Hub 暂未确认当前会话是否属于刚关闭的网页，会话已保留。",
  still_busy: "Sunshine 已收到结束请求，但仍报告会话占用。",
};

export function streamCleanupMessage(host) {
  if (host.stream_cleanup === "retained") {
    const reason = retainedMessages[host.stream_cleanup_reason];
    if (reason) return reason;
  }
  return streamCleanup[host.stream_cleanup]?.message;
}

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
