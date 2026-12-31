#!/usr/bin/env node
// Opens the built Windows installers and fails unless each one carries the
// three Visual C++ runtime files the local engine needs, unchanged from the
// copies src-tauri/build.rs staged. Runs on Windows, after `tauri build`.
//
// Usage: node scripts/check-windows-bundle.mjs [x64|arm64]   (default: x64)

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { WINDOWS_TARGETS, peArch, vcRuntimeFiles } from "./msix-lib.mjs";

const targetDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "src-tauri", "target");
const arch = process.argv[2] || "x64";
if (!(arch in WINDOWS_TARGETS)) throw new Error(`unknown architecture: ${arch}`);
const bundleDir = path.join(targetDir, WINDOWS_TARGETS[arch], "release", "bundle");

function installers(kind, extension) {
  const dir = path.join(bundleDir, kind);
  const files = fs.existsSync(dir) ? fs.readdirSync(dir).filter((name) => name.endsWith(extension)) : [];
  if (!files.length) throw new Error(`no ${extension} installer in ${dir}`);
  return files.map((name) => path.join(dir, name));
}

function check(installer, unpack) {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), "typealoud-bundle-"));
  try {
    unpack(installer, out);
    const unpacked = fs.readdirSync(out, { recursive: true }).map(String);
    for (const name of vcRuntimeFiles(arch)) {
      const found = unpacked.find((file) => file.toLowerCase().endsWith(path.join("vc-runtime", name)));
      if (!found) throw new Error(`${path.basename(installer)} has no vc-runtime/${name}`);
      const bytes = fs.readFileSync(path.join(out, found));
      if (peArch(bytes) !== arch) throw new Error(`${name} in ${path.basename(installer)} is not an ${arch} DLL`);
      if (!bytes.equals(fs.readFileSync(path.join(targetDir, "vc-runtime", name)))) {
        throw new Error(`${name} in ${path.basename(installer)} differs from the staged file`);
      }
    }
    console.log(`[check-windows-bundle] ${path.basename(installer)}: Visual C++ runtime present`);
  } finally {
    fs.rmSync(out, { recursive: true, force: true });
  }
}

for (const installer of installers("nsis", ".exe")) {
  check(installer, (file, out) => execFileSync("7z", ["x", "-y", `-o${out}`, file], { stdio: "ignore" }));
}
for (const installer of installers("msi", ".msi")) {
  // An administrative install only unpacks the files.
  check(installer, (file, out) => execFileSync(
    "msiexec", ["/a", `"${file}"`, "/qn", `TARGETDIR="${out}"`],
    { stdio: "ignore", windowsVerbatimArguments: true },
  ));
}
