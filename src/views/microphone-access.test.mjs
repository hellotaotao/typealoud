import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

function micHarness(getUserMedia, invoke = async () => ({ status: "granted" })) {
  const warns = [];
  const context = vm.createContext({
    window: {},
    navigator: { mediaDevices: { getUserMedia } },
    console: { warn: (...args) => warns.push(args) },
    setTimeout,
    clearTimeout,
  });
  vm.runInContext(readFileSync(new URL("./microphone-access.js", import.meta.url), "utf8"), context);
  return { mic: context.window.TypeAloudMicrophone, ipc: { invoke }, warns };
}

function extractFunction(file, name) {
  const source = readFileSync(new URL(file, import.meta.url), "utf8");
  const start = source.search(new RegExp(`(?:async )?function ${name}\\(`));
  assert(start >= 0, `${name} not found in ${file}`);
  const next = source.slice(start + 1).search(/\n(?:async )?function /);
  return source.slice(start, next < 0 ? undefined : start + 1 + next);
}

test("non-linux probe calls getUserMedia once and never invokes probe-native-capture", async () => {
  for (const os of ["macos", "windows", "", undefined]) {
    let mediaCalls = 0;
    const ipcCalls = [];
    const { mic, ipc } = micHarness(
      async () => {
        mediaCalls++;
        return { getTracks: () => [{ stop() {} }] };
      },
      async (...args) => {
        ipcCalls.push(args);
        return { status: "granted" };
      }
    );
    assert.equal(await mic.probe(ipc, os), "ok");
    assert.equal(mediaCalls, 1);
    assert.equal(ipcCalls.some(([cmd]) => cmd === "probe-native-capture"), false);
  }
});

test("linux probe uses probe-native-capture instead of getUserMedia and maps outcomes", async () => {
  const cases = [
    { result: async () => "device=default", expected: "ok", warns: 0 },
    { result: async () => { throw "no default input device"; }, expected: "no-device", warns: 0 },
    {
      result: async () => {
        throw new Error("The requested device is no longer available. For example, it has been unplugged.");
      },
      expected: "no-device",
      warns: 0,
    },
    { result: async () => { throw "ALSA snd_pcm_open failed"; }, expected: "error", warns: 1 },
  ];

  for (const entry of cases) {
    const ipcCalls = [];
    const { mic, ipc, warns } = micHarness(
      async () => assert.fail("linux probe must not call getUserMedia"),
      async (...args) => {
        ipcCalls.push(args);
        return await entry.result();
      }
    );
    assert.equal(await mic.probe(ipc, "linux"), entry.expected);
    assert.deepEqual(ipcCalls, [["probe-native-capture", 1]]);
    assert.equal(warns.length, entry.warns);
  }
});

test("linux probe retries once for longer when a stream delivers no audio", async () => {
  const cases = [
    { samples: [0, 44100], expected: "ok", seconds: [1, 3], warns: 0 },
    { samples: [0, 0], expected: "error", seconds: [1, 3], warns: 1 },
    { samples: [44100], expected: "ok", seconds: [1], warns: 0 },
  ];
  for (const { samples, expected, seconds, warns: expectedWarns } of cases) {
    const asked = [];
    const { mic, ipc, warns } = micHarness(
      async () => assert.fail("linux probe must not call getUserMedia"),
      async (_cmd, value) => {
        asked.push(value);
        return `device=default in_rate=44100 in_samples=${samples[asked.length - 1]} out_samples=0`;
      }
    );
    assert.equal(await mic.probe(ipc, "linux"), expected);
    assert.deepEqual(asked, seconds);
    assert.equal(warns.length, expectedWarns);
  }
});

test("settings requestMicrophonePermission skips TypeAloudMicrophone.probe on macOS and probes on linux", async () => {
  let macProbes = 0;
  const macButton = { disabled: false };
  const macContext = vm.createContext({
    ipc: { invoke: async () => ({ status: "granted" }) },
    currentSettings: { os: "macos" },
    microphoneProbeBusy: false,
    linuxMicrophoneOutcome: null,
    window: { TypeAloudMicrophone: { probe: async () => { macProbes++; } } },
    navigator: { mediaDevices: { getUserMedia: async () => assert.fail("granted macOS should not call getUserMedia") } },
    document: { getElementById: () => macButton },
    checkMicrophonePermissionStatus: async () => true,
    console,
  });
  vm.runInContext(extractFunction("./settings.js", "requestMicrophonePermission"), macContext);
  await macContext.requestMicrophonePermission();
  assert.equal(macProbes, 0);

  const probeArgs = [];
  const linuxButton = { disabled: false };
  const linuxContext = vm.createContext({
    ipc: { invoke: async () => ({ status: "granted" }) },
    currentSettings: { os: "linux" },
    microphoneProbeBusy: false,
    linuxMicrophoneOutcome: null,
    window: {
      TypeAloudMicrophone: {
        probe: async (...args) => {
          probeArgs.push(args);
          return "no-device";
        },
      },
    },
    document: { getElementById: () => linuxButton },
    checkMicrophonePermissionStatus: async () => false,
    console,
  });
  vm.runInContext(extractFunction("./settings.js", "requestMicrophonePermission"), linuxContext);
  await linuxContext.requestMicrophonePermission();
  assert.deepEqual(probeArgs, [[linuxContext.ipc, "linux"]]);
  assert.equal(linuxContext.linuxMicrophoneOutcome, "no-device");
});

test("linux Settings displays failed probe outcomes without hiding the check button", async () => {
  for (const [outcome, expectedKey, expectedOk] of [
    ["no-device", "microphoneAccess.unavailable", false],
    ["error", "microphoneAccess.error", false],
    ["ok", "settings.permission.granted", true],
    [null, "settings.permission.granted", true],
  ]) {
    const label = { textContent: "", className: "" };
    let hiddenValue = null;
    const button = { classList: { toggle: (_cls, force) => { hiddenValue = force; }, remove() {} } };
    const c = vm.createContext({
      ipc: { invoke: async () => ({ status: "granted" }) },
      currentSettings: { os: "linux" },
      microphoneProbeBusy: false,
      microphoneRefreshVersion: 0,
      linuxMicrophoneOutcome: outcome,
      document: { getElementById: (id) => (id === "permissionStatus" ? label : button) },
      translate: (s) => s,
      permissionState: {},
      renderPermissionSummary() {},
      console,
    });
    vm.runInContext(extractFunction("./settings.js", "checkMicrophonePermissionStatus"), c);
    const ok = await c.checkMicrophonePermissionStatus();
    assert.equal(ok, expectedOk);
    assert.equal(label.textContent, expectedKey);
    assert.equal(label.className, expectedOk ? "permission-status granted" : "permission-status denied");
    assert.equal(hiddenValue, expectedOk);
  }
});
