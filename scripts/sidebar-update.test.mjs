import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const main = readFileSync(new URL("../src/views/main.js", import.meta.url), "utf8");
const updater = main.slice(main.indexOf("let updateStatus ="), main.indexOf("const engineAvailability ="));

async function sidebar({ initial = { state: "upToDate" }, check, getStatus = () => initial } = {}) {
  let click;
  let emit;
  const calls = [];
  const row = {
    classList: { toggle() {} },
    setAttribute() {},
    addEventListener(_event, handle) { click = handle; },
  };
  const action = { textContent: "" };
  const context = vm.createContext({
    document: {
      getElementById: (id) => ({ sidebarVersion: row, sidebarVersionAction: action })[id],
    },
    t: (key) => key,
    console: { warn() {}, error() {} },
    showPage: (...args) => { calls.push(["navigate", ...args]); },
    showNotification() {},
    ipc: {
      on(_event, handle) { emit = (status) => handle(null, status); },
      async invoke(command) {
        if (command === "get-update-status") return getStatus();
        calls.push(command);
        if (command === "check-for-updates") return check();
      },
    },
  });
  vm.runInContext(updater + "\nsetupUpdateAffordances();", context);
  await new Promise(setImmediate);
  return { row, action, calls, emit, click: () => click() };
}

test("sidebar checks in place, shows the result, and can check again", async () => {
  const ui = await sidebar({ check: async () => ({ state: "upToDate" }) });
  assert.equal(ui.action.textContent, "update.checkShort");
  const pending = ui.click();
  assert.equal(ui.action.textContent, "update.checkingShort");
  await ui.click();
  await pending;
  assert.deepEqual(ui.calls, ["check-for-updates"]);
  assert.equal(ui.action.textContent, "update.upToDateShort");

  await ui.click();
  assert.deepEqual(ui.calls, ["check-for-updates", "check-for-updates"]);
});

test("sidebar follows download progress and waits for a separate restart click", async () => {
  const result = Promise.withResolvers();
  const ui = await sidebar({ check: () => result.promise });
  const pending = ui.click();
  ui.emit({ state: "downloading", version: "1.25.0" });
  assert.equal(ui.action.textContent, "update.downloadingShort");
  await ui.click();
  assert.deepEqual(ui.calls, ["check-for-updates"]);

  result.resolve({ state: "ready", version: "1.25.0" });
  await pending;
  assert.equal(ui.action.textContent, "update.restartShort");
  assert.deepEqual(ui.calls, ["check-for-updates"]);
  await ui.click();
  assert.deepEqual(ui.calls, ["check-for-updates", "install-update-and-restart"]);
});

test("sidebar shows a retry for both updater and IPC failures", async () => {
  let attempts = 0;
  const ui = await sidebar({
    check: async () => {
      if (++attempts === 1) return { state: "error", message: "offline" };
      if (attempts === 2) throw new Error("IPC failed");
      return { state: "upToDate" };
    },
  });
  for (let i = 0; i < 2; i++) {
    await ui.click();
    assert.equal(ui.action.textContent, "update.retryShort");
  }
  await ui.click();
  assert.equal(ui.action.textContent, "update.upToDateShort");
});

test("an old initial snapshot cannot override a running check", async () => {
  const snapshot = Promise.withResolvers();
  const result = Promise.withResolvers();
  const ui = await sidebar({ getStatus: () => snapshot.promise, check: () => result.promise });
  const pending = ui.click();
  snapshot.resolve({ state: "idle" });
  await new Promise(setImmediate);
  assert.equal(ui.action.textContent, "update.checkingShort");
  result.resolve({ state: "upToDate" });
  await pending;
});

test("the sidebar does not run checks for a Microsoft Store install", async () => {
  const ui = await sidebar({ initial: { state: "storeManaged" } });
  await ui.click();
  assert.equal(ui.action.textContent, "");
  assert.deepEqual(ui.calls, []);
});
