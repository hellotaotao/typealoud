#!/usr/bin/env node
// Copies a published release's packages, for every platform, to the
// mainland-China mirror (the R2 bucket behind models.typealoud.app and
// typealoud.app/download) and writes the mirror's own latest.json there.
// Run by release.yml after the GitHub release is published; safe to re-run.
//
//   R2_ACCOUNT_ID=... R2_ACCESS_KEY_ID=... R2_SECRET_ACCESS_KEY=... node scripts/mirror-release.mjs v1.19.0

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { mirrorManifest, mirroredAssetNames, mirrorPath, stalePaths } from "./mirror-release-lib.mjs";
import { createR2Store, R2_ENV, R2_PUBLIC_BASE } from "./r2-store.mjs";

// A package's path names its version, so it never changes; the manifest and index do every release.
const PACKAGE_CACHE = "public, max-age=31536000, immutable";
const MANIFEST_CACHE = "public, max-age=60";
const INDEX_PATH = "releases/current.json";

const tag = process.argv[2];
if (!/^v\d+\.\d+\.\d+/.test(tag ?? "") || R2_ENV.some((name) => !process.env[name])) {
  console.error(`usage: ${R2_ENV.map((name) => `${name}=...`).join(" ")} node scripts/mirror-release.mjs vX.Y.Z`);
  process.exit(2);
}

const store = createR2Store(process.env);

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

async function fetchMirror(path) {
  // A unique query string gets past the cached copy of a file just replaced.
  const response = await fetch(`${R2_PUBLIC_BASE}/${path}?mirror-check=${Date.now()}`);
  return response.ok ? Buffer.from(await response.arrayBuffer()) : null;
}

function writeJson(name, value) {
  const file = join(dir, name);
  writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`);
  return file;
}

const dir = mkdtempSync(join(tmpdir(), "typealoud-mirror-"));
try {
  const release = JSON.parse(execFileSync("gh", ["release", "view", tag, "--json", "assets,isDraft"], { encoding: "utf8" }));
  if (release.isDraft) throw new Error(`${tag} is still a draft; mirror only published releases`);
  execFileSync("gh", ["release", "download", tag, "--dir", dir, "--pattern", "latest.json"]);
  const manifest = JSON.parse(readFileSync(join(dir, "latest.json"), "utf8"));
  if (`v${manifest.version}` !== tag) throw new Error(`latest.json is ${manifest.version}, expected ${tag}`);

  const names = mirroredAssetNames(manifest, release.assets.map((asset) => asset.name));
  const paths = names.map((name) => mirrorPath(tag, name));
  const previousIndex = JSON.parse((await fetchMirror(INDEX_PATH))?.toString("utf8") ?? "null");

  for (const name of names) {
    execFileSync("gh", ["release", "download", tag, "--dir", dir, "--pattern", name]);
    await store.put(join(dir, name), mirrorPath(tag, name), PACKAGE_CACHE);
    const served = await fetchMirror(mirrorPath(tag, name));
    if (!served || sha256(served) !== sha256(readFileSync(join(dir, name)))) {
      throw new Error(`${name} does not read back intact from the mirror`);
    }
    console.log(`mirrored ${name}`);
  }

  // The manifest goes last, so clients never see one whose packages are missing.
  await store.put(writeJson("mirror-latest.json", mirrorManifest(manifest, tag)), "latest.json", MANIFEST_CACHE);
  await store.put(writeJson("current.json", { tag, paths }), INDEX_PATH, MANIFEST_CACHE);
  console.log(`mirror manifest now serves ${tag}`);

  for (const path of stalePaths(previousIndex, paths)) {
    await store.remove(path);
    console.log(`removed ${path}`);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
