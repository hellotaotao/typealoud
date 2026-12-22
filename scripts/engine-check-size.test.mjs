import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const css = readFileSync(new URL("../src/views/settings.css", import.meta.url), "utf8");
test("the overview aligns icons and service choices distinguish focus and selection", () => {
  const icon = css.match(/\.flow-icon\.material-icons \{([^}]+)\}/)[1];
  assert.match(icon, /width: 42px/);
  assert.match(icon, /height: 42px/);
  assert.match(css, /\.flow-services button:focus-visible [^}]*outline:/);
  assert.match(css, /\.flow-services button\[aria-pressed="true"\] [^}]*border-color:/);
});
