import { api, byId, updateMessage } from "./shared.js";

export function paintDiscoveryStatus(mdns, autoScan) {
  const labels = { listening: "监听中", unavailable: "暂不可用", disabled: "已关闭" };
  byId("discovery").textContent = labels[mdns] || "未知";
  byId("automatic-scan").textContent = autoScan ? "已开启" : "已关闭";
  byId("discovery-dot").classList.toggle("free", mdns === "listening" || Boolean(autoScan));
}

export function bindDiscoverySettings(scheduleHosts) {
  const discoverySettings = byId("discovery-settings");
  const discoveryForm = byId("discovery-form");
  const discoveryFields = discoveryForm.querySelector("fieldset");
  const scanInterface = discoveryForm.elements.scan_interface;
  let discoveryLookup = null;
  let ipv6Configured = false;
  discoverySettings.querySelector(".dismiss").addEventListener("click", () => discoverySettings.close());

  function paintDiscoveryFields(settings) {
    ipv6Configured = settings.ipv6_configured;
    discoveryForm.elements.mdns.checked = settings.mdns;
    discoveryForm.elements.scan.checked = settings.scan;
    discoveryForm.elements.auto_networks.checked = settings.auto_networks;
    discoveryForm.elements.networks.value = settings.configured_networks.join("\n");
    const interfaces = settings.scan_interfaces;
    const options = interfaces.map(({ id, name, networks }) => new Option(`${name} · ${networks.join("、")}`, id));
    if (settings.scan_interface && !interfaces.some(({ id }) => id === settings.scan_interface)) {
      options.push(new Option("已选网卡暂不可用", settings.scan_interface));
    }
    scanInterface.replaceChildren(new Option("所有可用网卡", ""), ...options);
    scanInterface.value = settings.scan_interface || "";
    byId("active-networks").replaceChildren(...settings.networks.map((range) => {
      const chip = document.createElement("li");
      chip.textContent = range;
      return chip;
    }));
    byId("active-networks-empty").hidden = settings.networks.length > 0;
    paintNetworkInput();
  }

  function paintNetworkInput() {
    const automatic = discoveryForm.elements.auto_networks.checked;
    byId("scan-interface-field").hidden = !automatic;
    const manual = byId("discovery-manual");
    manual.querySelector("summary").textContent = automatic ? "补充扫描网段" : "填写扫描范围";
    if (!automatic) manual.open = true;
  }

  discoveryForm.elements.auto_networks.addEventListener("change", paintNetworkInput);
  byId("open-discovery-settings").addEventListener("click", async () => {
    const lookup = new AbortController();
    discoveryLookup = lookup;
    discoveryFields.disabled = true;
    byId("discovery-manual").open = false;
    updateMessage(discoveryForm, "正在读取发现设置…");
    discoverySettings.showModal();
    try {
      const settings = await api("/api/discovery", undefined, lookup.signal);
      if (discoveryLookup !== lookup) return;
      paintDiscoveryFields(settings);
      discoveryFields.disabled = false;
      updateMessage(discoveryForm, "");
    } catch (error) {
      if (discoveryLookup === lookup) updateMessage(discoveryForm, error.message, "error");
    }
  });
  discoverySettings.addEventListener("close", () => {
    if (discoverySettings.open) return;
    discoveryLookup?.abort();
    discoveryLookup = null;
  });
  discoveryForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const lookup = discoveryLookup;
    const mdns = discoveryForm.elements.mdns.checked;
    const scan = discoveryForm.elements.scan.checked;
    const auto_networks = discoveryForm.elements.auto_networks.checked;
    const scan_interface = scanInterface.value || null;
    const networks = discoveryForm.elements.networks.value.split(/[\n,，、]+/).map((entry) => entry.trim()).filter(Boolean);
    if (!auto_networks && !networks.length && (scan || !ipv6Configured)) {
      byId("discovery-manual").open = true;
      discoveryForm.elements.networks.focus();
      updateMessage(discoveryForm, "填写扫描范围，或开启自动识别。", "error");
      return;
    }
    discoveryFields.disabled = true;
    updateMessage(discoveryForm, "正在保存发现设置…");
    try {
      const saved = await api("/api/discovery", { mdns, scan, auto_networks, scan_interface, networks });
      paintDiscoveryStatus(saved.mdns_status, saved.scan);
      scheduleHosts(0, true);
      if (discoveryLookup === lookup) {
        paintDiscoveryFields(saved);
        updateMessage(discoveryForm, saved.mdns_status === "unavailable"
          ? "设置已保存。mDNS 暂不可用，可以手动扫描主机。" : "设置已保存，立即生效。", "success");
      }
    } catch (error) {
      if (discoveryLookup === lookup) updateMessage(discoveryForm, error.message, "error");
    } finally {
      if (discoveryLookup === lookup) discoveryFields.disabled = false;
    }
  });
}
