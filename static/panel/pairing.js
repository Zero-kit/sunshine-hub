import { api, byId, updateMessage } from "./shared.js";

export function bindPairingDialogs({ scheduleHosts, showFeedback }) {
  const pairDialog = byId("pair-dialog");
  const settingsDialog = byId("settings-dialog");
  const settingsForm = byId("settings-form");
  const settingsFields = settingsForm.querySelector("fieldset");
  const settingsTest = settingsForm.querySelector('[value="test"]');
  const settingsSave = settingsForm.querySelector('[value="save"]');
  const pairForm = byId("pair-form");
  const pairSelect = pairForm.elements.pairing_id;
  const pairRefresh = byId("refresh-pair");
  const pairSubmit = pairForm.querySelector(".submit");
  const queueMessage = byId("queue-message");
  const PAIR_REFRESH_MS = 2500;
  let pairing = null;
  let editingSettings = null;
  pairDialog.querySelector(".dismiss").addEventListener("click", () => pairDialog.close());
  settingsDialog.querySelector(".dismiss").addEventListener("click", () => settingsDialog.close());

  function openPairing(host) {
    pairing = { path: "/api/hosts/" + encodeURIComponent(host.id) + "/pairings" };
    pairForm.reset();
    pairSelect.replaceChildren(new Option("正在查询配对请求…", ""));
    pairSelect.disabled = true;
    pairSubmit.disabled = true;
    pairRefresh.disabled = false;
    updateQueue("");
    updateMessage(pairForm, "");
    byId("pair-guide").textContent = "在 Moonlight 中选择「" + host.name + "」，再在这里输入它显示的四位 PIN。";
    pairDialog.showModal();
    loadPairings();
  }

  function updateQueue(message, error = false) {
    if (queueMessage.textContent !== message) queueMessage.textContent = message;
    queueMessage.classList.toggle("error", error);
  }

  async function loadPairings() {
    const session = pairing;
    if (!session || !pairDialog.open || session.lookup || session.submitting || session.complete) return;
    clearTimeout(session.timer);
    const lookup = new AbortController();
    session.lookup = lookup;
    pairRefresh.disabled = true;
    try {
      const { pairings } = await api(session.path, undefined, lookup.signal);
      if (pairing !== session || !pairDialog.open || session.lookup !== lookup) return;
      const signature = JSON.stringify(pairings);
      if (signature !== session.signature) {
        const previous = pairSelect.value;
        const options = pairings.map((item) => {
          const option = new Option(item.name + (item.address ? " · " + item.address : ""), item.id);
          option.dataset.name = item.name;
          return option;
        });
        pairSelect.replaceChildren(new Option(options.length ? "请选择自己的设备" : "暂无待配对请求", ""), ...options);
        if (previous && options.some((option) => option.value === previous)) {
          pairSelect.value = previous;
        } else if (previous) {
          pairForm.elements.name.value = "";
          pairForm.elements.pin.value = "";
        }
        session.signature = signature;
      }
      pairSelect.disabled = !pairings.length;
      pairSubmit.disabled = !pairSelect.value;
      updateQueue(pairings.length ? "" : "等待 Moonlight 发起配对，请求出现后会自动显示。");
    } catch (error) {
      if (pairing !== session || !pairDialog.open || session.lookup !== lookup) return;
      if (session.signature === undefined) {
        pairSelect.replaceChildren(new Option("待配对请求不可用", ""));
      }
      pairSelect.disabled = true;
      pairSubmit.disabled = true;
      updateQueue(error.message, true);
    } finally {
      if (pairing === session && pairDialog.open && session.lookup === lookup) {
        session.lookup = null;
        pairRefresh.disabled = false;
        session.timer = setTimeout(loadPairings, PAIR_REFRESH_MS);
      }
    }
  }

  pairRefresh.addEventListener("click", loadPairings);
  window.addEventListener("focus", loadPairings);
  pairSelect.addEventListener("change", () => {
    pairForm.elements.name.value = pairSelect.selectedOptions[0]?.dataset.name || "";
    pairForm.elements.pin.value = "";
    pairSubmit.disabled = !pairSelect.value;
    updateMessage(pairForm, "");
  });

  pairForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const session = pairing;
    if (!session || session.submitting || session.complete || pairSubmit.disabled) return;
    session.submitting = true;
    clearTimeout(session.timer);
    session.lookup?.abort();
    session.lookup = null;
    const body = Object.fromEntries(new FormData(pairForm));
    pairSubmit.disabled = true;
    pairRefresh.disabled = true;
    pairSelect.disabled = true;
    updateQueue("");
    updateMessage(pairForm, "正在等待 Moonlight 完成配对…");
    try {
      await api(session.path, body);
      if (pairing !== session || !pairDialog.open) return;
      session.complete = true;
      pairForm.reset();
      pairSelect.replaceChildren(new Option("配对已完成", ""));
      updateMessage(pairForm, "配对成功。可以回到 Moonlight 开始串流。", "success");
    } catch (error) {
      if (pairing !== session || !pairDialog.open) return;
      session.submitting = false;
      updateMessage(pairForm, error.message, "error");
      loadPairings();
    }
  });

  pairDialog.addEventListener("close", () => {
    if (pairDialog.open || !pairing) return;
    clearTimeout(pairing.timer);
    pairing.lookup?.abort();
    pairing = null;
    pairForm.reset();
  });

  settingsDialog.addEventListener("close", () => {
    if (settingsDialog.open) return;
    editingSettings = null;
    settingsForm.reset();
    scheduleHosts(0, true);
  });

  function setInitialSetup(session, fingerprint) {
    session.initialSetup = fingerprint;
    const initializing = Boolean(fingerprint);
    byId("settings-title").textContent = initializing ? "初始化 Sunshine" : "连接 Sunshine";
    byId("settings-guide").textContent = initializing
      ? "为「" + session.host.name + "」（" + session.host.ip + "）创建 Sunshine 管理账号，并启用 Hub 配对。"
      : "连接「" + session.host.name + "」的管理账号，以管理 Sunshine 和批准 PIN 配对。";
    byId("settings-confirm").hidden = !initializing;
    settingsForm.elements.confirm_password.disabled = !initializing;
    settingsTest.hidden = initializing;
    settingsTest.disabled = initializing;
    settingsSave.textContent = initializing ? "创建账号并启用配对" : "验证并保存";
  }

  async function openSettings(host) {
    const session = { host, path: "/api/hosts/" + encodeURIComponent(host.id) + "/pairing-settings" };
    editingSettings = session;
    settingsForm.reset();
    settingsFields.disabled = true;
    byId("settings-rebind").hidden = true;
    setInitialSetup(session, null);
    updateMessage(settingsForm, "正在读取设置…");
    settingsDialog.showModal();
    try {
      const data = await api(session.path);
      if (!settingsDialog.open || editingSettings !== session) return;
      settingsForm.elements.username.value = data.username || "";
      settingsForm.elements.password.required = !data.configured;
      settingsForm.elements.password.placeholder = data.configured ? "留空沿用已保存密码" : "";
      if (!data.editable || !window.isSecureContext) {
        updateMessage(settingsForm, "请通过 HTTPS 或 Hub 本机打开配对设置。", "error");
      } else {
        setInitialSetup(session, data.initial_setup);
        settingsFields.disabled = false;
        updateMessage(settingsForm, "");
      }
    } catch (error) {
      if (settingsDialog.open && editingSettings === session) updateMessage(settingsForm, error.message, "error");
    }
  }

  settingsForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const session = editingSettings;
    if (!session || settingsFields.disabled) return;
    const initializing = Boolean(session.initialSetup);
    const testing = !initializing && event.submitter?.value === "test";
    const body = Object.fromEntries(new FormData(settingsForm));
    body.rebind = settingsForm.elements.rebind.checked;
    if (initializing) {
      if (body.password !== body.confirm_password) {
        updateMessage(settingsForm, "两次输入的 Sunshine 密码不一致。", "error");
        return;
      }
      body.initial_setup = session.initialSetup;
    }
    const endpoint = initializing ? "/initialize" : testing ? "/test" : "";
    settingsFields.disabled = true;
    updateMessage(settingsForm, initializing ? "正在创建 Sunshine 账号并验证配对接口…" : "正在验证 Sunshine 管理接口…");
    try {
      await api(session.path + endpoint, body);
      if (!settingsDialog.open || editingSettings !== session) return;
      if (testing) {
        updateMessage(settingsForm, "连接通过，可以保存设置。", "success");
      } else {
        settingsDialog.close();
        showFeedback(initializing ? "Sunshine 管理账号已创建，配对设置已保存。" : "配对设置已保存，Sunshine 管理接口验证通过。");
      }
    } catch (error) {
      if (settingsDialog.open && editingSettings === session) {
        if (initializing && error.code === "sunshine_initialized") setInitialSetup(session, null);
        if (!initializing && error.code === "host_identity_changed") byId("settings-rebind").hidden = false;
        updateMessage(settingsForm, error.message, "error");
      }
    } finally {
      if (settingsDialog.open && editingSettings === session) settingsFields.disabled = false;
    }
  });

  settingsForm.elements.rebind.addEventListener("change", (event) => {
    settingsForm.elements.password.required = event.target.checked;
  });

  return { openPairing, openSettings };
}
