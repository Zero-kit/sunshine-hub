export function mountDropdowns() {
  const dropdowns = new Map();
  for (const select of document.querySelectorAll("dialog select")) {
    const label = Array.from(select.parentElement.childNodes)
      .filter((node) => node.nodeType === Node.TEXT_NODE)
      .map((node) => node.textContent.trim()).filter(Boolean).join(" ");
    const id = "picker-" + (select.id || select.name);
    const wrapper = document.createElement("span");
    wrapper.className = "dropdown";
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("role", "combobox");
    button.setAttribute("aria-label", label);
    button.setAttribute("aria-haspopup", "listbox");
    button.setAttribute("aria-controls", id);
    const list = document.createElement("span");
    list.id = id;
    list.className = "dropdown-list";
    list.setAttribute("role", "listbox");
    list.setAttribute("aria-label", label);
    const popover = typeof list.showPopover === "function";
    if (popover) list.setAttribute("popover", "manual");
    const dialog = select.closest("dialog");
    let active = -1;
    let listeners;
    select.classList.add("dropdown-value");
    select.tabIndex = -1;
    select.setAttribute("aria-hidden", "true");
    wrapper.append(button, list);
    select.after(wrapper);

    function close() {
      listeners?.abort();
      listeners = undefined;
      if (popover && list.matches(":popover-open")) list.hidePopover();
      list.hidden = true;
      button.setAttribute("aria-expanded", "false");
      button.removeAttribute("aria-activedescendant");
    }
    function position() {
      const anchor = button.getBoundingClientRect();
      const gap = 5;
      const margin = 8;
      const width = document.documentElement.clientWidth;
      const height = document.documentElement.clientHeight;
      const clipped = dialog.getBoundingClientRect();
      if (anchor.bottom <= Math.max(0, clipped.top) || anchor.top >= Math.min(height, clipped.bottom)) {
        close();
        return;
      }
      const menuWidth = Math.min(anchor.width, width - margin * 2);
      list.style.width = `${menuWidth}px`;
      list.style.left = `${Math.max(margin, Math.min(anchor.left, width - margin - menuWidth))}px`;
      const preferred = Math.min(list.scrollHeight + 2, 210);
      const below = height - anchor.bottom - gap - margin;
      const above = anchor.top - gap - margin;
      const opensAbove = below < preferred && above > below;
      const menuHeight = Math.min(preferred, opensAbove ? above : below);
      list.style.maxHeight = `${menuHeight}px`;
      list.style.top = `${opensAbove ? anchor.top - gap - menuHeight : anchor.bottom + gap}px`;
    }
    function sync() {
      button.textContent = select.selectedOptions[0]?.textContent || "请选择";
      button.disabled = select.disabled;
      close();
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
      list.hidden = false;
      if (popover) list.showPopover();
      position();
      if (list.hidden) return;
      button.setAttribute("aria-expanded", "true");
      highlight(select.options[select.selectedIndex]?.disabled ? items.findIndex((_, i) => !select.options[i].disabled) : select.selectedIndex);
      listeners = new AbortController();
      const signal = listeners.signal;
      window.addEventListener("resize", position, { signal });
      dialog.addEventListener("scroll", position, { signal });
      const dismissOutside = (event) => { if (!wrapper.contains(event.target)) close(); };
      document.addEventListener("pointerdown", dismissOutside, { capture: true, signal });
      document.addEventListener("focusin", dismissOutside, { signal });
    }
    button.addEventListener("click", () => list.hidden ? open() : close());
    dialog.addEventListener("close", close);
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
      if (event.key === "Escape") return close();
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
