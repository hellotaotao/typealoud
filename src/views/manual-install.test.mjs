import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
function functionSource(source, name) {
  const start = source.indexOf(`function ${name}(`);
  assert.ok(start >= 0, `${name} exists`);
  const end = source.indexOf("\n}", start) + 2;
  return source.slice(start, end);
}

const QWEN = "qwen3-asr-0.6b-q8_0";
const NEMOTRON = "nemotron-3.5-asr-streaming-0.6b-q8_0";

function settingsContext(extra = {}) {
  const source = read("settings.js");
  const constants = source.match(/^const (?:QWEN\w*|NEMOTRON\w*|LOCAL_\w*) = .*;$/gm).join("\n");
  const context = vm.createContext({
    localModelDownloadFailed: new Set(),
    translate: (key, values = {}) => `${key.split(".").pop()}${JSON.stringify(values)}`,
    ...extra,
  });
  vm.runInContext(
    [constants, functionSource(source, "manualInstallOffered"), functionSource(source, "manualInstallMessage")].join("\n"),
    context,
  );
  return context;
}

test("install from files is offered only after a Qwen download failed and while files are missing", () => {
  const context = settingsContext();
  assert.equal(context.manualInstallOffered(QWEN, "absent"), false, "not before any failure");
  context.localModelDownloadFailed.add(QWEN);
  context.localModelDownloadFailed.add(NEMOTRON);
  assert.equal(context.manualInstallOffered(QWEN, "absent"), true);
  assert.equal(context.manualInstallOffered(QWEN, "partial"), true);
  for (const state of ["ready", "downloading", "unsupported"]) {
    assert.equal(context.manualInstallOffered(QWEN, state), false, state);
  }
  assert.equal(context.manualInstallOffered(NEMOTRON, "absent"), false, "Nemotron has no manual install");
});

test("the manual install message says what went in, what was refused and what is missing", () => {
  const context = settingsContext();
  const files = ["Qwen3-ASR-0.6B-Q8_0.gguf", "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf"];
  assert.equal(
    context.manualInstallMessage({ installed: 1, missing: 1, rejected: 2 }, files),
    'manualInstalled{"count":1}\nmanualRejected{"count":2}\nmanualMissing{"files":"Qwen3-ASR-0.6B-Q8_0.gguf, mmproj-Qwen3-ASR-0.6B-Q8_0.gguf"}',
  );
  assert.equal(context.manualInstallMessage({ installed: 2, missing: 0, rejected: 0 }, files), 'manualInstalled{"count":2}');
  assert.equal(context.manualInstallMessage({ installed: 0, missing: 0, rejected: 1 }, files), 'manualRejected{"count":1}\nmanualNothing{}');
});

test("both onboarding and Settings carry the entry, in both languages", () => {
  const html = read("main.html");
  assert.match(html, /id="localModelManualBtn"/);
  assert.match(html, /id="obLocalManualBtn"/);
  const i18n = read("i18n.js");
  for (const key of ["manualInstall:", "manualHint:", "manualInstalled:", "manualMissing:", "manualRejected:", "manualNothing:", "manualFailed:"]) {
    assert.equal(i18n.split(key).length - 1, 2, key);
  }
  assert.match(read("main.js"), /obLocalDownloadFailed\.add\(model\)/);
});
