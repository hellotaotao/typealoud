import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const linuxInputSource = readFileSync(new URL("./linux-input.js", import.meta.url), "utf8");
const shortcutPickerSource = readFileSync(new URL("./shortcut-picker.js", import.meta.url), "utf8");
const mainSource = readFileSync(new URL("./main.js", import.meta.url), "utf8");
const settingsSource = readFileSync(new URL("./settings.js", import.meta.url), "utf8");
const inputPromptSource = readFileSync(new URL("./input-prompt.js", import.meta.url), "utf8");
const i18nSource = readFileSync(new URL("./i18n.js", import.meta.url), "utf8");

function makeNode(tag = "div") {
  const classes = new Set();
  const listeners = new Map();
  return {
    tagName: tag.toUpperCase(),
    className: "",
    textContent: "",
    hidden: false,
    disabled: false,
    dataset: {},
    attrs: {},
    children: [],
    classList: {
      toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)),
      has: (name) => classes.has(name),
    },
    setAttribute(name, value) {
      this.attrs[name] = String(value);
    },
    getAttribute(name) {
      return this.attrs[name] ?? null;
    },
    append(...nodes) {
      this.children.push(...nodes);
    },
    appendChild(node) {
      this.children.push(node);
      return node;
    },
    replaceChildren(...nodes) {
      this.children = nodes;
    },
    addEventListener(name, handler) {
      listeners.set(name, handler);
    },
    click() {
      if (!this.disabled) listeners.get("click")?.();
    },
    querySelectorAll(selector) {
      const cls = selector.startsWith(".") ? selector.slice(1) : null;
      return this.children.flatMap((child) => {
        if (!child || typeof child !== "object") return [];
        const match = cls ? String(child.className || "").split(/\s+/).includes(cls) : false;
        return [...(match ? [child] : []), ...child.querySelectorAll(selector)];
      });
    },
  };
}

function flatten(node) {
  if (!node || typeof node !== "object") return [];
  return [node, ...(node.children || []).flatMap(flatten)];
}

function linuxHarness({ timers } = {}) {
  const calls = [];
  const listeners = new Map();
  const errors = [];
  const scheduled = [];
  let nextTimerId = 1;
  const fakeSetTimeout = timers
    ? (fn, ms) => {
        const id = nextTimerId++;
        scheduled.push({ id, fn, ms, cleared: false });
        return id;
      }
    : setTimeout;
  const fakeClearTimeout = timers
    ? (id) => {
        const entry = scheduled.find((item) => item.id === id);
        if (entry) entry.cleared = true;
      }
    : clearTimeout;

  const sandbox = vm.createContext({
    window: {},
    document: { createElement: makeNode },
    console: { error: (...args) => errors.push(args) },
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
  });
  vm.runInContext(linuxInputSource, sandbox);
  // Running the script twice must stay idempotent.
  vm.runInContext(linuxInputSource, sandbox);

  let invokeHandler = async () => null;
  const ipc = {
    on(channel, handler) {
      listeners.set(channel, handler);
    },
    async invoke(channel, ...args) {
      calls.push([channel, ...args]);
      return invokeHandler(channel, ...args);
    },
  };
  return {
    linux: sandbox.window.TypeAloudLinuxInput,
    globalLinux: sandbox.TypeAloudLinuxInput,
    ipc,
    calls,
    listeners,
    errors,
    scheduled,
    setInvoke: (fn) => {
      invokeHandler = fn;
    },
    emitStatus: (payload) => listeners.get("linux-input-status")?.(null, payload),
  };
}

function extractFunction(source, name) {
  const start = source.search(new RegExp(`^(?:async )?function ${name}\\(`, "m"));
  assert.notEqual(start, -1, `${name} not found`);
  const next = source.slice(start + 1).search(/\n(?:async )?function /);
  return next === -1 ? source.slice(start) : source.slice(start, start + 1 + next);
}

function extractMethod(source, name) {
  const start = source.indexOf(`  ${name}(`);
  assert.notEqual(start, -1, `${name} method not found`);
  const end = source.indexOf("\n  }", start);
  assert.notEqual(end, -1, `${name} method end not found`);
  return source.slice(start, end + 4);
}

test("off Linux, start() does nothing and status/labels stay null with ready() true", async () => {
  for (const os of ["macos", "windows", "", undefined]) {
    const h = linuxHarness();
    assert.equal(h.linux, h.globalLinux);
    let notified = 0;
    await h.linux.start(h.ipc, os, () => {
      notified += 1;
    });
    assert.deepEqual(h.calls, []);
    assert.equal(h.listeners.size, 0);
    assert.equal(notified, 0);
    assert.equal(h.linux.status(), null);
    assert.equal(h.linux.isWayland(), false);
    assert.equal(h.linux.isUnsupported(), false);
    assert.equal(h.linux.ready(), true);
    assert.equal(h.linux.shortcutLabel(), null);
    assert.equal(h.linux.shortcutCaps(), null);
  }
});

test("Linux X11 keeps labels null and reports ready without Wayland UI", async () => {
  const h = linuxHarness();
  const seen = [];
  h.setInvoke(async () => ({
    session: "x11",
    hotkey: "ready",
    hotkeyLabel: "",
    typing: "ready",
  }));
  await h.linux.start(h.ipc, "linux", (status) => seen.push(status));
  // Calling start() again only registers another onChange, without re-invoking.
  let secondCount = 0;
  await h.linux.start(h.ipc, "linux", () => {
    secondCount += 1;
  });
  assert.deepEqual(h.calls, [["get-linux-input-status"]]);
  assert.equal(seen.length, 1);
  assert.equal(secondCount, 0);
  assert.equal(h.linux.isWayland(), false);
  assert.equal(h.linux.isUnsupported(), false);
  assert.equal(h.linux.ready(), true);
  assert.equal(h.linux.shortcutLabel(), null);
  assert.equal(h.linux.shortcutCaps(), null);

  const panel = h.linux.createPanel({ ipc: h.ipc, translate: (k) => k, parts: ["hotkey", "typing"] });
  assert.equal(panel.element.children.length, 0);
});

test("Wayland status states, label splitting, panel buttons and safety timeout", async () => {
  const h = linuxHarness({ timers: true });
  h.setInvoke(async (channel) => {
    if (channel === "get-linux-input-status") {
      return { session: "wayland", hotkey: "pending", hotkeyLabel: "", typing: "not-granted" };
    }
    if (channel === "request-linux-hotkey") {
      return { session: "wayland", hotkey: "pending", hotkeyLabel: "", typing: "not-granted" };
    }
    if (channel === "request-linux-typing") {
      return { session: "wayland", hotkey: "ready", hotkeyLabel: "Super+Alt+Space", typing: "ready" };
    }
    return null;
  });

  const panel = h.linux.createPanel({ ipc: h.ipc, translate: (k) => k, parts: ["hotkey", "typing"] });
  await h.linux.start(h.ipc, "linux", () => panel.render());

  assert.equal(h.linux.isWayland(), true);
  assert.equal(h.linux.isUnsupported(), false);
  assert.equal(h.linux.ready(), false);
  assert.equal(h.linux.shortcutLabel(), "Ctrl+Shift+Space");
  assert.deepEqual([...h.linux.shortcutCaps()], ["Ctrl", "Shift", "Space"]);

  // Pending hotkey + not-granted typing.
  let buttons = flatten(panel.element).filter((n) => n.tagName === "BUTTON");
  assert.deepEqual(buttons.map((b) => b.textContent), ["linuxInput.allowHotkey", "linuxInput.allowTyping"]);
  assert.deepEqual(buttons.map((b) => b.disabled), [false, false]);

  // Clicking allowHotkey disables it with "waiting" until status leaves "pending" or 5s timeout fires.
  buttons[0].click();
  // Clicking again while waiting must not send a second request.
  buttons[0].click();
  await new Promise(setImmediate);
  assert.deepEqual(
    h.calls.filter(([cmd]) => cmd === "request-linux-hotkey"),
    [["request-linux-hotkey"]]
  );
  buttons = flatten(panel.element).filter((n) => n.tagName === "BUTTON");
  assert.equal(buttons[0].textContent, "linuxInput.waiting");
  assert.equal(buttons[0].disabled, true);
  assert.equal(h.scheduled[0].ms, 5000);
  assert.equal(h.scheduled[0].cleared, false);

  // 5s safety timeout re-enables the button if no non-pending event arrived.
  h.scheduled[0].fn();
  buttons = flatten(panel.element).filter((n) => n.tagName === "BUTTON");
  assert.equal(buttons[0].textContent, "linuxInput.allowHotkey");
  assert.equal(buttons[0].disabled, false);

  // Declined hotkey -> tryAgain button, then event transitions to ready.
  h.emitStatus({ session: "wayland", hotkey: "declined", hotkeyLabel: "", typing: "not-granted" });
  buttons = flatten(panel.element).filter((n) => n.tagName === "BUTTON");
  assert.equal(buttons[0].textContent, "linuxInput.tryAgain");
  assert.ok(flatten(panel.element).some((n) => n.textContent === "linuxInput.hotkeyDeclined"));

  // Typing button sends request-linux-typing once and updates to ready + reauthorize link.
  buttons[1].click();
  await new Promise(setImmediate);
  assert.deepEqual(
    h.calls.filter(([cmd]) => cmd === "request-linux-typing"),
    [["request-linux-typing"]]
  );
  assert.equal(h.linux.ready(), true);
  assert.equal(h.linux.shortcutLabel(), "Super+Alt+Space");
  assert.deepEqual([...h.linux.shortcutCaps()], ["Super", "Alt", "Space"]);
  buttons = flatten(panel.element).filter((n) => n.tagName === "BUTTON");
  assert.deepEqual(buttons.map((b) => b.textContent), ["linuxInput.reauthorize"]);

  // Long or empty-part labels fall back to a single cap.
  h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: "XF86AudioRecord", typing: "ready" });
  assert.deepEqual([...h.linux.shortcutCaps()], ["XF86AudioRecord"]);
  h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: "Ctrl+", typing: "ready" });
  assert.deepEqual([...h.linux.shortcutCaps()], ["Ctrl+"]);

  // Wayland unsupported shows only the unsupported message.
  h.emitStatus({ session: "wayland-unsupported", hotkey: "unavailable", hotkeyLabel: "", typing: "unavailable" });
  assert.equal(h.linux.isWayland(), true);
  assert.equal(h.linux.isUnsupported(), true);
  assert.equal(h.linux.ready(), false);
  assert.equal(panel.element.children.length, 1);
  assert.equal(panel.element.children[0].textContent, "linuxInput.unsupported");
});

test("shortcutLabel normalizes GNOME portal tag descriptions and leaves unparseable labels as-is", async () => {
  const h = linuxHarness();
  h.setInvoke(async () => ({ session: "wayland", hotkey: "ready", hotkeyLabel: "", typing: "ready" }));
  await h.linux.start(h.ipc, "linux", () => {});

  const cases = [
    ["Press <Shift><Control>space", "Ctrl+Shift+Space", ["Ctrl", "Shift", "Space"]],
    ["按<Shift><Control>space键", "Ctrl+Shift+Space", ["Ctrl", "Shift", "Space"]],
    ["<Shift><Control>spaceを押す", "Ctrl+Shift+Space", ["Ctrl", "Shift", "Space"]],
    ["<Primary><Alt>r", "Ctrl+Alt+R", ["Ctrl", "Alt", "R"]],
    ["<Super>Page_Up", "Super+Page Up", ["Super", "Page Up"]],
    ["<mod4><mod1>Return", "Alt+Super+Enter", ["Alt", "Super", "Enter"]],
    ["<meta><ctrl>Escape", "Ctrl+Super+Esc", ["Ctrl", "Super", "Esc"]],
    ["<control>F9", "Ctrl+F9", ["Ctrl", "F9"]],
    ["<shift>XF86AudioRecord", "Shift+XF86AudioRecord", ["Shift+XF86AudioRecord"]],
    ["Press <Hyper><Control>space", "Press <Hyper><Control>space", ["Press <Hyper><Control>space"]],
    ["Press <Shift><Control>", "Press <Shift><Control>", ["Press <Shift><Control>"]],
    ["<Shift><Control> ", "<Shift><Control>", ["<Shift><Control>"]],
    ["<Control>+", "<Control>+", ["<Control>+"]],
    ["Super+Alt+Space", "Super+Alt+Space", ["Super", "Alt", "Space"]],
    ["XF86AudioRecord", "XF86AudioRecord", ["XF86AudioRecord"]],
    ["Ctrl+", "Ctrl+", ["Ctrl+"]],
  ];

  for (const [raw, expectedLabel, expectedCaps] of cases) {
    h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: raw, typing: "ready" });
    assert.equal(h.linux.shortcutLabel(), expectedLabel, `label for ${JSON.stringify(raw)}`);
    assert.deepEqual([...h.linux.shortcutCaps()], expectedCaps, `caps for ${JSON.stringify(raw)}`);
  }
});

test("a late initial answer does not overwrite a newer event, and rejections log to console.error", async () => {
  const h = linuxHarness();
  let resolveInitial;
  h.setInvoke((channel) => {
    if (channel === "get-linux-input-status") {
      return new Promise((resolve) => {
        resolveInitial = resolve;
      });
    }
    return Promise.reject(new Error("portal failed"));
  });

  const starting = h.linux.start(h.ipc, "linux", () => {});
  h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: "Ctrl+Alt+Space", typing: "ready" });
  resolveInitial({ session: "wayland", hotkey: "pending", hotkeyLabel: "", typing: "not-granted" });
  await starting;

  assert.equal(h.linux.status().hotkey, "ready");
  assert.equal(h.linux.shortcutLabel(), "Ctrl+Alt+Space");

  const panel = h.linux.createPanel({ ipc: h.ipc, translate: (k) => k, parts: ["typing"] });
  h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: "Ctrl+Alt+Space", typing: "not-granted" });
  const btn = flatten(panel.element).find((n) => n.tagName === "BUTTON");
  btn.click();
  await new Promise(setImmediate);
  assert.equal(h.errors.length, 1);
  assert.equal(flatten(panel.element).find((n) => n.tagName === "BUTTON").disabled, false);
});

test("main.js, settings.js and input-prompt.js keep the old path off Linux and use Linux input on Wayland", () => {
  // Non-Linux paths must never invoke linux commands or request linuxInput.* strings.
  for (const os of ["macos", "windows"]) {
    const requestedKeys = [];
    const mainTitle = { textContent: "" };
    const mainLead = { textContent: "" };
    const obHost = makeNode();
    const obPage = {
      querySelector: (sel) => (sel === "h1" ? mainTitle : sel === ".ob-lead" ? mainLead : null),
    };
    let pickerCreated = 0;
    const mainContext = vm.createContext({
      cachedSettings: { os, shortcut: "Ctrl+Shift" },
      obShortcutPicker: null,
      t: (key, vars) => {
        requestedKeys.push(key);
        assert.ok(!key.startsWith("linuxInput."), `non-Linux main requested ${key}`);
        return key === "shortcut.right" ? `Right ${vars.key}` : key;
      },
      document: {
        getElementById: (id) => (id === "obShortcutPicker" ? obHost : null),
        querySelector: (sel) => (sel.includes("shortcut") ? obPage : null),
        createElement: makeNode,
      },
      ipc: {
        invoke: async (cmd) => {
          assert.ok(!cmd.includes("linux"), `non-Linux invoked ${cmd}`);
        },
        on() {},
      },
      window: {
        TypeAloudLinuxInput: {
          isWayland: () => assert.fail("non-Linux must not query Wayland"),
          shortcutCaps: () => assert.fail("non-Linux must not query shortcutCaps"),
          createPanel: () => assert.fail("non-Linux must not create Linux panel"),
        },
        TypeAloudShortcuts: {
          keycaps: (s, platform, tr) => [s, platform, tr("shortcut.recommended")],
          createPicker: (opts) => {
            pickerCreated += 1;
            const el = makeNode();
            el.className = "shortcut-picker";
            return { element: el, setValue(v) { this.value = v; } };
          },
        },
      },
      renderObKeycaps() {},
      renderObFooter() {},
    });
    vm.runInContext(extractFunction(mainSource, "shortcutKeycaps"), mainContext);
    vm.runInContext(extractFunction(mainSource, "renderObShortcut"), mainContext);
    assert.deepEqual(mainContext.shortcutKeycaps("Ctrl+Shift"), ["Ctrl+Shift", os, "shortcut.recommended"]);
    mainContext.renderObShortcut();
    assert.equal(pickerCreated, 1);
    assert.equal(obHost.children[0].className, "shortcut-picker");
    assert.equal(requestedKeys.some((k) => k.startsWith("linuxInput.")), false);

    // settings.js renderRecordShortcut
    const settingsHost = makeNode();
    let settingsPickers = 0;
    const settingsContext = vm.createContext({
      currentSettings: { os, shortcut: "Ctrl+Shift" },
      shortcutPicker: null,
      translate: (key) => {
        assert.ok(!key.startsWith("linuxInput."), `non-Linux settings requested ${key}`);
        return key;
      },
      saveRecordShortcut() {},
      document: { getElementById: (id) => (id === "shortcutPicker" ? settingsHost : null), createElement: makeNode },
      ipc: { invoke: async (cmd) => assert.ok(!cmd.includes("linux")) },
      window: {
        TypeAloudLinuxInput: {
          isWayland: () => assert.fail("non-Linux settings must not query Wayland"),
          createPanel: () => assert.fail("non-Linux settings must not create Linux panel"),
        },
        TypeAloudShortcuts: {
          createPicker: () => {
            settingsPickers += 1;
            const el = makeNode();
            el.className = "shortcut-picker";
            return { element: el, setValue() {} };
          },
        },
      },
    });
    vm.runInContext(extractFunction(settingsSource, "renderRecordShortcut"), settingsContext);
    settingsContext.renderRecordShortcut();
    assert.equal(settingsPickers, 1);
    assert.equal(settingsHost.children[0].className, "shortcut-picker");

    // input-prompt.js formatShortcutLabel
    const promptContext = vm.createContext({
      t: (key) => {
        assert.ok(!key.startsWith("linuxInput."), `non-Linux prompt requested ${key}`);
        return key;
      },
      window: {
        TypeAloudLinuxInput: {
          shortcutLabel: () => assert.fail("non-Linux prompt must not query shortcutLabel"),
        },
      },
    });
    vm.runInContext(shortcutPickerSource, promptContext);
    vm.runInContext(`var cls = class { constructor() { this.osName = ${JSON.stringify(os)}; } ${extractMethod(inputPromptSource, "formatShortcutLabel")} };`, promptContext);
    const promptInstance = new promptContext.cls();
    assert.equal(
      promptInstance.formatShortcutLabel("Ctrl+Shift"),
      os === "macos" ? "Control\u00a0+\u00a0Shift" : "Ctrl\u00a0+\u00a0Shift"
    );
  }

  // Wayland paths use the Linux panel and shortcutLabel/shortcutCaps.
  const h = linuxHarness();
  h.setInvoke(async () => ({ session: "wayland", hotkey: "ready", hotkeyLabel: "Ctrl+Shift+Space", typing: "not-granted" }));

  const obHost = makeNode();
  const titleNode = { textContent: "" };
  const leadNode = { textContent: "" };
  const obPage = { querySelector: (sel) => (sel === "h1" ? titleNode : sel === ".ob-lead" ? leadNode : null) };
  const waylandMain = vm.createContext({
    cachedSettings: { os: "linux", shortcut: "Ctrl+Shift" },
    obShortcutPicker: null,
    t: (k) => k,
    document: {
      getElementById: (id) => (id === "obShortcutPicker" ? obHost : null),
      querySelector: (sel) => (sel.includes("shortcut") ? obPage : null),
      createElement: makeNode,
    },
    ipc: h.ipc,
    window: {
      TypeAloudLinuxInput: h.linux,
      TypeAloudShortcuts: {
        keycaps: () => ["Ctrl", "Shift"],
        createPicker: () => {
          const el = makeNode();
          el.className = "shortcut-picker";
          return { element: el, setValue() {} };
        },
      },
    },
    renderObKeycaps() {},
    renderObFooter() {},
  });
  vm.runInContext(extractFunction(mainSource, "shortcutKeycaps"), waylandMain);
  vm.runInContext(extractFunction(mainSource, "renderObShortcut"), waylandMain);

  // Before status arrives, old picker may be drawn; once Wayland status arrives, it is replaced.
  waylandMain.renderObShortcut();
  assert.equal(obHost.children[0].className, "shortcut-picker");
  return h.linux.start(h.ipc, "linux", () => {}).then(() => {
    assert.deepEqual([...waylandMain.shortcutKeycaps("Ctrl+Shift")], ["Ctrl", "Shift", "Space"]);
    waylandMain.renderObShortcut();
    assert.equal(obHost.children[0].className, "linux-input-panel");
    assert.equal(titleNode.textContent, "linuxInput.obTitle");
    assert.equal(leadNode.textContent, "linuxInput.obLead");
    assert.deepEqual(
      obHost.children[0].children.map((c) => c.getAttribute("data-linux-part")),
      ["hotkey", "typing"]
    );

    const settingsHost = makeNode();
    const waylandSettings = vm.createContext({
      currentSettings: { os: "linux", shortcut: "Ctrl+Shift" },
      shortcutPicker: null,
      translate: (k) => k,
      saveRecordShortcut() {},
      document: { getElementById: (id) => (id === "shortcutPicker" ? settingsHost : null), createElement: makeNode },
      ipc: h.ipc,
      window: {
        TypeAloudLinuxInput: h.linux,
        TypeAloudShortcuts: {
          createPicker: () => assert.fail("Wayland settings must not create picker"),
        },
      },
    });
    vm.runInContext(extractFunction(settingsSource, "renderRecordShortcut"), waylandSettings);
    waylandSettings.renderRecordShortcut();
    assert.equal(settingsHost.children[0].className, "linux-input-panel");
    assert.deepEqual(
      settingsHost.children[0].children.map((c) => c.getAttribute("data-linux-part")),
      ["hotkey"]
    );

    const waylandPrompt = vm.createContext({
      t: (k) => k,
      window: { TypeAloudLinuxInput: h.linux },
    });
    vm.runInContext(shortcutPickerSource, waylandPrompt);
    vm.runInContext(`var cls = class { constructor() { this.osName = "linux"; } ${extractMethod(inputPromptSource, "formatShortcutLabel")} };`, waylandPrompt);
    const instance = new waylandPrompt.cls();
    assert.equal(instance.formatShortcutLabel("Ctrl+Shift"), "Ctrl\u00a0+\u00a0Shift\u00a0+\u00a0Space");
  });
});

test("every linuxInput i18n key exists in both English and Chinese", () => {
  // Read translations directly from i18n.js so we verify parity across locales.
  const match = i18nSource.match(/const translations = (\{[\s\S]*?\n  \});/);
  assert.ok(match, "translations object not found in i18n.js");
  const translations = vm.runInContext(`(${match[1]})`, vm.createContext({}));
  const enKeys = Object.keys(translations.en.linuxInput).sort();
  const zhKeys = Object.keys(translations.zh.linuxInput).sort();
  assert.ok(enKeys.length > 0);
  assert.deepEqual(zhKeys, enKeys);
  for (const key of enKeys) {
    assert.equal(typeof translations.en.linuxInput[key], "string");
    assert.equal(typeof translations.zh.linuxInput[key], "string");
    assert.ok(translations.en.linuxInput[key].length > 0, `empty en.linuxInput.${key}`);
    assert.ok(translations.zh.linuxInput[key].length > 0, `empty zh.linuxInput.${key}`);
  }
});

test("renderReadiness, renderObFinal and settings typing row handle Wayland and unsupported sessions", async () => {
  const h = linuxHarness();
  let status = { session: "wayland", hotkey: "pending", hotkeyLabel: "", typing: "not-granted" };
  h.setInvoke(async (channel) => {
    if (channel === "get-linux-input-status") return status;
    if (channel === "request-linux-hotkey") return { ...status, hotkey: "ready", hotkeyLabel: "Ctrl+Shift+Space" };
    if (channel === "request-linux-typing") return { ...status, typing: "ready" };
    return null;
  });
  await h.linux.start(h.ipc, "linux", () => {});

  // Readiness card adds shortcut + typing pills on Wayland, and unsupported paragraph when unsupported.
  const card = makeNode();
  const readinessCtx = vm.createContext({
    cachedSettings: { os: "linux", provider: "openrouter", shortcut: "Ctrl+Shift" },
    window: { TypeAloudLinuxInput: h.linux },
    document: { getElementById: (id) => (id === "readiness-card" ? card : null), createElement: makeNode },
    t: (k) => k,
    makeIcon: (name) => ({ ...makeNode("span"), textContent: name }),
    keycapRow: () => makeNode("span"),
    buildPill: (opts) => {
      const n = makeNode("button");
      n.className = `pill ${opts.ok ? "ok" : "warn"}`;
      n.textContent = opts.label;
      n.addEventListener("click", opts.onFix);
      return n;
    },
    obDownloadLabel: () => "",
    engineAvailability: new Map(),
    selectedEngineValue: () => "openrouter",
    openSettings() {},
    startAccessibilityFlow() {},
    buildAxGuide: () => makeNode(),
    renderEngineCard() {},
    ipc: h.ipc,
  });
  vm.runInContext(extractFunction(mainSource, "renderReadiness"), readinessCtx);
  readinessCtx.renderReadiness({ hasKey: true, micOk: true, axOk: true, recordShortcut: "Ctrl+Shift" });
  assert.equal(card.classList.has("compact"), false);
  const pillLabels = flatten(card).filter((n) => n.className.startsWith("pill ")).map((n) => n.textContent);
  assert.deepEqual(pillLabels, ["readiness.apiKey", "readiness.microphone", "readiness.accessibility", "linuxInput.shortcutPill", "linuxInput.typingPill"]);

  // Unsupported session replaces the two Linux pills with the unsupported paragraph.
  h.emitStatus({ session: "wayland-unsupported", hotkey: "unavailable", hotkeyLabel: "", typing: "unavailable" });
  readinessCtx.renderReadiness({ hasKey: true, micOk: true, axOk: true, recordShortcut: "Ctrl+Shift" });
  assert.ok(flatten(card).some((n) => n.className === "linux-input-unsupported" && n.textContent === "linuxInput.unsupported"));
  const unsupportedPills = flatten(card).filter((n) => n.className.startsWith("pill ")).map((n) => n.textContent);
  assert.deepEqual(unsupportedPills, ["readiness.apiKey", "readiness.microphone", "readiness.accessibility"]);

  // renderObFinal adds shortcut and typing steps so practice box waits until both are ready.
  const finalNodes = Object.fromEntries(
    ["obTryTitle", "obTryLead", "obFinalIcon", "obTryBox", "obTryFeedbackSlot", "obChecklist", "obHistoryHint", "obReadySummary"]
      .map((id) => [id, makeNode()])
  );
  const finalCtx = vm.createContext({
    onboardingVisible: () => true,
    obCurrent: "practice",
    obTryFocused: false,
    obPracticeAttempt: null,
    obPracticePassed: false,
    obEngineState: () => ({ ready: true }),
    obSteps: () => ["engine", "microphone", "shortcut", "practice"],
    obAxGranted: true,
    obMicState: "granted",
    cachedSettings: { os: "linux", provider: "openrouter" },
    window: { TypeAloudLinuxInput: h.linux },
    document: { getElementById: (id) => finalNodes[id] || null, querySelector: () => null, createElement: makeNode },
    makeIcon: (name) => ({ ...makeNode("span"), textContent: name }),
    t: (k) => k,
    renderObPracticeFeedback() {},
  });
  vm.runInContext(`${extractFunction(mainSource, "renderObReadySummary")}\n${extractFunction(mainSource, "obSetupItems")}\n${extractFunction(mainSource, "renderObFinal")}`, finalCtx);
  finalCtx.renderObFinal();
  assert.equal(finalNodes.obTryBox.hidden, true);
  assert.ok(flatten(finalNodes.obChecklist).some((n) => n.textContent === "linuxInput.unsupported"));

  h.emitStatus({ session: "wayland", hotkey: "ready", hotkeyLabel: "Ctrl+Shift+Space", typing: "ready" });
  finalCtx.renderObFinal();
  assert.equal(finalNodes.obTryBox.hidden, false);

  // Settings automatic typing row is inserted once after accessibility row on Wayland.
  const axRow = makeNode();
  axRow.after = (el) => {
    axRow.inserted = el;
  };
  const axStatus = { closest: () => axRow };
  let typingRow = null;
  const settingsCtx = vm.createContext({
    currentSettings: { os: "linux" },
    linuxTypingPanel: null,
    translate: (k) => k,
    ipc: h.ipc,
    window: { TypeAloudLinuxInput: h.linux },
    document: {
      getElementById: (id) => (id === "accessibilityStatus" ? axStatus : id === "linuxTypingSettingItem" ? typingRow : null),
      createElement: (tag) => {
        const node = makeNode(tag);
        node.querySelector = (sel) => {
          const cls = sel.slice(1);
          return flatten(node).find((child) => String(child.className || "").split(/\s+/).includes(cls)) || null;
        };
        return node;
      },
    },
  });
  vm.runInContext(extractFunction(settingsSource, "renderLinuxTypingSetting"), settingsCtx);
  settingsCtx.renderLinuxTypingSetting();
  typingRow = axRow.inserted;
  assert.ok(typingRow, "typing row must be inserted after accessibility row");
  assert.equal(typingRow.id, "linuxTypingSettingItem");
  settingsCtx.renderLinuxTypingSetting();
  assert.equal(axRow.inserted, typingRow, "typing row must only be inserted once");
});
