// Record-shortcut choices, keycap labels and the live shortcut tester, shared
// by the onboarding wizard, Settings, the one-time shortcut prompt and the
// recording hint. Plain script: exposes window.TypeAloudShortcuts.
(() => {
  // Per platform, the first entry is the new-install default (settings.rs
  // new_install_shortcut). `more` entries sit behind "More combinations".
  const OPTIONS = {
    macos: [
      { value: "RightMeta", recommended: true, note: "rightMeta" },
      { value: "RightAlt", note: "rightAlt" },
      { value: "Ctrl+Shift", note: "ctrlShift" },
      { value: "Ctrl+Alt", more: true },
      { value: "Ctrl+Meta", more: true },
      { value: "Alt+Meta", more: true },
    ],
    windows: [
      { value: "Ctrl+Meta", recommended: true, note: "ctrlWin" },
      { value: "RightCtrl", note: "rightCtrl" },
      { value: "Ctrl+Shift", note: "ctrlShiftWindows" },
      { value: "Ctrl+Alt", more: true, note: "ctrlAltWindows" },
    ],
    linux: [
      { value: "Ctrl+Shift", recommended: true },
      { value: "Ctrl+Alt" },
      { value: "Ctrl+Meta" },
      { value: "RightCtrl", note: "rightCtrl" },
    ],
  };

  const ALIASES = {
    ctrl: "ctrl", control: "ctrl",
    shift: "shift",
    alt: "alt", option: "alt",
    meta: "meta", cmd: "meta", command: "meta", super: "meta", win: "meta", windows: "meta",
  };

  function normalizeOs(os) {
    const value = String(os || "").toLowerCase();
    if (value === "macos" || value === "windows" || value === "linux") return value;
    const platform = typeof navigator === "undefined" ? "" : navigator.platform || "";
    return /Mac/i.test(platform) ? "macos" : /Win/i.test(platform) ? "windows" : "linux";
  }

  // "Ctrl+RightAlt" -> [{ key: "ctrl", right: false }, { key: "alt", right: true }]
  function parseKeys(shortcut) {
    return String(shortcut || "")
      .split("+")
      .map((part) => part.trim().toLowerCase())
      .filter(Boolean)
      .map((part) => {
        const right = part.startsWith("right") && part.length > 5;
        const name = right ? part.slice(5) : part;
        return { key: ALIASES[name] || name, right };
      });
  }

  function keyName(key, os, glyphs) {
    if (os === "macos") {
      const names = glyphs
        ? { ctrl: "⌃", shift: "⇧", alt: "⌥", meta: "⌘" }
        : { ctrl: "Control", shift: "Shift", alt: "Option", meta: "Command" };
      return names[key] || key;
    }
    const words = { ctrl: "Ctrl", shift: "Shift", alt: "Alt", meta: os === "linux" ? "Super" : "Win" };
    return words[key] || key;
  }

  function withSide(name, right, translate) {
    return right ? translate("shortcut.right", { key: name }) : name;
  }

  // One label per keycap: Apple glyphs on macOS, words elsewhere.
  function keycaps(shortcut, os, translate) {
    const platform = normalizeOs(os);
    return parseKeys(shortcut).map(({ key, right }) => withSide(keyName(key, platform, true), right, translate));
  }

  // A plain-text label for running copy ("Right Option", "Ctrl + Win").
  function label(shortcut, os, translate) {
    const platform = normalizeOs(os);
    return parseKeys(shortcut)
      .map(({ key, right }) => withSide(keyName(key, platform, false), right, translate))
      .join(" + ");
  }

  function options(os, current) {
    const list = (OPTIONS[normalizeOs(os)] || OPTIONS.linux).map((option) => ({ ...option }));
    if (current && !list.some((option) => option.value === current)) {
      list.unshift({ value: current, note: "current" });
    }
    return list;
  }

  // What the tester says after each probe event. `passed` turns true once the
  // whole shortcut was seen held.
  function nextTestState(state, probe) {
    const next = { ...state, held: !!probe?.held, down: probe?.down || [] };
    switch (probe?.action) {
      case "start":
        return { ...next, phase: "held", passed: true };
      case "stop":
        return { ...next, phase: state.phase === "locked" ? "done" : "heldOk" };
      case "lock":
        return { ...next, phase: "locked" };
      case "tap":
        return { ...next, phase: "tooShort" };
      case "cancel":
        return { ...next, phase: "interrupted" };
      default:
        return next;
    }
  }

  const IDLE_HINT_MS = 8000;
  // How long a newly picked one-sided key may go unconfirmed before the
  // picker puts the previous key back (see `confirmOneSided`).
  const CONFIRM_ONE_SIDED_MS = 20000;

  // A single right-hand key ("RightAlt") only works when the keyboard reports
  // left and right apart; some forwarded keyboards (screen sharing, shared
  // keyboard tools) don't, and then the key does nothing at all.
  function isOneSided(shortcut) {
    const keys = parseKeys(shortcut);
    return keys.length === 1 && keys[0].right;
  }

  // A list of shortcut cards with an optional tester. The owner saves the
  // choice (`onSelect`, which resolves to the stored value) and forwards the
  // backend's `hotkey-probe` events while its tester is visible, if it has one.
  // `usualValue` (optional) marks the key the user had before this picker
  // opened and keeps its card in view, so switching back is one click.
  // `confirmOneSided`: a one-sided key picked here is kept only once it has
  // been seen working (in the tester, or `confirmFromUse` after a real
  // dictation). Otherwise, after CONFIRM_ONE_SIDED_MS or on `settle()`, the
  // previous key comes back, so a keyboard that can't tell the sides apart
  // never leaves the user with no working shortcut.
  function createPicker({ os, translate, onSelect, usualValue = "", confirmOneSided = false, showTester = true }) {
    const platform = normalizeOs(os);
    const root = document.createElement("div");
    root.className = "shortcut-picker";
    const list = document.createElement("div");
    list.className = "shortcut-options";
    list.setAttribute("role", "radiogroup");
    const more = document.createElement("div");
    more.className = "shortcut-options shortcut-options-more";
    more.setAttribute("role", "radiogroup");
    const moreToggle = document.createElement("button");
    moreToggle.type = "button";
    moreToggle.className = "link-btn shortcut-more-toggle";
    const tester = document.createElement("div");
    tester.className = "shortcut-tester";
    const caps = document.createElement("div");
    caps.className = "shortcut-test-keys";
    const status = document.createElement("div");
    status.className = "shortcut-test-status";
    status.setAttribute("aria-live", "polite");
    tester.append(caps, status);
    root.append(list, moreToggle, more);
    if (showTester) root.appendChild(tester);

    let current = "";
    let saving = false;
    let moreOpen = false;
    let unavailableKey = "";
    let idleTimer = null;
    let test = { phase: "idle", passed: false, held: false, down: [], idleHint: false };
    // The key to go back to while a one-sided pick is unconfirmed.
    let fallback = null;
    let fallbackTimer = null;
    // The one-sided key that was just put back, for the tester's message.
    let revertedFrom = "";

    function clearFallback() {
      fallback = null;
      if (fallbackTimer) window.clearTimeout(fallbackTimer);
      fallbackTimer = null;
    }

    async function revertUnconfirmed() {
      if (fallback === null) return;
      const back = fallback;
      const tried = current;
      clearFallback();
      saving = true;
      render();
      try {
        current = (await onSelect(back)) || back;
        resetTest();
        revertedFrom = tried;
      } catch (error) {
        console.error("Failed to restore the record shortcut:", error);
      } finally {
        saving = false;
        render();
      }
    }

    function resetTest() {
      if (!showTester) return;
      test = { phase: "idle", passed: false, held: false, down: [], idleHint: false };
      if (idleTimer) window.clearTimeout(idleTimer);
      idleTimer = window.setTimeout(() => {
        idleTimer = null;
        if (test.phase === "idle" && !test.down.length) {
          test.idleHint = true;
          renderTester();
        }
      }, IDLE_HINT_MS);
    }

    function card(option) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "shortcut-option";
      button.setAttribute("role", "radio");
      button.dataset.value = option.value;
      const keys = document.createElement("span");
      keys.className = "shortcut-option-keys";
      for (const cap of keycaps(option.value, platform, translate)) {
        const kbd = document.createElement("span");
        kbd.className = "kbd";
        kbd.textContent = cap;
        keys.appendChild(kbd);
      }
      if (option.recommended) {
        const tag = document.createElement("span");
        tag.className = "shortcut-option-tag";
        tag.textContent = translate("shortcut.recommended");
        keys.appendChild(tag);
      }
      if (usualValue && option.value === usualValue) {
        const tag = document.createElement("span");
        tag.className = "shortcut-option-tag shortcut-option-tag-usual";
        tag.textContent = translate("shortcut.usual");
        keys.appendChild(tag);
      }
      button.appendChild(keys);
      if (option.note) {
        const note = document.createElement("span");
        note.className = "shortcut-option-note";
        note.textContent = translate(`shortcut.notes.${option.note}`);
        button.appendChild(note);
      }
      button.addEventListener("click", () => void choose(option.value));
      return button;
    }

    async function choose(value) {
      if (saving || value === current) return;
      saving = true;
      revertedFrom = "";
      render();
      const previous = fallback ?? current;
      try {
        current = (await onSelect(value)) || value;
        resetTest();
        clearFallback();
        // Without the tester (no Accessibility) nothing could confirm it, and
        // no shortcut works anyway, so there is nothing to protect.
        if (confirmOneSided && previous && isOneSided(current) && !unavailableKey) {
          fallback = previous;
          fallbackTimer = window.setTimeout(() => void revertUnconfirmed(), CONFIRM_ONE_SIDED_MS);
        }
      } catch (error) {
        console.error("Failed to save the record shortcut:", error);
      } finally {
        saving = false;
        render();
      }
    }

    function renderTester() {
      if (!showTester) return;
      const downKeys = new Set(test.down);
      caps.replaceChildren(...parseKeys(current).map(({ key, right }) => {
        const kbd = document.createElement("span");
        kbd.className = "kbd shortcut-test-key";
        kbd.classList.toggle("down", downKeys.has(key));
        kbd.textContent = withSide(keyName(key, platform, true), right, translate);
        return kbd;
      }));
      // Without the permission no key can be heard, so showing the chosen
      // key's caps would make the warning read as being about that key.
      caps.hidden = !!unavailableKey;
      tester.classList.toggle("unavailable", !!unavailableKey);
      tester.classList.toggle("held", test.held);
      tester.classList.toggle("passed", test.passed);
      let key = `shortcut.test.${test.phase}`;
      if (unavailableKey) key = unavailableKey;
      else if (revertedFrom && test.phase === "idle") key = "shortcut.test.reverted";
      else if (test.phase === "idle" && test.idleHint) key = "shortcut.test.noKeys";
      status.textContent = translate(key, {
        keys: label(current, platform, translate),
        tried: label(revertedFrom, platform, translate),
      });
    }

    function render() {
      const entries = options(platform, current);
      const inView = (option) => !option.more || option.value === current || option.value === usualValue;
      const main = entries.filter(inView);
      const extra = entries.filter((option) => !inView(option));
      const signature = `${main.map((option) => option.value).join("|")}/${extra.map((option) => option.value).join("|")}`;
      if (root.dataset.options !== signature) {
        root.dataset.options = signature;
        list.replaceChildren(...main.map(card));
        more.replaceChildren(...extra.map(card));
      }
      for (const button of root.querySelectorAll(".shortcut-option")) {
        const selected = button.dataset.value === current;
        button.classList.toggle("selected", selected);
        button.setAttribute("aria-checked", String(selected));
        button.disabled = saving;
      }
      moreToggle.hidden = !extra.length;
      more.hidden = !extra.length || !moreOpen;
      moreToggle.textContent = translate(moreOpen ? "shortcut.lessCombos" : "shortcut.moreCombos");
      moreToggle.setAttribute("aria-expanded", String(moreOpen));
      renderTester();
    }

    moreToggle.addEventListener("click", () => {
      moreOpen = !moreOpen;
      render();
    });

    return {
      element: root,
      setValue(value) {
        if (value && value !== current) {
          current = value;
          resetTest();
        }
        render();
      },
      // A reason the tester cannot hear the keys (an i18n key), or "".
      setUnavailable(reasonKey) {
        unavailableKey = reasonKey || "";
        renderTester();
      },
      // Rebuild the cards, e.g. after the UI language changed.
      refresh() {
        root.dataset.options = "";
        render();
      },
      restartTest() {
        resetTest();
        renderTester();
      },
      handleProbe(probe) {
        test = nextTestState(test, probe);
        if (test.down.length) test.idleHint = false;
        if (test.passed) clearFallback();
        renderTester();
      },
      // A dictation started with the saved shortcut, so the key works.
      confirmFromUse() {
        clearFallback();
      },
      // The picker is closing: an unconfirmed one-sided key goes back now.
      settle() {
        return revertUnconfirmed();
      },
      get unconfirmed() {
        return fallback !== null;
      },
    };
  }

  const api = { options, keycaps, label, parseKeys, nextTestState, isOneSided, createPicker };
  if (typeof window !== "undefined") window.TypeAloudShortcuts = api;
  if (typeof globalThis !== "undefined") globalThis.TypeAloudShortcuts = api;
})();
