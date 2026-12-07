"use strict";

const form = document.getElementById("setup-form");
const fields = document.getElementById("setup-options");
const message = document.getElementById("setup-message");
const choices = document.getElementById("detected-networks");
const automatic = document.getElementById("auto-networks");
const manual = document.getElementById("manual-network");
const manualDetails = document.getElementById("setup-networks-details");
const account = document.getElementById("setup-account");
const accountMessage = account.querySelector(".form-message");
const create = account.querySelector("button");

async function requestSetup(payload) {
  const options = { headers: { "X-Hub-Request": "1" } };
  if (payload) {
    options.method = "POST";
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(payload);
  }
  const response = await fetch("/api/setup", options);
  if (response.status === 401) {
    window.location.replace("/login");
    return null;
  }
  if (response.status === 409) {
    window.location.replace("/");
    return null;
  }
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || "Hub 请求失败");
  return data;
}

function showMessage(text, error = false) {
  message.textContent = text;
  message.classList.toggle("error", error);
}

async function loadNetworks() {
  try {
    const data = await requestSetup();
    if (!data) return;
    choices.replaceChildren(...data.networks.map((choice) => {
      const chip = document.createElement("li");
      chip.textContent = choice.network;
      return chip;
    }));
    document.getElementById("detected-networks-empty").hidden = data.networks.length > 0;
    showMessage("");
    fields.disabled = false;
  } catch (error) {
    showMessage(error.message + "。请刷新页面后重试。", true);
  }
}

automatic.addEventListener("change", () => {
  document.getElementById("setup-detected").hidden = !automatic.checked;
  manualDetails.querySelector("summary").textContent = automatic.checked ? "补充扫描网段" : "填写扫描范围";
  if (!automatic.checked) manualDetails.open = true;
});

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const networks = manual.value.split(/[\n,，、]+/).map((entry) => entry.trim()).filter(Boolean);
  if (!automatic.checked && !networks.length) {
    manualDetails.open = true;
    showMessage("请填写扫描范围，或开启自动识别局域网。", true);
    manual.focus();
    return;
  }
  const scan = document.getElementById("scan-fallback").checked;
  fields.disabled = true;
  showMessage("正在保存设置并启动发现…");
  try {
    const result = await requestSetup({ networks, scan, auto_networks: automatic.checked });
    if (result) window.location.replace("/");
  } catch (error) {
    showMessage(error.message, true);
    fields.disabled = false;
  }
});

async function setupAccount(payload) {
  const headers = { "X-Hub-Request": "1" };
  if (!payload) return fetch("/api/account/setup", { headers });
  return fetch("/api/account/setup", {
    method: "POST",
    headers: { ...headers, "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
}

account.addEventListener("submit", async (event) => {
  event.preventDefault();
  create.disabled = true;
  accountMessage.textContent = "正在创建账号…";
  accountMessage.classList.remove("error");
  try {
    const response = await setupAccount(Object.fromEntries(new FormData(account)));
    if (response.ok || response.status === 409) {
      location.replace("/");
      return;
    }
    throw new Error((await response.json()).error || "创建账号失败");
  } catch (error) {
    accountMessage.textContent = error.message;
    accountMessage.classList.add("error");
    create.disabled = false;
  }
});

async function start() {
  try {
    const response = await setupAccount();
    if (response.status === 409) {
      form.hidden = false;
      document.getElementById("setup-intro").textContent = "Hub 会根据部署机器的网卡查找局域网里的 Sunshine。";
      await loadNetworks();
      return;
    }
    if (!response.ok) throw new Error("暂时无法读取首次设置状态，请刷新页面后重试。");
    const { code_required } = await response.json();
    document.getElementById("setup-code").hidden = !code_required;
    account.elements.code.disabled = !code_required;
    account.elements.code.required = code_required;
    account.hidden = false;
  } catch (error) {
    document.getElementById("setup-intro").textContent = error.message;
  }
}

start();
