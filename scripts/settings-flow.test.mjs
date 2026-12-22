import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import { readFileSync } from "node:fs";

const js = readFileSync(new URL("../src/views/settings.js", import.meta.url), "utf8");
const html = readFileSync(new URL("../src/views/main.html", import.meta.url), "utf8");
function harness() {
  const nodes = Object.fromEntries([...html.matchAll(/id="([^"]+)"/g)].map(([, id]) => [id, {
    id, value: "", type: "password", textContent: "",
    classList: { add() {}, toggle() {} }, querySelectorAll: () => [], setAttribute() {}, focus() {},
    addEventListener(type, listener) { this["on" + type] = listener; },
    showModal() { this.open = true; },
    // Native close events run after the current task.
    close() { this.open = false; setImmediate(() => this.onclose()); },
  }]));
  nodes.providerSelect.options = ["openai", "openrouter", "local-qwen", "local-qwen-large", "local-nemotron"]
    .map(value => ({ value }));
  const document = { documentElement: { setAttribute() {} }, getElementById: id => nodes[id] };
  const ctx = vm.createContext({ window: {}, document });
  vm.runInContext(js.replace("window.TypeAloudSettings = {", `
    showSaveStatus = renderEngineCards = renderKeyEditors = renderSettingChoices = renderPolishStats =
      toggleProviderFields = refreshLocalModelStatus = () => {};
    updateModelOptions = provider => {
      byId("modelSelect").options = modelOptions[provider];
      byId("modelSelect").value = modelOptions[provider][0].value;
    };
    let loads = 0;
    settingsInitialized = true;
    loadSettings = async () => { loads++; };
    activateSettingsTab = () => {};
    setupConnections();
    window.flow = {
      suggestProvider, keyUsage, isFormField, blockedKey,
      openConnection, selectService, applyConnection, deleteStoredKey, localModelStatuses,
      refreshPolishPause, renderPolishFields,
      getLoads() { return loads; },
      markVerified(provider) { verifiedKeys[provider] = true; },
      setConfig(config) { currentSettings = config; },
      setIpc(mock) { ipc = mock; },
      getConfig() { return currentSettings; }
    }; window.TypeAloudSettings = {`), ctx);
  const calls = [];
  const h = { ...ctx.window.flow, ...ctx.window.TypeAloudSettings, nodes, calls,
    confirm: fn => { ctx.confirm = fn; },
    enter(key) {
      nodes.connectionInput.value = key;
      nodes.connectionInput.oninput();
    },
  };
  h.setConfig({ provider: "local", model: "qwen3-asr-0.6b-q8_0", polishEnabled: false });
  h.setIpc({ invoke: async (...args) => {
    calls.push(JSON.parse(JSON.stringify(args)));
    if (args[0] === "check-api-key") return { status: "valid" };
    const [, provider, , usage] = args;
    return usage.kind === "polish"
      ? { ...h.getConfig(), polishEnabled: true, polishMode: provider, polishModel: usage.model }
      : { ...h.getConfig(), provider, model: usage.model };
  } });
  return h;
}

test("both feature editors share the key store but drafts are outside autosave", () => {
  const h = harness();
  assert.match(html, /<dialog id="connectionDialog"/);
  assert.equal(h.isFormField({ closest: selector => selector.includes("#connectionDialog") }), false);
  assert.equal(h.suggestProvider("polish", {provider:"local", polishMode:"openai"}), "openrouter");
  h.nodes.apiKeyOpenAI.value = "direct";
  assert.equal(h.suggestProvider("transcription", {provider:"local", polishEnabled:true, polishMode:"openai"}), "openai");
  h.nodes.apiKeyOpenRouter.value = "sk-or-example";
  assert.equal(h.suggestProvider("polish", {provider:"openrouter", polishMode:"openai"}), "openrouter");
  assert.equal(h.suggestProvider("polish", {provider:"openrouter", polishMode:"openai", polishEnabled:true}), "openai");
  assert.equal(h.suggestProvider("polish", {provider:"local", polishMode:"typealoud", polishRelayEnabled:true}), "typealoud");
});

test("manager labels only actual consumers, not every possible use", () => {
  const h = harness();
  h.setConfig({ provider:"openrouter", polishEnabled:true, polishMode:"openrouter" });
  assert.equal(h.keyUsage("openrouter"), "both");
  assert.equal(h.keyUsage("openai"), "unused");
  h.setConfig({ provider:"local", polishEnabled:true, polishMode:"openrouter" });
  assert.equal(h.keyUsage("openrouter"), "polish");
  h.setConfig({ provider:"openai", polishEnabled:false, polishMode:"openai" });
  assert.equal(h.keyUsage("openai"), "transcription");
});

test("a recognizably wrong provider key never goes to the verification endpoint", () => {
  const h = harness();
  assert.equal(h.blockedKey("openai", "sk-or-test"), true);
  assert.equal(h.blockedKey("openrouter", "sk-proj-test"), true);
  assert.equal(h.blockedKey("openrouter", "sk-or-test"), false);
  assert.equal(h.blockedKey("openai", "sk-proj-test"), false);
});

test("a new key and the confirmed feature are saved together, once, after verification", async () => {
  const h = harness();
  h.openConnection("polish");
  assert.equal(h.nodes.applyConnection.disabled, true);
  h.enter(" sk-or-example ");
  await Promise.all([h.applyConnection(), h.applyConnection()]);
  assert.deepEqual(h.calls, [
    ["check-api-key", "openrouter", "sk-or-example"],
    ["set-api-key", "openrouter", "sk-or-example", { kind: "polish", model: "luna" }],
  ]);
  assert.equal(h.getConfig().provider, "local");
  assert.equal(h.getConfig().polishEnabled, true);
  assert.equal(h.nodes.connectionDialog.open, false);
  assert.equal(h.nodes.apiKeyOpenRouter.value, "sk-or-example");
});

test("transcription reuses a polish key without resending the secret, with its own model", async () => {
  const h = harness();
  h.nodes.apiKeyOpenRouter.value = "sk-or-example";
  h.markVerified("openrouter");
  h.setConfig({ provider: "local", polishEnabled: true, polishMode: "openrouter", polishModel: "terra" });
  h.openConnection("transcription");
  h.selectService("openrouter");
  assert.equal(h.nodes.connectionSaved.hidden, false);
  assert.equal(h.nodes.connectionKey.hidden, true);
  h.nodes.modelSelect.value = "microsoft/mai-transcribe-2";
  await h.applyConnection();
  assert.deepEqual(h.calls, [
    ["set-api-key", "openrouter", null, { kind: "transcription", model: "microsoft/mai-transcribe-2" }],
  ]);
  assert.equal(h.getConfig().polishModel, "terra");
  assert.equal(h.keyUsage("openrouter"), "both");
});

test("an onboarding key is verified once before either feature can reuse it", async () => {
  const h = harness();
  h.nodes.apiKeyOpenAI.value = "sk-example";
  h.openConnection("polish");
  assert.match(h.nodes.savedUsage.textContent, /unverified/);
  await h.applyConnection();
  await new Promise(setImmediate);
  h.openConnection("transcription", "openai");
  await h.applyConnection();
  assert.deepEqual(h.calls, [
    ["check-api-key", "openai", null],
    ["set-api-key", "openai", null, { kind: "polish", model: "luna" }],
    ["set-api-key", "openai", null, { kind: "transcription", model: "gpt-transcribe" }],
  ]);
});

for (const status of ["invalid", "unreachable"]) {
  test("first-use verification cannot switch the working engine on " + status, async () => {
    const h = harness();
    const previous = h.getConfig();
    h.nodes.apiKeyOpenAI.value = "sk-example";
    h.setIpc({ invoke: async (...args) => { h.calls.push(args); return { status }; } });
    h.openConnection("transcription", "openai");
    await h.applyConnection();
    assert.deepEqual(h.calls, [["check-api-key", "openai", null]]);
    assert.equal(h.getConfig(), previous);
    assert.equal(h.nodes.connectionKey.hidden, status !== "invalid");
    assert.ok(h.nodes.connectionError.textContent);
    assert.equal(h.nodes.connectionDialog.open, true);
  });
}

test("Home verifies saved keys on demand, not on a readiness refresh", async () => {
  const h = harness();
  const keys = { apiKeyOpenRouter: "sk-or-example" };
  h.hasUsableKey("openrouter", keys);
  assert.deepEqual(h.calls, []);
  assert.equal(await h.verifyHomeKey("openrouter", keys), true);
  keys.verifiedKeys = { openrouter: true };
  assert.equal(await h.verifyHomeKey("openrouter", keys), true);
  assert.deepEqual(h.calls, [["check-api-key", "openrouter", null]]);
});

test("a polish refusal pauses text uploads without rejecting the shared key for Home or ASR", async () => {
  const h = harness();
  const key = "sk-example";
  h.nodes.apiKeyOpenAI.value = key;
  h.markVerified("openai");
  h.setConfig({ provider: "local", polishMode: "openai", polishEnabled: true });
  h.setIpc({ invoke: async () => ({ ...h.getConfig(), polishPaused: true, model: "local" }) });
  await h.refreshPolishPause();
  h.renderPolishFields();
  assert.match(h.nodes.polishBadge.textContent, /paused/);
  assert.match(h.nodes.flowPrivacy.textContent, /offline/);
  assert.equal(h.hasUsableKey("openai", { apiKeyOpenAI: key }), true);
  h.openConnection("polish");
  assert.equal(h.nodes.connectionKey.hidden, true);
  assert.match(h.nodes.applyConnection.textContent, /resume/);
});

test("an active service's draft survives switching away and is discarded only on cancel", async () => {
  const h = harness();
  const original = "qwen/qwen3-asr-1.7b";
  const draft = "microsoft/mai-transcribe-2";
  h.setConfig({ provider: "openrouter", model: original });
  h.nodes.apiKeyOpenRouter.value = "sk-or-example";
  h.markVerified("openrouter");
  h.openConnection("transcription");
  h.nodes.modelSelect.value = draft;
  for (const choice of ["local-qwen", "openai"]) {
    h.selectService(choice);
    h.selectService("openrouter");
    assert.equal(h.nodes.modelSelect.value, draft);
    assert.equal(h.getConfig().model, original);
  }
  h.nodes.cancelConnection.onclick();
  await new Promise(setImmediate);
  h.openConnection("transcription");
  assert.equal(h.nodes.modelSelect.value, original);
  assert.deepEqual(h.calls, []);
});

test("a draft Qwen size survives a visit to Nemotron", () => {
  const h = harness();
  h.setConfig({ ...h.getConfig(), nemotronSupported: true });
  h.openConnection("transcription");
  h.selectService("local-qwen-large");
  h.nodes.chooseNemo.onclick();
  assert.equal(h.nodes.providerSelect.value, "local-nemotron");
  h.nodes.chooseQwen.onclick();
  assert.equal(h.nodes.providerSelect.value, "local-qwen-large");
  assert.deepEqual(h.calls, []);
});

test("tray navigation retargets a live transcription editor without reloading the form", async () => {
  const h = harness();
  h.nodes.apiKeyOpenRouter.value = "sk-or-example";
  h.markVerified("openrouter");
  h.openConnection("transcription", "openrouter");
  h.nodes.modelSelect.value = "microsoft/mai-transcribe-2";
  await h.show("engine:local-qwen");
  assert.equal(h.nodes.providerSelect.value, "local-qwen");
  await h.show("engine:openrouter");
  assert.equal(h.getLoads(), 0);
  assert.equal(h.nodes.providerSelect.value, "openrouter");
  assert.equal(h.nodes.modelSelect.value, "microsoft/mai-transcribe-2");
  await h.applyConnection();
  assert.deepEqual(h.calls, [
    ["set-api-key", "openrouter", null, { kind: "transcription", model: "microsoft/mai-transcribe-2" }],
  ]);
});

test("tray requests never discard typed keys or redirect verification; the latest opens after close", async () => {
  const h = harness();
  h.openConnection("transcription", "openrouter");
  h.enter("sk-or-draft");
  await h.show("engine:local-qwen");
  await h.show("engine:openai");
  assert.equal(h.nodes.connectionInput.value, "sk-or-draft");
  assert.equal(h.nodes.providerSelect.value, "openrouter");
  assert.equal(h.getLoads(), 0);
  h.nodes.cancelConnection.onclick();
  await new Promise(setImmediate);
  assert.equal(h.getLoads(), 1);
  assert.equal(h.nodes.providerSelect.value, "openai");
  assert.equal(h.nodes.connectionInput.value, "");
  assert.deepEqual(h.calls, []);
});

test("tray navigation waits for saved-key verification even when the input is empty", async () => {
  const h = harness();
  h.nodes.apiKeyOpenAI.value = "sk-example";
  h.openConnection("transcription", "openai");
  let finish;
  h.setIpc({ invoke: async (channel, provider, key, usage) => {
    h.calls.push([channel, provider, key]);
    if (channel === "check-api-key") return new Promise(resolve => { finish = resolve; });
    return { ...h.getConfig(), provider, model: usage.model };
  } });
  const saving = h.applyConnection();
  await h.show("engine:openrouter");
  assert.equal(h.getLoads(), 0);
  assert.equal(h.nodes.providerSelect.value, "openai");
  finish({ status: "valid" });
  await saving;
  await new Promise(setImmediate);
  assert.deepEqual(h.calls, [["check-api-key", "openai", null], ["set-api-key", "openai", null]]);
  assert.equal(h.getConfig().provider, "openai");
  assert.equal(h.nodes.providerSelect.value, "openrouter");
});

test("changing service clears the draft key; cancelling discards model and key", async () => {
  const h = harness();
  const previous = h.getConfig();
  h.openConnection("transcription", "openrouter");
  h.enter("sk-or-example");
  h.selectService("openai");
  assert.equal(h.nodes.connectionInput.value, "");
  assert.equal(h.nodes.applyConnection.disabled, true);
  h.enter("sk-test");
  h.nodes.cancelConnection.onclick();
  await new Promise(setImmediate);
  assert.equal(h.nodes.connectionInput.value, "");
  assert.equal(h.nodes.providerSelect.value, "local-qwen");
  assert.equal(h.getConfig(), previous);
  assert.deepEqual(h.calls, []);
});

for (const reason of ["mismatch", "invalid", "unreachable", "write failed"]) {
  test("failed setup preserves the working route and key: " + reason, async () => {
    const h = harness();
    h.nodes.apiKeyOpenAI.value = "sk-test";
    const previous = { provider: "openai", model: "gpt-transcribe" };
    h.setConfig(previous);
    h.setIpc({ invoke: async (channel) => {
      h.calls.push(channel);
      if (channel === "set-api-key") throw Error("write failed");
      return { status: reason === "write failed" ? "valid" : reason };
    } });
    h.openConnection("transcription", "openrouter");
    h.enter(reason === "mismatch" ? "sk-test" : "sk-or-example");
    await h.applyConnection();
    assert.deepEqual(h.calls, reason === "mismatch" ? [] :
      reason === "write failed" ? ["check-api-key", "set-api-key"] : ["check-api-key"]);
    assert.equal(h.getConfig(), previous);
    assert.equal(h.nodes.apiKeyOpenAI.value, "sk-test");
    assert.equal(h.nodes.apiKeyOpenRouter.value, "");
    assert.equal(h.nodes.connectionDialog.open, true);
    assert.equal(h.nodes.connectionContent.inert, false);
    assert.ok(h.nodes.connectionError.textContent);
  });
}

test("removing a shared key previews both consequences and cancelling writes nothing", async () => {
  const h = harness();
  h.nodes.apiKeyOpenAI.value = "sk-test";
  h.setConfig({ provider: "openai", polishMode: "openai", polishEnabled: true });
  for (const installed of [false, true]) {
    if (installed) h.localModelStatuses.set("qwen3-asr-0.6b-q8_0", { state: "ready" });
    let prompt;
    h.confirm(message => { prompt = message; return false; });
    await h.deleteStoredKey({ dataset: { provider: "openai" } });
    assert.match(prompt, installed ? /flow.fallback/ : /flow.pauseTranscription/);
    assert.match(prompt, /flow.stopPolish/);
    assert.deepEqual(h.calls, []);
  }
});

test("local compute and latency remain ordinary settings; model and key are drafts", () => {
  const h = harness();
  for (const id of ["localComputeSelect", "nemotronLatencySelect", "modelSelect", "connectionInput"]) {
    assert.equal(h.isFormField({ id, closest: () => true }), id.startsWith("local") || id.startsWith("nemotron"));
  }
});


test("Home and Settings use the same provider-specific key checks", () => {
  const h = harness();
  assert.equal(h.hasUsableKey("openai", { apiKeyOpenAI: "sk-or-wrong" }), false);
  assert.equal(h.hasUsableKey("openrouter", { apiKeyOpenRouter: "sk-proj-wrong" }), false);
  assert.equal(h.hasUsableKey("openrouter", { apiKey: "sk-or-legacy" }), false);
  assert.equal(h.hasUsableKey("openrouter", { apiKeyOpenRouter: "sk-or-example" }), true);
  assert.equal(h.hasUsableKey("openai", { apiKeyOpenAI: "sk-proj-test" }), true);
});

test("turning polish back on suggests its last service, even after changing transcription", () => {
  const h = harness();
  h.nodes.apiKeyOpenAI.value = "sk-proj-test";
  h.nodes.apiKeyOpenRouter.value = "sk-or-example";
  h.setConfig({ provider: "local", polishEnabled: true, polishMode: "openai" });
  h.refreshPolish(true);
  h.setConfig({ provider: "openrouter", polishEnabled: false, polishMode: "openai" });
  h.openConnection("polish");
  assert.equal(h.nodes.savedService.textContent, "OpenAI");
  assert.deepEqual(h.calls, []);
});
