// Pure helpers for scripts/build-msix.mjs: the Microsoft Store (MSIX) package
// manifest and the values the Store validates in it.

// Used when the Partner Center values aren't supplied. A package built with
// these can be registered locally for testing but can't be submitted.
export const PLACEHOLDER_IDENTITY = {
  name: "TypeAloud.Dev",
  publisher: "CN=TypeAloud Dev",
  publisherDisplayName: "TypeAloud Dev",
};

// The manifest's StartupTask id. platform/windows.rs looks the task up by the
// same string (STARTUP_TASK_ID there); msix-lib.test.mjs keeps them equal.
export const STARTUP_TASK_ID = "TypeAloudStartup";

// Microsoft's C++ runtime, staged by src-tauri/build.rs next to the app and
// copied beside the local engine at run time (local_asr/engine_start.rs).
export const VC_RUNTIME_FILES = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

// The ones an architecture's engine loads. vcruntime140_1.dll serves x64 code only:
// Microsoft's arm64 folder holds an x64 copy, and nothing in the ARM64 engine uses it.
export function vcRuntimeFiles(arch) {
  return VC_RUNTIME_FILES.filter((name) => arch !== "arm64" || name !== "vcruntime140_1.dll");
}

// The two architectures Windows packages are built for, by their MSIX name.
export const WINDOWS_TARGETS = {
  x64: "x86_64-pc-windows-msvc",
  arm64: "aarch64-pc-windows-msvc",
};
const PE_MACHINES = { 0x8664: "x64", 0xaa64: "arm64" };

// Which of those a Windows program or library is for; null for anything else.
export function peArch(bytes) {
  if (bytes.length < 0x40 || bytes.toString("latin1", 0, 2) !== "MZ") return null;
  const header = bytes.readUInt32LE(0x3c);
  if (bytes.length < header + 6 || bytes.toString("latin1", header, header + 4) !== "PE\0\0") return null;
  return PE_MACHINES[bytes.readUInt16LE(header + 4)] ?? null;
}

// Taskbar and Start icon sizes. Windows draws the Square44x44 logo on a
// coloured plate unless resources.pri offers an "unplated" image at the size it
// wants; build/msix/Assets holds one per size, and each is also published as the
// light-theme variant.
export const TASKBAR_ICON_SIZES = [16, 24, 32, 48, 256];

export function taskbarIconFiles() {
  return TASKBAR_ICON_SIZES.map((size) => {
    const base = `Square44x44Logo.targetsize-${size}`;
    return {
      source: `${base}_altform-unplated.png`,
      targets: [`${base}_altform-unplated.png`, `${base}_altform-lightunplated.png`],
    };
  });
}

// MSIX versions have four parts, and the Store reserves the last one: it must
// be 0 in a submitted package.
export function msixVersion(semver) {
  const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(String(semver).trim());
  if (!match) throw new Error(`Not a plain X.Y.Z version: ${semver}`);
  const parts = match.slice(1).map(Number);
  if (parts.some((part) => part > 65535)) throw new Error(`Version part above 65535: ${semver}`);
  if (parts[0] === 0) throw new Error(`The Store rejects a 0 major version: ${semver}`);
  return `${parts.join(".")}.0`;
}

export function validateIdentity({ name, publisher, publisherDisplayName }) {
  if (!/^[A-Za-z0-9.-]{3,50}$/.test(name || "")) {
    throw new Error(`Identity name must be 3-50 letters, digits, "." or "-": ${name}`);
  }
  if (!/^(CN|L|O|OU|E|C|S|STREET|T|G|I|SN|DC|SERIALNUMBER)=/.test(publisher || "")) {
    throw new Error(`Publisher must be a distinguished name such as "CN=...": ${publisher}`);
  }
  if (!String(publisherDisplayName || "").trim()) {
    throw new Error("Publisher display name is empty");
  }
}

function escapeXml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

export function renderManifest(template, values) {
  validateIdentity(values.identity);
  if (!(values.arch in WINDOWS_TARGETS)) throw new Error(`Unknown architecture: ${values.arch}`);
  const fields = {
    IDENTITY_NAME: values.identity.name,
    PUBLISHER: values.identity.publisher,
    PUBLISHER_DISPLAY_NAME: values.identity.publisherDisplayName,
    VERSION: msixVersion(values.version),
    ARCHITECTURE: values.arch,
    DISPLAY_NAME: values.displayName,
    DESCRIPTION: values.description,
    EXECUTABLE: values.executable,
    STARTUP_TASK_ID,
  };
  return template.replace(/\{\{([A-Z_]+)\}\}/g, (whole, key) => {
    if (!(key in fields)) throw new Error(`Unknown manifest placeholder: ${whole}`);
    return escapeXml(fields[key]);
  });
}

export function packageFileName(productName, version, arch) {
  return `${productName}_${msixVersion(version)}_${arch}.msix`;
}
