import { anchoredPanel } from "../dropdown.js";
import { api, byId, confirmHostRemoval, paintMessage, updateMessage } from "./shared.js";
import { paintHostState, status, streamCleanupMessage } from "./host-state.js";

export function bindSunshineManagement({
  scheduleHosts, openSettings, editHostName, removeSavedHost, showFeedback, openResolution, paintWatch,
}) {
  const manageDialog = byId("manage-dialog");
  const manageAppForm = byId("manage-app-form");
  const manageStreaming = byId("manage-streaming");
  const manageStreamForm = byId("manage-stream-form");
  const manageSaveStreaming = byId("manage-save-streaming");
  const manageWatch = byId("manage-watch");
  const desktopWatch = manageWatch.querySelector(".action-watch");
  const manageAdvanced = byId("manage-advanced");
  const endSessionButton = byId("manage-end-session");
  const endSessionStatus = byId("manage-end-session-status");
  const autoMouseSettings = byId("manage-auto-mouse");
  const autoMouseToggle = byId("manage-auto-mouse-toggle");
  const autoMouseRetry = byId("manage-auto-mouse-retry");
  const manageReload = byId("manage-reload");
  const forceRestart = byId("manage-force-restart");
  const appMenu = byId("manage-app-menu");
  const removeApp = byId("manage-remove-app");
  const appActions = anchoredPanel(appMenu, {
    boundary: manageDialog.querySelector(".manage-body"),
    minWidth: 106,
    alignEnd: true,
  });
  let managing = null;
  const pendingRestarts = new Set();
  const reconnectingHosts = new Set();
  const endingSessions = new Set();

  manageDialog.querySelector(".dismiss").addEventListener("click", () => manageDialog.close());

  function manageMessage(message = "", variant = "") {
    paintMessage(byId("manage-message"), message, variant);
  }

  function paintManagementHost(session) {
    const { host } = session;
    const title = byId("manage-title");
    if (title.textContent !== host.name) title.textContent = host.name;
    const [, state] = status(host);
    paintHostState(byId("manage-host-state"), host);
    const reconnecting = host.restart_status === "waiting";
    manageWatch.hidden = reconnecting || !host.online || !host.web_stream;
    desktopWatch.hidden = session.desktopAvailable !== true;
    if (!manageWatch.hidden) paintWatch(manageWatch, host);

    const messages = {
      busy: "Sunshine 仍有会话占用。结束会话会断开串流，应用可能退出。",
      free: "当前没有会话占用。",
      offline: "主机离线，连接后可管理会话。",
      unknown: "Sunshine 暂未确认会话状态。",
    };
    const message = byId("manage-session-state");
    const sessionText = reconnecting ? "正在等待 Sunshine 恢复服务。" : streamCleanupMessage(host) || messages[state];
    if (message.textContent !== sessionText) message.textContent = sessionText;
    const ending = endingSessions.has(host.id);
    const endMessage = ending ? "正在结束会话并等待 Sunshine 确认…" : session.endResult?.message ?? "";
    if (endSessionStatus.textContent !== endMessage) {
      paintMessage(endSessionStatus, endMessage, ending ? "" : session.endResult?.variant);
    }
    endSessionButton.disabled = ending || reconnecting || state === "free" || state === "offline";
    byId("manage-restart").disabled = ending || reconnecting || !host.online;
    forceRestart.disabled = ending;
    if (reconnecting || state === "offline") forceRestart.hidden = true;
    const restartMessages = {
      recovered: "Sunshine 管理接口已恢复，可以重新连接。",
      reachable: "Sunshine 现在可以连接，Hub 未确认这次重启是否执行。",
      unavailable: "Hub 仍无法确认 Sunshine 已恢复。请检查被控主机上的 Sunshine 服务。",
    };
    const restartStatus = byId("manage-restart-status");
    const restartText = restartMessages[host.restart_status] || "";
    if (restartStatus.textContent !== restartText) restartStatus.textContent = restartText;
    restartStatus.hidden = !restartText;
    byId("manage-restart-notice").hidden = !pendingRestarts.has(host.id);
    if (session.autoMouseEnabled !== undefined) paintAutoMouseSettings(session);
  }

  async function openManagement(host, { viewSession = false } = {}) {
    const path = "/api/hosts/" + encodeURIComponent(host.id);
    const session = { host, path: path + "/manage/", autoMousePath: path + "/automatic-mouse" };
    managing = session;
    manageAdvanced.open = false;
    paintMessage(byId("manage-remove-feedback"), "");
    paintManagementHost(managing);
    manageDialog.showModal();
    await selectManagePanel(viewSession ? "streaming" : "apps");
    if (viewSession && managing === session && manageDialog.open && session.panel === "streaming") {
      const heading = byId("manage-session-title");
      heading.focus({ preventScroll: true });
      heading.closest(".manage-session").scrollIntoView({ block: "nearest" });
    }
  }

  manageDialog.addEventListener("close", () => {
    if (!manageDialog.open && !managing?.choosingApp) managing = null;
  });

  function suspendForAppPicker() {
    const session = managing;
    if (!session || session.busy || !manageDialog.open) return;
    appActions.close();
    session.choosingApp = true;
    manageDialog.close();
    return () => {
      if (managing !== session) return;
      session.choosingApp = false;
      manageDialog.showModal();
      (manageWatch.hidden ? manageDialog.querySelector(".dismiss") : manageWatch.querySelector(".action-watch-apps"))
        .focus({ preventScroll: true });
    };
  }

  byId("manage-account").addEventListener("click", () => {
    if (!managing || managing.busy) return;
    const host = managing.host;
    manageDialog.close();
    openSettings(host);
  });
  byId("manage-rename-host").addEventListener("click", () => {
    if (managing && !managing.busy) editHostName(managing.host);
  });
  byId("manage-remove-host").addEventListener("click", async (event) => {
    const session = managing;
    if (!session || session.busy || !confirmHostRemoval(session.host)) return;
    const button = event.currentTarget;
    const message = byId("manage-remove-feedback");
    button.disabled = true;
    session.busy = true;
    paintMessage(message, "正在删除主机配置…");
    try {
      await removeSavedHost(session.host);
      if (managing === session) manageDialog.close();
    } catch (error) {
      if (managing === session) paintMessage(message, error.message, "error");
      else showFeedback(error.message);
    } finally {
      button.disabled = false;
      session.busy = false;
    }
  });
  manageWatch.querySelector(".action-resolution").addEventListener("click", () => {
    if (managing) openResolution(managing.host);
  });

  async function manageOperation(session, status, operation, form) {
    if (session !== managing || session.busy) return;
    session.busy = true;
    manageReload.hidden = true;
    if (form) {
      manageMessage();
      updateMessage(form, status);
    } else manageMessage(status);
    const sections = [byId("manage-apps"), manageStreaming];
    for (const section of sections) section.inert = true;
    try {
      await operation();
    } catch (error) {
      if (managing === session) {
        if (form) updateMessage(form, error.message, "error");
        else manageMessage(error.message, "error");
        manageReload.hidden = false;
      }
    } finally {
      session.busy = false;
      if (!managing?.busy) for (const section of sections) section.inert = false;
    }
  }

  function selectManagePanel(panel) {
    const session = managing;
    if (!session || session.busy) return;
    appActions.close();
    session.panel = panel;
    byId("manage-apps-tab").setAttribute("aria-pressed", String(panel === "apps"));
    byId("manage-streaming-tab").setAttribute("aria-pressed", String(panel === "streaming"));
    byId("manage-apps").hidden = true;
    manageStreaming.hidden = panel !== "streaming";
    manageAdvanced.hidden = true;
    autoMouseSettings.hidden = true;
    forceRestart.hidden = true;
    paintMessage(byId("manage-app-feedback"), "");
    updateMessage(manageStreamForm, "");
    return manageOperation(session, "正在读取 Sunshine…", async () => {
      await loadManagePanel(session);
      if (managing === session) manageMessage();
    });
  }

  async function loadManagePanel(session) {
    const data = await api(session.path + session.panel);
    if (managing !== session) return;
    session.revision = data.revision;
    if (session.panel === "apps") {
      session.desktopAvailable = data.apps.some((entry) => entry.name?.toLowerCase() === "desktop");
      paintManagementHost(session);
      renderApplications(session, data.apps);
      byId("manage-apps").hidden = false;
    } else {
      const values = {};
      const bitrate = data.settings.max_bitrate;
      values.max_bitrate = bitrate !== null && Number.isFinite(Number(bitrate)) ? String(Number(bitrate) / 1000) : "";
      manageStreamForm.elements.max_bitrate.value = values.max_bitrate;
      for (const name of ["hevc_mode", "av1_mode"]) {
        const control = manageStreamForm.elements[name];
        const standardModes = ["自动（推荐）", "关闭", "启用 8 位", "启用 8 位和 10 位（HDR）"];
        control.replaceChildren(...standardModes.map((label, index) => new Option(label, String(index))));
        values[name] = data.settings[name] ?? "0";
        if (!["0", "1", "2", "3"].includes(values[name])) {
          control.append(new Option("保留当前设置", values[name]));
        }
        control.value = values[name];
      }
      session.streamingValues = values;
      manageSaveStreaming.disabled = true;
      manageAdvanced.hidden = false;
      autoMouseSettings.hidden = !session.host.web_stream;
      if (!autoMouseSettings.hidden) {
        session.autoMouseEnabled = undefined;
        autoMouseToggle.disabled = true;
        autoMouseRetry.hidden = true;
        byId("manage-auto-mouse-status").textContent = "正在读取自动鼠标…";
        const status = await api(session.autoMousePath);
        if (managing === session) {
          session.autoMouseEnabled = status.enabled;
          session.autoMouseWindowless = status.windowless;
          session.autoMouseFailed = status.setup_failed;
          paintAutoMouseSettings(session);
        }
      }
    }
  }

  function paintAutoMouseSettings(session) {
    const { host, autoMouseEnabled: enabled } = session;
    const locked = !host.online || host.state === "busy";
    autoMouseToggle.setAttribute("aria-checked", String(enabled));
    autoMouseToggle.disabled = locked;
    autoMouseRetry.hidden = !enabled || !session.autoMouseFailed;
    autoMouseRetry.disabled = locked;
    const text = enabled && session.autoMouseFailed
      ? (host.state === "busy" ? "探针准备失败。可手动切换鼠标，会话结束后可重试。"
        : "探针准备失败。串流可正常使用，重试后会在下次串流时重新准备。")
      : host.state === "busy" ? "会话结束后可更改。"
      : enabled ? (session.autoMouseWindowless ? "进入游戏和返回桌面时自动切换鼠标。"
        : "首次串流会准备无窗口探针，可能短暂闪一下。")
      : "自动切换游戏鼠标和桌面鼠标。";
    const help = byId("manage-auto-mouse-status");
    if (help.textContent !== text) help.textContent = text;
  }

  function configureAutoMouse(retry = false) {
    const session = managing;
    if (!session) return;
    return manageOperation(session, "正在配置自动鼠标…", async () => {
      const status = await api(session.autoMousePath, { enabled: retry || !session.autoMouseEnabled, retry });
      if (managing !== session) return;
      session.autoMouseEnabled = status.enabled;
      session.autoMouseWindowless = status.windowless;
      session.autoMouseFailed = status.setup_failed;
      paintAutoMouseSettings(session);
      if (status.setup_failed) manageMessage("探针准备失败，仍可正常串流。", "error");
      else manageMessage(retry ? "下次串流时将重新准备探针。"
        : status.enabled ? "自动鼠标已启用。" : "自动鼠标已关闭。", "success");
    });
  }
  autoMouseToggle.addEventListener("click", () => configureAutoMouse());
  autoMouseRetry.addEventListener("click", () => configureAutoMouse(true));

  byId("manage-apps-tab").addEventListener("click", () => selectManagePanel("apps"));
  byId("manage-streaming-tab").addEventListener("click", () => selectManagePanel("streaming"));
  manageReload.addEventListener("click", () => { if (managing) selectManagePanel(managing.panel); });

  function renderApplications(session, entries) {
    const list = byId("manage-app-list");
    appActions.close();
    list.replaceChildren();
    manageAppForm.hidden = true;
    if (!entries.length) {
      const empty = document.createElement("li");
      empty.textContent = "应用列表为空。";
      list.append(empty);
    }
    for (const entry of entries) {
      const row = document.createElement("li");
      row.className = "manage-app-row";
      const name = document.createElement("span");
      name.className = "manage-app-name";
      name.textContent = entry.name || "未命名应用";
      const edit = document.createElement("button");
      edit.type = "button";
      edit.className = "secondary";
      edit.textContent = "编辑";
      edit.setAttribute("aria-label", "编辑 " + name.textContent);
      edit.addEventListener("click", () => editApplication(entry));
      const more = document.createElement("button");
      more.type = "button";
      more.className = "secondary manage-more";
      more.textContent = "⋯";
      more.setAttribute("aria-label", name.textContent + "的更多操作");
      more.setAttribute("aria-controls", appMenu.id);
      more.setAttribute("aria-expanded", "false");
      more.addEventListener("click", () => {
        if (appActions.anchor === more) return appActions.close();
        if (!appActions.show(more)) return;
        removeApp.setAttribute("aria-label", "删除 " + name.textContent);
        removeApp.onclick = () => {
          closeAppActions();
          if (managing === session && !session.busy &&
              window.confirm("从 Sunshine 应用列表删除「" + name.textContent + "」？")) {
            saveApplication(session, { action: "delete", index: entry.index }, "应用已删除。");
          }
        };
        removeApp.focus({ preventScroll: true });
      });
      const controls = document.createElement("div");
      controls.className = "manage-app-controls";
      controls.append(edit, more);
      row.append(name, controls);
      list.append(row);
    }
  }

  function closeAppActions() {
    const trigger = appActions.anchor;
    appActions.close();
    trigger?.focus({ preventScroll: true });
  }

  appMenu.addEventListener("keydown", (event) => {
    if (event.key === "Escape") event.preventDefault();
    if (event.key === "Escape" || event.key === "Tab") closeAppActions();
  });

  function editApplication(entry) {
    if (!managing || managing.busy) return;
    paintMessage(byId("manage-app-feedback"), "");
    updateMessage(manageAppForm, "");
    managing.app = entry;
    manageAppForm.elements.name.value = entry?.name || "";
    manageAppForm.elements.command.value = entry?.command || "";
    byId("manage-app-heading").textContent = entry ? "编辑应用" : "新增应用";
    manageAppForm.hidden = false;
    manageAppForm.elements.name.focus();
  }

  byId("manage-add-app").addEventListener("click", () => editApplication(null));
  byId("manage-cancel-app").addEventListener("click", () => { manageAppForm.hidden = true; });
  manageAppForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const session = managing;
    if (!session || session.busy) return;
    const values = Object.fromEntries(new FormData(manageAppForm));
    const body = { action: "save", name: values.name, command: values.command };
    if (session.app) body.index = session.app.index;
    saveApplication(session, body, "应用已保存。");
  });

  function saveApplication(session, body, message) {
    const form = body.action === "save" ? manageAppForm : undefined;
    return manageOperation(session, "正在保存应用列表…", async () => {
      await api(session.path + "apps", { ...body, revision: session.revision });
      if (managing !== session) return;
      await loadManagePanel(session);
      if (managing === session) {
        if (form) {
          manageMessage();
          paintMessage(byId("manage-app-feedback"), message, "success");
        } else manageMessage(message, "success");
      }
    }, form);
  }

  manageStreamForm.addEventListener("input", () => {
    if (!managing?.streamingValues) return;
    manageSaveStreaming.disabled = !Object.entries(managing.streamingValues)
      .some(([name, value]) => manageStreamForm.elements[name].value !== value);
  });

  manageStreamForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const session = managing;
    if (!session || session.busy) return;
    const changed = {};
    for (const [name, value] of new FormData(manageStreamForm)) {
      if (session.streamingValues[name] === value) continue;
      changed[name] = value === "" ? null : name === "max_bitrate" ? Math.round(Number(value) * 1000) : Number(value);
    }
    if (!Object.keys(changed).length) {
      updateMessage(manageStreamForm, "串流设置没有变化。");
      return;
    }
    manageOperation(session, "正在保存串流设置…", async () => {
      await api(session.path + "streaming", { settings: changed, revision: session.revision });
      pendingRestarts.add(session.host.id);
      if (managing !== session) return;
      paintManagementHost(session);
      await loadManagePanel(session);
      if (managing === session) updateMessage(manageStreamForm, "已保存。", "success");
    }, manageStreamForm);
  });

  async function requestRestart(session, suffix = "") {
    try {
      await api(session.path + "restart" + suffix, {});
    } catch (error) {
      if (error.code !== "sunshine_restart_unconfirmed") throw error;
    }
    reconnectingHosts.add(session.host.id);
    scheduleHosts(0);
    if (managing === session) {
      session.host = { ...session.host, restart_status: "waiting" };
      paintManagementHost(session);
      manageMessage();
    }
  }

  byId("manage-restart").addEventListener("click", () => {
    const session = managing;
    if (!session || session.busy || !window.confirm("重启「" + session.host.name + "」上的 Sunshine？")) return;
    manageOperation(session, "正在请求重启 Sunshine…", async () => {
      forceRestart.hidden = true;
      try {
        await requestRestart(session);
      } catch (error) {
        if (error.code !== "sunshine_not_idle") throw error;
        if (managing === session) {
          forceRestart.hidden = false;
          manageMessage(error.message, "error");
        }
        return;
      }
    });
  });

  forceRestart.addEventListener("click", () => {
    const session = managing;
    if (!session || session.busy || !window.confirm("强制重启「" + session.host.name + "」上的 Sunshine？所有串流都会断开，应用可能退出。")) return;
    manageOperation(session, "正在请求强制重启 Sunshine…", () => requestRestart(session, "/force"));
  });

  endSessionButton.addEventListener("click", async () => {
    const session = managing;
    if (!session || session.busy || endSessionButton.disabled ||
        !window.confirm("结束「" + session.host.name + "」的当前会话？串流会断开，应用可能退出，请先保存进度。")) return;
    const { id } = session.host;
    session.busy = true;
    endingSessions.add(id);
    paintManagementHost(session);
    let result;
    let state;
    try {
      ({ state } = await api(session.path + "session/end?confirm=1", {}));
      result = {
        free: { message: "会话已结束，Sunshine 已确认空闲。", variant: "success" },
        busy: { message: "Sunshine 已接受请求，但会话仍占用。", variant: "error" },
      }[state] || { message: "Sunshine 已接受请求，暂时无法确认会话状态。", variant: "error" };
    } catch (error) {
      result = { message: error.message, variant: "error" };
    } finally {
      endingSessions.delete(id);
      session.busy = false;
      scheduleHosts(0);
      if (managing?.host.id === id) {
        managing.endResult = result;
        if (state === "free") {
          managing.host = { ...managing.host, state, stream_cleanup: undefined };
          forceRestart.hidden = true;
        }
        paintManagementHost(managing);
      }
    }
  });

  function updateHosts(hosts) {
    for (const host of hosts) {
      if (host.restart_status === "waiting") reconnectingHosts.add(host.id);
      else if (reconnectingHosts.delete(host.id) && host.restart_status === "recovered") pendingRestarts.delete(host.id);
    }
    const managingHost = managing && hosts.find((host) => host.id === managing.host.id);
    if (managingHost) {
      managing.host = managingHost;
      paintManagementHost(managing);
    }
  }

  function applyRename(id, updated) {
    if (managing?.host.id !== id || !manageDialog.open) return false;
    managing.host = { ...managing.host, name: updated.name, alias: updated.alias };
    paintManagementHost(managing);
    manageMessage("已保存名称。", "success");
    return true;
  }

  function forgetHost(id) {
    pendingRestarts.delete(id);
    reconnectingHosts.delete(id);
  }

  return { openManagement, suspendForAppPicker, updateHosts, applyRename, forgetHost };
}
