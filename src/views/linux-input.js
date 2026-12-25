// Wayland desktop portal status, shortcut labels and permission panels for
// Linux input. Plain script: exposes window.TypeAloudLinuxInput (also on
// globalThis). On non-Linux (os !== "linux") every entry is a no-op.
(() => {
  if (typeof window !== "undefined" && window.TypeAloudLinuxInput) return;
  if (typeof globalThis !== "undefined" && globalThis.TypeAloudLinuxInput) return;

  const SUGGESTED_SHORTCUT = "Ctrl+Shift+Space";
  const HOTKEY_TIMEOUT_MS = 5000;
  const PORTAL_MODIFIER_TAGS = {
    control: "Ctrl",
    ctrl: "Ctrl",
    primary: "Ctrl",
    shift: "Shift",
    alt: "Alt",
    mod1: "Alt",
    super: "Super",
    mod4: "Super",
    meta: "Super",
  };
  const PORTAL_MODIFIER_ORDER = ["Ctrl", "Shift", "Alt", "Super"];

  let currentStatus = null;
  let started = false;
  let subscribed = false;
  let eventSeq = 0;
  const listeners = new Set();

  function status() {
    return currentStatus;
  }

  function isWayland() {
    return currentStatus?.session === "wayland" || currentStatus?.session === "wayland-unsupported";
  }

  function isUnsupported() {
    return currentStatus?.session === "wayland-unsupported";
  }

  function ready() {
    if (!isWayland()) return true;
    return currentStatus?.hotkey === "ready" && currentStatus?.typing === "ready";
  }

  function parsePortalShortcut(text) {
    const match = text.match(/((?:<[^<>]+>)+)([A-Za-z0-9_]+)/);
    if (!match) return text;
    const mods = new Set();
    for (const tag of match[1].matchAll(/<([^<>]+)>/g)) {
      const mod = PORTAL_MODIFIER_TAGS[tag[1].toLowerCase()];
      if (!mod) return text;
      mods.add(mod);
    }
    const rawKey = match[2];
    let key;
    if (/^[A-Za-z]$/.test(rawKey)) key = rawKey.toUpperCase();
    else if (rawKey === "Return") key = "Enter";
    else if (rawKey === "Escape") key = "Esc";
    else {
      const spaced = rawKey.replace(/_/g, " ");
      key = spaced.charAt(0).toUpperCase() + spaced.slice(1);
    }
    const ordered = PORTAL_MODIFIER_ORDER.filter((mod) => mods.has(mod));
    return [...ordered, key].join("+");
  }

  function shortcutLabel() {
    if (!isWayland()) return null;
    const label = String(currentStatus?.hotkeyLabel || "").trim();
    return label ? parsePortalShortcut(label) : SUGGESTED_SHORTCUT;
  }

  function shortcutCaps() {
    const label = shortcutLabel();
    if (!label) return null;
    const parts = label.split("+").map((part) => part.trim());
    if (parts.some((part) => !part || part.length > 12)) return [label];
    return parts;
  }

  function applyStatus(next) {
    if (!next || typeof next !== "object") return;
    currentStatus = next;
    for (const listener of listeners) {
      try {
        listener(currentStatus);
      } catch (error) {
        console.error("Linux input listener failed:", error);
      }
    }
  }

  async function start(ipc, os, onChange) {
    if (os !== "linux") return;
    if (typeof onChange === "function") listeners.add(onChange);
    if (started) return;
    started = true;
    if (!ipc || typeof ipc.on !== "function" || typeof ipc.invoke !== "function") return;
    if (!subscribed) {
      subscribed = true;
      ipc.on("linux-input-status", (_event, payload) => {
        eventSeq += 1;
        applyStatus(payload);
      });
    }
    const seqBefore = eventSeq;
    try {
      const initial = await ipc.invoke("get-linux-input-status");
      if (initial && eventSeq === seqBefore) {
        applyStatus(initial);
      }
    } catch (error) {
      console.error("Failed to read Linux input status:", error);
    }
  }

  async function requestHotkey(ipc) {
    if (!ipc || typeof ipc.invoke !== "function") return null;
    const seqBefore = eventSeq;
    try {
      const next = await ipc.invoke("request-linux-hotkey");
      if (next && eventSeq === seqBefore) applyStatus(next);
      return next || null;
    } catch (error) {
      console.error("Failed to request Linux global shortcut:", error);
      return null;
    }
  }

  async function requestTyping(ipc) {
    if (!ipc || typeof ipc.invoke !== "function") return null;
    const seqBefore = eventSeq;
    try {
      const next = await ipc.invoke("request-linux-typing");
      if (next && eventSeq === seqBefore) applyStatus(next);
      return next || null;
    } catch (error) {
      console.error("Failed to request Linux automatic typing:", error);
      return null;
    }
  }

  function createPanel({ ipc, translate, parts = ["hotkey", "typing"] }) {
    const tr = typeof translate === "function" ? translate : (key) => key;
    const activeParts = (Array.isArray(parts) ? parts : ["hotkey", "typing"])
      .filter((part) => part === "hotkey" || part === "typing");

    const element = document.createElement("div");
    element.className = "linux-input-panel";

    let hotkeyWaiting = false;
    let hotkeyRequestInFlight = false;
    let hotkeyTimer = null;
    let typingWaiting = false;

    function clearHotkeyTimer() {
      if (hotkeyTimer !== null) {
        clearTimeout(hotkeyTimer);
        hotkeyTimer = null;
      }
    }

    function makeText(tag, className, text) {
      const node = document.createElement(tag);
      if (className) node.className = className;
      node.textContent = text;
      return node;
    }

    function makePill(text) {
      const pill = document.createElement("span");
      pill.className = "ob-status-pill ok";
      const icon = makeText("span", "material-icons", "check");
      icon.setAttribute("aria-hidden", "true");
      const label = makeText("span", "", text);
      pill.append(icon, label);
      return pill;
    }

    function makeButton(className, text, disabled, onClick) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = className;
      button.disabled = !!disabled;
      button.textContent = text;
      button.addEventListener("click", () => void onClick());
      return button;
    }

    async function triggerHotkey() {
      if (hotkeyWaiting || !ipc || typeof ipc.invoke !== "function") return;
      hotkeyWaiting = true;
      hotkeyRequestInFlight = true;
      clearHotkeyTimer();
      // Safety re-enable if the desktop portal drops the dialog without an event.
      hotkeyTimer = setTimeout(() => {
        hotkeyTimer = null;
        if (hotkeyWaiting) {
          hotkeyWaiting = false;
          render();
        }
      }, HOTKEY_TIMEOUT_MS);
      render();
      let resolved = false;
      const seqBefore = eventSeq;
      try {
        const next = await ipc.invoke("request-linux-hotkey");
        resolved = true;
        if (next && eventSeq === seqBefore) applyStatus(next);
      } catch (error) {
        console.error("Failed to request Linux global shortcut:", error);
      } finally {
        hotkeyRequestInFlight = false;
        if (!resolved || currentStatus?.hotkey !== "pending") {
          clearHotkeyTimer();
          hotkeyWaiting = false;
        }
        render();
      }
    }

    async function triggerTyping() {
      if (typingWaiting || !ipc || typeof ipc.invoke !== "function") return;
      typingWaiting = true;
      render();
      const seqBefore = eventSeq;
      try {
        const next = await ipc.invoke("request-linux-typing");
        if (next && eventSeq === seqBefore) applyStatus(next);
      } catch (error) {
        console.error("Failed to request Linux automatic typing:", error);
      } finally {
        typingWaiting = false;
        render();
      }
    }

    function renderHotkeyRow() {
      const row = document.createElement("div");
      row.className = "linux-input-row";
      row.setAttribute("data-linux-part", "hotkey");
      const state = currentStatus?.hotkey;
      if (state === "ready") {
        const actions = document.createElement("div");
        actions.className = "linux-input-actions";
        actions.appendChild(makePill(tr("linuxInput.hotkeyReady")));
        const caps = document.createElement("span");
        caps.className = "linux-input-caps";
        for (const cap of shortcutCaps() || []) {
          caps.appendChild(makeText("span", "kbd", cap));
        }
        actions.appendChild(caps);
        row.append(actions, makeText("p", "linux-input-note", tr("linuxInput.changeInSettings")));
        return row;
      }
      const descKey = state === "declined"
        ? "linuxInput.hotkeyDeclined"
        : state === "unavailable"
          ? "linuxInput.hotkeyUnavailable"
          : "linuxInput.hotkeyPending";
      const btnKey = state === "declined" || state === "unavailable"
        ? "linuxInput.tryAgain"
        : "linuxInput.allowHotkey";
      row.append(
        makeText("p", "linux-input-desc", tr(descKey)),
        makeButton("btn", hotkeyWaiting ? tr("linuxInput.waiting") : tr(btnKey), hotkeyWaiting, triggerHotkey)
      );
      return row;
    }

    function renderTypingRow() {
      const row = document.createElement("div");
      row.className = "linux-input-row";
      row.setAttribute("data-linux-part", "typing");
      const state = currentStatus?.typing;
      if (state === "ready") {
        const actions = document.createElement("div");
        actions.className = "linux-input-actions";
        actions.append(
          makePill(tr("linuxInput.typingReady")),
          makeButton("link-btn", typingWaiting ? tr("linuxInput.waiting") : tr("linuxInput.reauthorize"), typingWaiting, triggerTyping)
        );
        row.appendChild(actions);
        return row;
      }
      if (state === "unavailable") {
        row.appendChild(makeText("p", "linux-input-desc", tr("linuxInput.typingUnavailable")));
        return row;
      }
      row.append(
        makeText("p", "linux-input-desc", tr("linuxInput.typingNotGranted")),
        makeButton("btn", typingWaiting ? tr("linuxInput.waiting") : tr("linuxInput.allowTyping"), typingWaiting, triggerTyping)
      );
      return row;
    }

    function render() {
      if (!hotkeyRequestInFlight && currentStatus?.hotkey !== "pending" && hotkeyWaiting) {
        clearHotkeyTimer();
        hotkeyWaiting = false;
      }
      if (!isWayland()) {
        element.replaceChildren();
        return;
      }
      if (isUnsupported()) {
        element.replaceChildren(makeText("p", "linux-input-unsupported", tr("linuxInput.unsupported")));
        return;
      }
      const rows = [];
      for (const part of activeParts) {
        if (part === "hotkey") rows.push(renderHotkeyRow());
        else if (part === "typing") rows.push(renderTypingRow());
      }
      element.replaceChildren(...rows);
    }

    render();
    return { element, render };
  }

  const api = {
    start,
    status,
    isWayland,
    isUnsupported,
    ready,
    shortcutLabel,
    shortcutCaps,
    createPanel,
    requestHotkey,
    requestTyping,
  };
  if (typeof window !== "undefined") window.TypeAloudLinuxInput = api;
  if (typeof globalThis !== "undefined") globalThis.TypeAloudLinuxInput = api;
})();
