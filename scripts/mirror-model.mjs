#!/usr/bin/env node
// Copies the default local model's two files from Hugging Face to TypeAloud's
// download mirror (the R2 bucket behind models.typealoud.app),
// with the Apache-2.0 license and a notice beside them. Each file is checked
// against its pinned size and sha256 before upload and read back afterwards.
// Run by the "Mirror model" workflow; safe to re-run.
//
//   R2_ACCOUNT_ID=... R2_ACCESS_KEY_ID=... R2_SECRET_ACCESS_KEY=... node scripts/mirror-model.mjs

import { createWriteStream, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";

import { MODEL_DIR, MODEL_FILES, NOTICE, modelPath } from "./mirror-model-lib.mjs";
import { createR2Store, R2_ENV, R2_PUBLIC_BASE, sha256File } from "./r2-store.mjs";

const CACHE = "public, max-age=31536000, immutable";
const LICENSE_URL = "https://www.apache.org/licenses/LICENSE-2.0.txt";

if (R2_ENV.some((name) => !process.env[name])) {
  console.error(`usage: ${R2_ENV.map((name) => `${name}=...`).join(" ")} node scripts/mirror-model.mjs`);
  process.exit(2);
}
const store = createR2Store(process.env);

async function download(url, file) {
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error(`${url}: HTTP ${response.status}`);
  await pipeline(Readable.fromWeb(response.body), createWriteStream(file));
}

const dir = mkdtempSync(join(tmpdir(), "typealoud-model-mirror-"));
try {
  for (const model of MODEL_FILES) {
    const file = join(dir, model.name);
    await download(model.source, file);
    const size = statSync(file).size;
    const hash = await sha256File(file);
    if (size !== model.size || hash !== model.sha256) {
      throw new Error(`${model.name} from Hugging Face is ${size} bytes, sha256 ${hash}; expected ${model.size}, ${model.sha256}`);
    }
    await store.put(file, modelPath(model.name), CACHE);
    const back = join(dir, `${model.name}.readback`);
    // A unique query string gets past a cached copy of a file just replaced.
    await download(`${R2_PUBLIC_BASE}/${modelPath(model.name)}?mirror-check=${Date.now()}`, back);
    if (statSync(back).size !== model.size || await sha256File(back) !== model.sha256) {
      throw new Error(`${model.name} does not read back intact from the mirror`);
    }
    rmSync(back);
    rmSync(file);
    console.log(`mirrored ${model.name}`);
  }

  const license = join(dir, "LICENSE");
  await download(LICENSE_URL, license);
  await store.put(license, `${MODEL_DIR}/LICENSE`, CACHE);
  const notice = join(dir, "NOTICE");
  writeFileSync(notice, NOTICE);
  await store.put(notice, `${MODEL_DIR}/NOTICE`, CACHE);
  console.log("mirrored LICENSE and NOTICE");
} finally {
  rmSync(dir, { recursive: true, force: true });
}
