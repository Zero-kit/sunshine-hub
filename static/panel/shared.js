export const byId = (id) => document.getElementById(id);

export async function api(path, body, signal) {
  const options = { headers: { "X-Hub-Request": "1" }, signal };
  if (body !== undefined) {
    options.method = "POST";
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }
  const result = await fetch(path, options);
  if (result.status === 401) location.replace("/login");
  const data = await result.json();
  if (!result.ok) {
    const error = new Error(data.error || "请求失败");
    error.code = data.code;
    error.status = result.status;
    throw error;
  }
  return data;
}

export function pairWebStream(hostId) {
  return api("/api/hosts/" + encodeURIComponent(hostId) + "/web-stream/pair", {});
}

export function paintMessage(message, text, variant = "") {
  message.textContent = text;
  message.className = ["form-message", variant].filter(Boolean).join(" ");
}

export function updateMessage(form, text, variant) {
  paintMessage(form.querySelector(".form-message"), text, variant);
}

export function confirmHostRemoval(host) {
  return window.confirm("删除「" + host.name + "」在 Hub 中保存的地址、别名、管理凭据和分辨率？自动发现仍可重新找到它。");
}
