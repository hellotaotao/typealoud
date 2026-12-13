#!/usr/bin/env node
// Copies the default local model's two files from Hugging Face to TypeAloud's
// download mirror (the saytype-downloads Blob store behind typealoud.app/download),
// with the Apache-2.0 license and a notice beside them. Each file is checked
// against its pinned size and sha256 before upload and read back afterwards.
// Run by the "Mirror model" workflow; safe to re-run.
//
//   BLOB_READ_WRITE_TOKEN=... node scripts/mirror-model.mjs

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, createWriteStream, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { pathToFileURL } from "node:url";

import { MODEL_DIR, MODEL_FILES, NOTICE, mirrorUrl, modelPath } from "./mirror-model-lib.mjs";

const BLOB_SDK = "@vercel/blob@2.8.1";
const YEAR_SECONDS = 365 * 24 * 60 * 60;
const LICENSE_URL = "https://www.apache.org/licenses/LICENSE-2.0.txt";

const token = process.env.BLOB_READ_WRITE_TOKEN;
if (!token) {
  console.error("usage: BLOB_READ_WRITE_TOKEN=... node scripts/mirror-model.mjs");
  process.exit(2);
}

async function download(url, file) {
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error(`${url}: HTTP ${response.status}`);
  await pipeline(Readable.fromWeb(response.body), createWriteStream(file));
}

async function sha256File(file) {
  const hash = createHash("sha256");
  await pipeline(createReadStream(file), hash);
  return hash.digest("hex");
}

async function put(sdk, file, path) {
  await sdk.put(path, createReadStream(file), {
    access: "public",
    token,
    addRandomSuffix: false,
    allowOverwrite: true,
    cacheControlMaxAge: YEAR_SECONDS,
    multipart: true,
  });
}

const dir = mkdtempSync(join(tmpdir(), "typealoud-model-mirror-"));
try {
  execFileSync("npm", ["install", "--silent", "--no-audit", "--no-fund", "--prefix", dir, BLOB_SDK], { stdio: "inherit" });
  const sdk = await import(pathToFileURL(createRequire(join(dir, "package.json")).resolve("@vercel/blob")).href);

  for (const model of MODEL_FILES) {
    const file = join(dir, model.name);
    await download(model.source, file);
    const size = statSync(file).size;
    const hash = await sha256File(file);
    if (size !== model.size || hash !== model.sha256) {
      throw new Error(`${model.name} from Hugging Face is ${size} bytes, sha256 ${hash}; expected ${model.size}, ${model.sha256}`);
    }
    await put(sdk, file, modelPath(model.name));
    const back = join(dir, `${model.name}.readback`);
    // A unique query string gets past a cached copy of a file just replaced.
    await download(`${mirrorUrl(model.name)}?mirror-check=${Date.now()}`, back);
    if (statSync(back).size !== model.size || await sha256File(back) !== model.sha256) {
      throw new Error(`${model.name} does not read back intact from the mirror`);
    }
    rmSync(back);
    rmSync(file);
    console.log(`mirrored ${model.name}`);
  }

  const license = join(dir, "LICENSE");
  await download(LICENSE_URL, license);
  await put(sdk, license, `${MODEL_DIR}/LICENSE`);
  const notice = join(dir, "NOTICE");
  writeFileSync(notice, NOTICE);
  await put(sdk, notice, `${MODEL_DIR}/NOTICE`);
  console.log("mirrored LICENSE and NOTICE");
} finally {
  rmSync(dir, { recursive: true, force: true });
}
