import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("./main.js", import.meta.url), "utf8");
const fold = source.slice(source.indexOf("let chineseSearchFold"), source.indexOf("async function loadActivities("));

function harness(invoke) {
  const context = vm.createContext({ ipc: { invoke }, console: { error() {} } });
  vm.runInContext(fold, context);
  return context;
}

test("History search finds Chinese text written in either script", async () => {
  const context = harness(async (channel) => {
    assert.equal(channel, "get-chinese-search-fold");
    return ["複習頭髮", "复习头发"];
  });
  await context.loadChineseSearchFold();
  assert.ok(context.searchText("下週複習 Claude").includes(context.searchText("复习 claude")));
  assert.ok(context.searchText("头发").includes(context.searchText("頭髮")));
});

test("History search stays exact when the table does not load", async () => {
  const context = harness(async () => { throw new Error("offline"); });
  await context.loadChineseSearchFold();
  assert.equal(context.searchText("複習 ABC"), "複習 abc");
});
