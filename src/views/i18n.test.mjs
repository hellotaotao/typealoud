import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const source = readFileSync(new URL("./i18n.js", import.meta.url), "utf8");

function load(languages = ["en-US"]) {
  const context = vm.createContext({
    window: {},
    navigator: { languages, language: languages[0] },
    document: { documentElement: { attributes: {}, setAttribute(name, value) { this.attributes[name] = value; } }, querySelectorAll: () => [] },
  });
  // The packs are private to the script; expose them for the comparison only.
  vm.runInContext(source.replace("window.TypeAloudI18n = {", "window.packs = translations;\n  window.TypeAloudI18n = {"), context);
  return { api: context.window.TypeAloudI18n, packs: context.window.packs, html: context.document.documentElement.attributes };
}

function flatten(pack, prefix = "", out = new Map()) {
  for (const [key, value] of Object.entries(pack)) {
    if (value && typeof value === "object") flatten(value, `${prefix}${key}.`, out);
    else out.set(prefix + key, value);
  }
  return out;
}

const placeholders = text => [...String(text).matchAll(/\{\w+\}/g)].map(match => match[0]).sort().join();

test("the two Chinese packs carry the same strings and placeholders", () => {
  const { packs } = load();
  const simplified = flatten(packs.zh);
  const traditional = flatten(packs["zh-Hant"]);
  assert.deepEqual([...traditional.keys()], [...simplified.keys()]);
  for (const [key, value] of simplified) {
    assert.equal(placeholders(traditional.get(key)), placeholders(value), key);
  }
});

test("the Traditional pack holds no Simplified characters", () => {
  const { packs } = load();
  for (const [key, value] of flatten(packs["zh-Hant"])) {
    if (key === "settings.uiLanguage.chinese") continue;
    assert.doesNotMatch(value, /[设录转实时听说语这个们应关请读书务级输选无显检测试处击点连续为图标题统计项还没经过网络删]/u, key);
  }
});

for (const [languages, expected, htmlLang, locale] of [
  [["zh-TW"], "zh-Hant", "zh-Hant", "zh-TW"],
  [["zh-Hant-HK"], "zh-Hant", "zh-Hant", "zh-TW"],
  [["zh-HK"], "zh-Hant", "zh-Hant", "zh-TW"],
  [["zh-MO"], "zh-Hant", "zh-Hant", "zh-TW"],
  [["yue-Hant-HK"], "zh-Hant", "zh-Hant", "zh-TW"],
  [["zh-CN"], "zh", "zh-CN", "zh-CN"],
  [["zh-Hans-HK"], "zh", "zh-CN", "zh-CN"],
  [["zh"], "zh", "zh-CN", "zh-CN"],
  [["en-AU", "zh-TW"], "en", "en", "en-US"],
]) {
  test(`auto on ${languages} shows ${expected}`, () => {
    const { api, html } = load(languages);
    assert.equal(api.initI18n("auto"), expected);
    assert.equal(html.lang, htmlLang);
    assert.equal(api.getLocale(), locale);
  });
}

test("a saved interface language wins over the system", () => {
  assert.equal(load(["zh-TW"]).api.initI18n("zh"), "zh");
  assert.equal(load(["zh-CN"]).api.initI18n("zh-Hant"), "zh-Hant");
  assert.equal(load(["zh-TW"]).api.initI18n("en"), "en");
});
