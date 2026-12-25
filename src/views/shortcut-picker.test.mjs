import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const context = vm.createContext({});
vm.runInContext(readFileSync(new URL("./shortcut-picker.js", import.meta.url), "utf8"), context);
const shortcuts = context.TypeAloudShortcuts;
const translate = (key, vars) => (key === "shortcut.right" ? `Right ${vars.key}` : key);

test("each platform leads with its new-install default", () => {
  // Must match settings.rs new_install_shortcut.
  assert.equal(shortcuts.options("macos")[0].value, "RightMeta");
  assert.equal(shortcuts.options("windows")[0].value, "Ctrl+Meta");
  assert.equal(shortcuts.options("linux")[0].value, "Ctrl+Shift");
  for (const os of ["macos", "windows", "linux"]) {
    assert.deepEqual(shortcuts.options(os).filter((option) => option.recommended).length, 1);
  }
});

test("a saved shortcut outside the list stays visible as the current one", () => {
  const list = shortcuts.options("macos", "Ctrl+Shift+Alt");
  assert.equal(list[0].value, "Ctrl+Shift+Alt");
  assert.equal(list[0].note, "current");
  assert.equal(shortcuts.options("macos", "RightMeta").filter((option) => option.value === "RightMeta").length, 1);
});

test("keycaps and labels name the right-hand key and use platform words", () => {
  assert.deepEqual([...shortcuts.keycaps("RightAlt", "macos", translate)], ["Right ⌥"]);
  assert.deepEqual([...shortcuts.keycaps("Ctrl+Shift", "macos", translate)], ["⌃", "⇧"]);
  assert.deepEqual([...shortcuts.keycaps("Ctrl+Meta", "windows", translate)], ["Ctrl", "Win"]);
  assert.deepEqual([...shortcuts.keycaps("Ctrl+Meta", "linux", translate)], ["Ctrl", "Super"]);
  assert.equal(shortcuts.label("RightAlt", "macos", translate), "Right Option");
  assert.equal(shortcuts.label("Ctrl+Alt", "macos", translate), "Control + Option");
  assert.equal(shortcuts.label("RightCtrl", "windows", translate), "Right Ctrl");
  // Older spellings saved by previous versions still render.
  assert.deepEqual([...shortcuts.keycaps("control+option", "macos", translate)], ["⌃", "⌥"]);
});

test("the tester passes on the first held press and teaches the double tap", () => {
  let state = { phase: "idle", passed: false, held: false, down: [] };
  state = shortcuts.nextTestState(state, { held: false, down: ["alt"], action: null });
  assert.equal(state.passed, false);
  state = shortcuts.nextTestState(state, { held: true, down: ["alt"], action: "start" });
  assert.equal(state.phase, "held");
  assert.equal(state.passed, true);
  state = shortcuts.nextTestState(state, { held: false, down: [], action: "stop" });
  assert.equal(state.phase, "heldOk");
  state = shortcuts.nextTestState(state, { held: true, down: ["alt"], action: "start" });
  state = shortcuts.nextTestState(state, { held: true, down: ["alt"], action: "lock" });
  assert.equal(state.phase, "locked");
  state = shortcuts.nextTestState(state, { held: true, down: ["alt"], action: "stop" });
  assert.equal(state.phase, "done");
  // A quick tap later doesn't take the pass away.
  state = shortcuts.nextTestState(state, { held: false, down: [], action: "tap" });
  assert.equal(state.phase, "tooShort");
  assert.equal(state.passed, true);
});

test("only a single right-hand key needs to be seen working before it is kept", () => {
  const { isOneSided } = shortcuts;
  assert.equal(isOneSided("RightAlt"), true);
  assert.equal(isOneSided("RightMeta"), true);
  assert.equal(isOneSided("RightCtrl"), true);
  assert.equal(isOneSided("Ctrl+Meta"), false);
  assert.equal(isOneSided("Ctrl+Shift"), false);
  assert.equal(isOneSided(""), false);
});

function settingsShortcutHarness(shortcut) {
  const source = readFileSync(new URL("./settings.js", import.meta.url), "utf8");
  const functions = ["setupShortcutSync", "renderRecordShortcut", "saveRecordShortcut", "queueSettingsOperation"];
  function node() {
    const classes = new Set();
    const listeners = new Map();
    return {
      dataset: {}, attrs: {}, children: [], className: "",
      classList: { toggle: (name, on) => on ? classes.add(name) : classes.delete(name) },
      setAttribute(name, value) { this.attrs[name] = value; },
      replaceChildren(...children) { this.children = children; },
      append(...children) { this.children.push(...children); },
      appendChild(child) { this.append(child); },
      addEventListener(name, handler) { listeners.set(name, handler); },
      click() { if (!this.disabled) listeners.get("click")?.(); },
      querySelectorAll(selector) {
        return this.children.flatMap((child) => [
          ...(child.className.split(" ").includes(selector.slice(1)) ? [child] : []),
          ...child.querySelectorAll(selector),
        ]);
      },
    };
  }
  const host = node();
  const calls = [], statuses = [], timers = [], events = new Map();
  const sandbox = vm.createContext({
    currentSettings: { os: "windows", shortcut },
    shortcutPicker: null,
    shortcutSyncBound: false,
    window: { setTimeout: (...args) => timers.push(args), clearTimeout() {} },
    document: { getElementById: (id) => id === "shortcutPicker" ? host : null, createElement: node },
    translate,
    saveSettings() {},
    showSaveStatus: (...args) => statuses.push(args),
    console: { error() {} },
    ipc: {
      on: (name, handler) => events.set(name, handler),
      invoke: async (...args) => {
        calls.push(args);
        if (args[1] === "Ctrl+Alt") throw new Error("save failed");
        return args[1];
      },
    },
  });
  vm.runInContext(readFileSync(new URL("./shortcut-picker.js", import.meta.url), "utf8"), sandbox);
  for (const name of functions) {
    const match = source.match(new RegExp(`^(?:async )?function ${name}\\([\\s\\S]*?^}`, "m"));
    assert.ok(match, `${name} must exist`);
    vm.runInContext(match[0], sandbox);
  }
  sandbox.renderRecordShortcut();
  return { sandbox, host, calls, statuses, events, timers,
    card: (value) => host.querySelectorAll(".shortcut-option").find((button) => button.dataset.value === value) };
}

test("Settings shows selectable keycaps and more combinations without a tester", () => {
  const html = readFileSync(new URL("./main.html", import.meta.url), "utf8");
  assert.match(html, /id="shortcutPicker"[^>]*aria-labelledby="recordShortcutTitle"/);
  assert.doesNotMatch(html, /id="recordShortcutSelect"/);
  const { sandbox, host, card, events, timers } = settingsShortcutHarness("Ctrl+Shift+Alt");
  sandbox.setupShortcutSync();
  assert.equal(host.querySelectorAll(".shortcut-tester").length, 0);
  assert.equal(card("Ctrl+Shift+Alt").attrs["aria-checked"], "true");
  assert.deepEqual(card("Ctrl+Meta").querySelectorAll(".kbd").map((key) => key.textContent), ["Ctrl", "Win"]);
  assert.equal(card("Ctrl+Meta").querySelectorAll(".shortcut-option-tag")[0].textContent, "shortcut.recommended");
  const [more] = host.querySelectorAll(".shortcut-options-more");
  assert.equal(more.hidden, true);
  host.querySelectorAll(".shortcut-more-toggle")[0].click();
  assert.equal(more.hidden, false);
  assert.equal(more.children[0], card("Ctrl+Alt"));
  assert.deepEqual([...events.keys()], ["shortcut-updated"]);
  events.get("shortcut-updated")(null, { recordShortcut: "Ctrl+Shift" });
  assert.equal(card("Ctrl+Shift").attrs["aria-checked"], "true");
  assert.equal(card("Ctrl+Shift").querySelectorAll(".shortcut-option-note")[0].textContent, "shortcut.notes.ctrlShiftWindows");
  assert.deepEqual(timers, []);
});

test("Settings saves a clicked card, with no right-hand confirmation or rollback timer", async () => {
  const { sandbox, host, card, calls, statuses, timers } = settingsShortcutHarness("Ctrl+Meta");
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  let finishPreviousSave;
  sandbox.saveSettings.pending = new Promise((resolve) => { finishPreviousSave = resolve; });
  card("RightCtrl").click();
  assert.equal(card("RightCtrl").disabled, true);
  assert.deepEqual(calls, []);
  finishPreviousSave();
  await settle();
  assert.equal(card("RightCtrl").attrs["aria-checked"], "true");
  assert.equal(card("RightCtrl").disabled, false);
  host.querySelectorAll(".shortcut-more-toggle")[0].click();
  card("Ctrl+Alt").click();
  await settle();
  assert.equal(card("RightCtrl").attrs["aria-checked"], "true", "a failed save leaves the stored card selected");
  assert.equal(card("Ctrl+Alt").disabled, false);
  assert.deepEqual(calls, [["set-record-shortcut", "RightCtrl"], ["set-record-shortcut", "Ctrl+Alt"]]);
  assert.deepEqual(statuses, [["ok", "settings.saved"], ["error", "settings.saveError"]]);
  assert.deepEqual(timers, []);
});

test("golden outputs for macos and windows options, keycaps, and labels", () => {
  assert.deepEqual(
    JSON.parse(JSON.stringify(shortcuts.options("macos"))),
    [
      { value: "RightMeta", recommended: true, note: "rightMeta" },
      { value: "RightAlt", note: "rightAlt" },
      { value: "Ctrl+Shift", note: "ctrlShift" },
      { value: "Ctrl+Alt", more: true },
      { value: "Ctrl+Meta", more: true },
      { value: "Alt+Meta", more: true },
    ]
  );
  assert.deepEqual(
    JSON.parse(JSON.stringify(shortcuts.options("macos", "Ctrl+Shift+Alt"))),
    [
      { value: "Ctrl+Shift+Alt", note: "current" },
      { value: "RightMeta", recommended: true, note: "rightMeta" },
      { value: "RightAlt", note: "rightAlt" },
      { value: "Ctrl+Shift", note: "ctrlShift" },
      { value: "Ctrl+Alt", more: true },
      { value: "Ctrl+Meta", more: true },
      { value: "Alt+Meta", more: true },
    ]
  );
  assert.deepEqual(
    JSON.parse(JSON.stringify(shortcuts.options("windows"))),
    [
      { value: "Ctrl+Meta", recommended: true, note: "ctrlWin" },
      { value: "RightCtrl", note: "rightCtrl" },
      { value: "Ctrl+Shift", note: "ctrlShiftWindows" },
      { value: "Ctrl+Alt", more: true, note: "ctrlAltWindows" },
    ]
  );
  assert.deepEqual(
    JSON.parse(JSON.stringify(shortcuts.options("windows", "Ctrl+Shift+Alt"))),
    [
      { value: "Ctrl+Shift+Alt", note: "current" },
      { value: "Ctrl+Meta", recommended: true, note: "ctrlWin" },
      { value: "RightCtrl", note: "rightCtrl" },
      { value: "Ctrl+Shift", note: "ctrlShiftWindows" },
      { value: "Ctrl+Alt", more: true, note: "ctrlAltWindows" },
    ]
  );

  const macosGolden = {
    "RightMeta": { caps: ["Right ⌘"], label: "Right Command" },
    "RightAlt": { caps: ["Right ⌥"], label: "Right Option" },
    "RightCtrl": { caps: ["Right ⌃"], label: "Right Control" },
    "Ctrl+Shift": { caps: ["⌃", "⇧"], label: "Control + Shift" },
    "Ctrl+Alt": { caps: ["⌃", "⌥"], label: "Control + Option" },
    "Ctrl+Meta": { caps: ["⌃", "⌘"], label: "Control + Command" },
    "Alt+Meta": { caps: ["⌥", "⌘"], label: "Option + Command" },
    "Shift+Alt": { caps: ["⇧", "⌥"], label: "Shift + Option" },
    "Shift+Meta": { caps: ["⇧", "⌘"], label: "Shift + Command" },
    "Ctrl+Shift+Alt": { caps: ["⌃", "⇧", "⌥"], label: "Control + Shift + Option" },
    "Ctrl+Shift+Meta": { caps: ["⌃", "⇧", "⌘"], label: "Control + Shift + Command" },
  };
  for (const [shortcut, expected] of Object.entries(macosGolden)) {
    assert.deepEqual([...shortcuts.keycaps(shortcut, "macos", translate)], expected.caps, `macos keycaps: ${shortcut}`);
    assert.equal(shortcuts.label(shortcut, "macos", translate), expected.label, `macos label: ${shortcut}`);
  }

  const windowsGolden = {
    "Ctrl+Meta": { caps: ["Ctrl", "Win"], label: "Ctrl + Win" },
    "RightCtrl": { caps: ["Right Ctrl"], label: "Right Ctrl" },
    "RightAlt": { caps: ["Right Alt"], label: "Right Alt" },
    "RightMeta": { caps: ["Right Win"], label: "Right Win" },
    "Ctrl+Shift": { caps: ["Ctrl", "Shift"], label: "Ctrl + Shift" },
    "Ctrl+Alt": { caps: ["Ctrl", "Alt"], label: "Ctrl + Alt" },
    "Alt+Meta": { caps: ["Alt", "Win"], label: "Alt + Win" },
    "Shift+Alt": { caps: ["Shift", "Alt"], label: "Shift + Alt" },
    "Shift+Meta": { caps: ["Shift", "Win"], label: "Shift + Win" },
    "Ctrl+Shift+Alt": { caps: ["Ctrl", "Shift", "Alt"], label: "Ctrl + Shift + Alt" },
    "Ctrl+Shift+Meta": { caps: ["Ctrl", "Shift", "Win"], label: "Ctrl + Shift + Win" },
  };
  for (const [shortcut, expected] of Object.entries(windowsGolden)) {
    assert.deepEqual([...shortcuts.keycaps(shortcut, "windows", translate)], expected.caps, `windows keycaps: ${shortcut}`);
    assert.equal(shortcuts.label(shortcut, "windows", translate), expected.label, `windows label: ${shortcut}`);
  }
});
