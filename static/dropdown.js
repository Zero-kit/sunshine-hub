export function anchoredPanel(panel, { boundary, minWidth = 0, alignEnd = false } = {}) {
  const popover = typeof panel.showPopover === "function";
  if (popover) panel.setAttribute("popover", "manual");
  panel.hidden = true;
  let anchor;
  let listeners;

  function close() {
    listeners?.abort();
    listeners = undefined;
    anchor?.setAttribute("aria-expanded", "false");
    anchor?.removeAttribute("aria-activedescendant");
    anchor = undefined;
    if (popover && panel.matches(":popover-open")) panel.hidePopover();
    panel.hidden = true;
  }

  function position() {
    const rect = anchor.getBoundingClientRect();
    const clipped = boundary?.getBoundingClientRect?.();
    const height = document.documentElement.clientHeight;
    const width = document.documentElement.clientWidth;
    if (!rect.height || rect.bottom <= Math.max(0, clipped?.top ?? 0) ||
        rect.top >= Math.min(height, clipped?.bottom ?? height)) {
      close();
      return;
    }
    const gap = 5;
    const margin = 8;
    const panelWidth = Math.min(Math.max(rect.width, minWidth), width - margin * 2);
    const left = alignEnd ? rect.right - panelWidth : rect.left;
    panel.style.width = `${panelWidth}px`;
    panel.style.left = `${Math.max(margin, Math.min(left, width - margin - panelWidth))}px`;
    panel.style.maxHeight = "";
    const preferred = Math.min(panel.offsetHeight, panel.scrollHeight + 2);
    const below = height - rect.bottom - gap - margin;
    const above = rect.top - gap - margin;
    const opensAbove = below < preferred && above > below;
    const panelHeight = Math.max(0, Math.min(preferred, opensAbove ? above : below));
    panel.style.maxHeight = `${panelHeight}px`;
    panel.style.top = `${opensAbove ? rect.top - gap - panelHeight : rect.bottom + gap}px`;
  }

  function show(trigger) {
    close();
    anchor = trigger;
    panel.hidden = false;
    if (popover) panel.showPopover();
    position();
    if (!anchor) return false;
    trigger.setAttribute("aria-expanded", "true");
    listeners = new AbortController();
    const signal = listeners.signal;
    window.addEventListener("resize", position, { signal });
    document.addEventListener("scroll", (event) => {
      if (!panel.contains(event.target)) position();
    }, { capture: true, signal });
    const dismiss = (event) => {
      if (!trigger.contains(event.target) && !panel.contains(event.target)) close();
    };
    document.addEventListener("pointerdown", dismiss, { capture: true, signal });
    document.addEventListener("focusin", dismiss, { signal });
    return true;
  }
  boundary?.closest?.("dialog")?.addEventListener("close", close);
  return { show, close, get anchor() { return anchor; } };
}

export function mountDropdowns(scope = document, selector = "dialog select") {
  const dropdowns = new Map();
  for (const select of scope.querySelectorAll(selector)) {
    const label = Array.from((select.labels?.[0] || select.parentElement).childNodes)
      .filter((node) => node.nodeType === Node.TEXT_NODE)
      .map((node) => node.textContent.trim()).filter(Boolean).join(" ");
    const id = "picker-" + (select.id || select.name);
    const wrapper = document.createElement("span");
    wrapper.className = "dropdown";
    const button = document.createElement("button");
    button.type = "button";
    button.className = "dropdown-trigger";
    button.setAttribute("role", "combobox");
    button.setAttribute("aria-label", label);
    button.setAttribute("aria-haspopup", "listbox");
    button.setAttribute("aria-controls", id);
    const list = document.createElement("span");
    list.id = id;
    list.className = "floating-panel dropdown-list";
    list.setAttribute("role", "listbox");
    list.setAttribute("aria-label", label);
    if (scope !== document && typeof list.showPopover !== "function") continue;
    const boundary = select.closest(".manage-body, dialog") || scope;
    const floating = anchoredPanel(list, { boundary });
    let active = -1;
    select.classList.add("dropdown-value");
    select.tabIndex = -1;
    select.setAttribute("aria-hidden", "true");
    wrapper.append(button, list);
    select.after(wrapper);

    function sync() {
      button.textContent = select.selectedOptions[0]?.textContent || "请选择";
      button.disabled = select.disabled;
      floating.close();
    }
    function highlight(index) {
      active = index;
      for (const [i, item] of Array.from(list.children).entries()) {
        item.classList.toggle("active", i === index);
      }
      const item = list.children[index];
      if (item) {
        button.setAttribute("aria-activedescendant", item.id);
        if (item.offsetTop < list.scrollTop) list.scrollTop = item.offsetTop;
        const bottom = item.offsetTop + item.offsetHeight;
        if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight;
      }
    }
    function choose(index) {
      const option = select.options[index];
      if (!option || option.disabled) return;
      select.selectedIndex = index;
      button.removeAttribute("aria-invalid");
      sync();
      select.dispatchEvent(new Event("change", { bubbles: true }));
    }
    function open() {
      const items = Array.from(select.options, (option, i) => {
        const item = document.createElement("span");
        item.id = id + "-" + i;
        item.dataset.index = i;
        item.textContent = option.textContent;
        item.setAttribute("role", "option");
        item.setAttribute("aria-selected", String(option.selected));
        if (option.disabled) item.setAttribute("aria-disabled", "true");
        return item;
      });
      list.replaceChildren(...items);
      if (!floating.show(button)) return;
      button.focus({ preventScroll: true });
      highlight(select.options[select.selectedIndex]?.disabled ? items.findIndex((_, i) => !select.options[i].disabled) : select.selectedIndex);
    }
    button.addEventListener("click", () => list.hidden ? open() : floating.close());
    list.addEventListener("pointerdown", (event) => {
      if (event.target.closest("[data-index]")) event.preventDefault();
    });
    list.addEventListener("click", (event) => {
      event.preventDefault();
      const option = event.target.closest("[data-index]");
      if (option) choose(Number(option.dataset.index));
    });
    button.addEventListener("keydown", (event) => {
      if (list.hidden && !["ArrowDown", "ArrowUp"].includes(event.key)) return;
      if (!["ArrowDown", "ArrowUp", "Home", "End", "Enter", " ", "Escape"].includes(event.key)) return;
      event.preventDefault();
      event.stopPropagation();
      if (list.hidden) return open();
      if (event.key === "Escape") return floating.close();
      if (event.key === "Enter" || event.key === " ") return choose(active);
      const options = Array.from(select.options);
      const next = event.key === "Home" ? options.findIndex((option) => !option.disabled)
        : event.key === "End" ? options.findLastIndex((option) => !option.disabled)
        : event.key === "ArrowDown" ? options.findIndex((option, i) => i > active && !option.disabled)
        : options.findLastIndex((option, i) => i < active && !option.disabled);
      if (next !== -1) highlight(next);
    });
    select.addEventListener("invalid", (event) => {
      event.preventDefault();
      button.setAttribute("aria-invalid", "true");
      button.focus();
    });
    new MutationObserver(sync).observe(select, { childList: true, subtree: true, attributes: true });
    dropdowns.set(select, sync);
    sync();
  }
  return dropdowns;
}
