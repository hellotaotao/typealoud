import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";
const source = readFileSync(new URL("../src/views/settings.js", import.meta.url), "utf8");
const small = "qwen3-asr-0.6b-q8_0";
const large = "qwen3-asr-1.7b-q8_0";
const activationSource = source.slice(source.indexOf("let engineSwitchPending"), source.indexOf("async function initializeSettingsPage()"));
function section(start, end) { return source.slice(source.indexOf(start), source.indexOf(end, source.indexOf(start))); }
function harness(options = {}) {
  const saved = [], calls = [];
  const fields = {
    providerSelect: { value: "local-qwen-large", options: ["local-qwen", "local-qwen-large", "openrouter", "openai"].map(value => ({ value })) },
    modelSelect: { value: "microsoft/mai-transcribe-2", options: [{ value: "microsoft/mai-transcribe-2" }, { value: "qwen/qwen3-asr-1.7b" }, { value: "gpt-transcribe" }] },
    themeSelect: { value: "midnight" },
    apiKeyOpenRouter: { value: "openrouter-key" }, apiKeyOpenAI: { value: "openai-key" },
  };
  const context = vm.createContext({
    console: { error() {} },
    currentSettings: { provider: "local", model: small, localCapable: true },
    initializeDependencies: async () => {}, document: { getElementById: id => fields[id] },
    normalizeThemePref: value => value, translate: key => key,
    showSaveStatus(tone) { calls.push(["status", tone]); }, renderEngineCards() {},
    localModelForProvider: choice => choice === "local-qwen-large" ? large : choice === "local-qwen" ? small : "",
    providerForSettings: settings => settings.provider === "local" ? settings.model === large ? "local-qwen-large" : "local-qwen" : settings.provider,
    modelOptions: { openrouter: [{ value: "microsoft/mai-transcribe-2" }, { value: "qwen/qwen3-asr-1.7b" }], openai: [{ value: "gpt-transcribe" }] },
    ipc: { invoke: async (command, payload) => {
      calls.push([command, payload]);
      if (command === "get-local-model-status") return options.status ? options.status(payload) : { state: "ready" };
      if (command === "save-settings") {
        if (options.fail) throw new Error("write failed");
        if (options.beforeSave) await options.beforeSave(payload);
        saved.push(payload); return options.saveResult ?? true;
      }
    } },
    engineCloudDrafts: new Map(), localModelStatuses: new Map(),
    setSelectValue: (element, value) => { element.value = value; },
    inspectedLocalModel: null, expandedEngineProvider: null,
    isQwenChoice: value => value === "local-qwen" || value === "local-qwen-large",
    toggleProviderFields() {}, renderPolishFields() {}, renderPolishStats: async () => {}, updateModelOptions() {}, renderSettingChoices() {}, refreshLocalModelStatus: async () => {},
  });
  vm.runInContext(activationSource + "\n" + section("function inspectEngine", "function handleThemeChange"), context);
  return { context, fields, saved, calls };
}
test("inspecting cloud and editing its key or theme never changes active engine", async () => {
  const h = harness();
  h.context.inspectEngine("openrouter");
  h.fields.apiKeyOpenRouter.value = "edited-key";
  await h.context.saveSettings();
  assert.equal(h.saved[0].provider, "local");
  assert.equal(h.saved[0].model, small);
  assert.equal("apiKeyOpenRouter" in h.saved[0], false);
  assert.equal(h.saved[0].uiTheme, "midnight");
  assert.equal(h.context.currentSettings.localCapable, true);
  assert.equal(h.calls.some(([command]) => command === "get-local-model-status"), false);
});
test("explicit cloud activation captures provider and model before queue runs", async () => {
  const h = harness();
  h.context.inspectEngine("openrouter");
  const switching = h.context.activateEngine(h.context.inspectedEngineTarget());
  h.fields.providerSelect.value = "openai";
  h.fields.modelSelect.value = "gpt-transcribe";
  const ordinary = h.context.saveSettings();
  assert.equal(await switching, true);
  await ordinary;
  assert.equal(h.saved.length, 2);
  for (const settings of h.saved) {
    assert.equal(settings.provider, "openrouter");
    assert.equal(settings.model, "microsoft/mai-transcribe-2");
  }
});
test("failed activation leaves persisted engine unchanged and reports failure", async () => {
  for (const options of [{ fail: true }, { saveResult: false }]) {
    const h = harness(options);
    assert.equal(await h.context.activateEngine(h.context.inspectedEngineTarget()), false);
    assert.equal(h.context.currentSettings.model, small);
    assert.deepEqual(h.calls.at(-1), ["status", "error"]);
    assert.equal(vm.runInContext("engineSwitchPending", h.context), false);
  }
});
test("cloud activation requires a key but key editing alone never activates", async () => {
  const h = harness();
  h.context.inspectEngine("openrouter"); h.fields.apiKeyOpenRouter.value = "";
  assert.equal(await h.context.activateEngine(h.context.inspectedEngineTarget()), false);
  assert.equal(h.saved.length, 0);
  assert.equal(h.context.currentSettings.model, small);
});
for (const state of ["absent", "partial", "downloading", "ready"]) {
  test(`explicit local selection persists intent when model is ${state}`, async () => {
    const h = harness({ status: () => ({ state }) });
    assert.equal(await h.context.activateEngine(h.context.inspectedEngineTarget()), true);
    assert.equal(h.context.currentSettings.model, large);
    assert.equal(h.saved[0].provider, "local");
    assert.equal(h.saved[0].model, large);
    assert.equal(h.calls.some(([command]) => command === "get-local-model-status"), false);
    assert.equal(await h.context.activateEngine({ provider: "local", model: small }), true);
    assert.equal(h.context.currentSettings.model, small);
    assert.equal(h.context.currentSettings.qwenModel, small);
  });
}
test("download completion updates availability without activation or a confirmation", () => {
  const h = harness(); let listener;
  Object.assign(h.context, {
    localModelSyncBound: false, localModelStatusRequests: new Map(), localModelStatuses: new Map(),
    localModelDownloadStartedHere: large, selectedLocalModel: () => large,
  });
  h.context.ipc.on = (_event, callback) => { listener = callback; };
  vm.runInContext(section("function setupLocalModelSync", "// --- GPU acceleration panel"), h.context);
  h.context.setupLocalModelSync(); listener(null, { model: large, state: "ready" });
  assert.equal(h.saved.length, 0);
  assert.equal(h.calls.length, 0);
  assert.equal(h.context.currentSettings.model, small);
});
test("ordinary queued write after pending activation preserves successful active model", async () => {
  let resolveSave;
  let first = true;
  const h = harness({ beforeSave: () => {
    if (!first) return;
    first = false;
    return new Promise(resolve => { resolveSave = resolve; });
  } });
  const activate = h.context.activateEngine(h.context.inspectedEngineTarget());
  for (let i = 0; i < 30 && !resolveSave; i++) await Promise.resolve();
  assert.ok(resolveSave);
  h.context.inspectEngine("openrouter");
  const save = h.context.saveSettings();
  assert.equal(vm.runInContext("engineSwitchPending", h.context), true);
  assert.equal(await h.context.activateEngine(h.context.inspectedEngineTarget()), false);
  resolveSave();
  await activate; await save;
  assert.equal(h.saved.length, 2);
  assert.ok(h.saved.every(settings => settings.model === large && settings.provider === "local"));
});


test("the active cloud engine starts on its real model, then keeps the draft like an inactive service", () => {
  const h = harness();
  h.context.currentSettings = { provider: "openrouter", model: "microsoft/mai-transcribe-2" };
  h.context.updateModelOptions = () => { h.fields.modelSelect.value = "qwen/qwen3-asr-1.7b"; };
  h.context.inspectEngine("openrouter");
  assert.equal(h.fields.modelSelect.value, "microsoft/mai-transcribe-2");
  h.fields.modelSelect.value = "qwen/qwen3-asr-1.7b";
  h.context.inspectEngine("local-qwen-large");
  h.context.inspectEngine("openrouter");
  assert.equal(h.fields.modelSelect.value, "qwen/qwen3-asr-1.7b");
  assert.equal(h.context.currentSettings.model, "microsoft/mai-transcribe-2");

  h.context.currentSettings = { provider: "local", model: small };
  h.context.inspectEngine("openrouter");
  h.fields.modelSelect.value = "microsoft/mai-transcribe-2";
  h.context.inspectEngine("local-qwen-large");
  h.context.inspectEngine("openrouter");
  assert.equal(h.fields.modelSelect.value, "microsoft/mai-transcribe-2");
  assert.equal(h.saved.length, 0);
});

test("rapid picks are drafts, even in the active service, until explicit confirmation", async () => {
  const h = harness();
  const original = "microsoft/mai-transcribe-2";
  h.context.currentSettings = { provider: "openrouter", model: original };
  h.context.inspectEngine("openrouter");
  for (const model of ["qwen/qwen3-asr-1.7b", original, "qwen/qwen3-asr-1.7b"]) {
    h.fields.modelSelect.value = model;
    await h.context.saveSettings();
  }
  assert.ok(h.saved.every(settings => settings.model === original));
  assert.equal(h.context.inspectedEngineTarget().model, "qwen/qwen3-asr-1.7b");
});
