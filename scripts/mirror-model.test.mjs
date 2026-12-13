import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { MODEL_FILES, mirrorUrl } from "./mirror-model-lib.mjs";

const rust = readFileSync(new URL("../src-tauri/src/local_asr.rs", import.meta.url), "utf8");

test("the mirrored files are exactly the ones the app pins, at the URLs it tries last", () => {
  assert.equal(MODEL_FILES.length, 2);
  for (const file of MODEL_FILES) {
    assert.ok(rust.includes(`"${file.source}"`), `${file.name}: Hugging Face URL matches local_asr.rs`);
    assert.ok(rust.includes(`sha256: "${file.sha256}"`), `${file.name}: sha256 matches`);
    assert.ok(rust.includes(`size: ${file.size.toLocaleString("en-US").replaceAll(",", "_")},`), `${file.name}: size matches`);
    assert.ok(rust.includes(`"${mirrorUrl(file.name)}"`), `${file.name}: the app's last-resort URL is where the copy goes`);
  }
});
