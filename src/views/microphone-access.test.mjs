import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

function micHarness(getUserMedia, invoke = async () => ({ status: "granted" }), { timers } = {}) {
  const warns = [];
  const scheduled = [];
  let nextTimerId = 1;
  const fakeSetTimeout = timers
    ? (fn, ms) => {
        const id = nextTimerId++;
        scheduled.push({ id, fn, ms, cleared: false });
        return id;
      }
    : setTimeout;
  const fakeClearTimeout = timers
    ? (id) => {
        const entry = scheduled.find((item) => item.id === id);
        if (entry) entry.cleared = true;
      }
    : clearTimeout;
  const context = vm.createContext({
    window: {},
    navigator: { mediaDevices: { getUserMedia } },
    console: { warn: (...args) => warns.push(args) },
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
  });
  vm.runInContext(readFileSync(new URL("./microphone-access.js", import.meta.url), "utf8"), context);
  return { mic: context.window.TypeAloudMicrophone, ipc: { invoke }, warns, scheduled };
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

test("linux probe distinguishes silent zero-peak streams from active audio and empty captures", async () => {
  const cases = [
    {
      summaries: [
        "device=default in_rate=44100 in_samples=44100 out_samples=16000 peak=0.0000 env_db=-96",
        "device=default in_rate=44100 in_samples=132300 out_samples=48000 peak=0.0000 env_db=-96",
      ],
      expected: "silent",
      seconds: [1, 3],
      warns: 0,
    },
    {
      summaries: [
        "device=default in_rate=44100 in_samples=44100 out_samples=16000 peak=0.0000 env_db=-96",
        "device=default in_rate=44100 in_samples=132300 out_samples=48000 peak=0.0123 env_db=-40",
      ],
      expected: "ok",
      seconds: [1, 3],
      warns: 0,
    },
    {
      summaries: [
        "device=default in_rate=44100 in_samples=0 out_samples=0 peak=0.0000 env_db=-96",
        "device=default in_rate=44100 in_samples=0 out_samples=0 peak=0.0000 env_db=-96",
      ],
      expected: "error",
      seconds: [1, 3],
      warns: 1,
    },
    {
      summaries: [
        "device=default in_rate=44100 in_samples=44100 out_samples=16000 peak=0.0000 env_db=-96",
        "device=default in_rate=44100 in_samples=0 out_samples=0 peak=0.0000 env_db=-96",
      ],
      expected: "silent",
      seconds: [1, 3],
      warns: 0,
    },
  ];
  for (const { summaries, expected, seconds, warns: expectedWarns } of cases) {
    const asked = [];
    const { mic, ipc, warns } = micHarness(
      async () => assert.fail("linux probe must not call getUserMedia"),
      async (_cmd, value) => {
        asked.push(value);
        return summaries[asked.length - 1];
      }
    );
    assert.equal(await mic.probe(ipc, "linux"), expected);
    assert.deepEqual(asked, seconds);
    assert.equal(warns.length, expectedWarns);
  }
});

test("linux probe clears timer on completion and times out at 8s without second try or late rejection leak", async () => {
  // Clears timer when probe resolves first.
  {
    const { mic, ipc, warns, scheduled } = micHarness(
      async () => assert.fail("linux probe must not call getUserMedia"),
      async () => "device=default in_rate=44100 in_samples=44100 out_samples=16000 peak=0.0123 env_db=-40",
      { timers: true }
    );
    assert.equal(await mic.probe(ipc, "linux"), "ok");
    assert.equal(warns.length, 0);
    assert.equal(scheduled.length, 1);
    assert.equal(scheduled[0].ms, 8000);
    assert.equal(scheduled[0].cleared, true);
  }

  // Hanging invoke times out once with one warning and never starts the second try.
  {
    let resolveFirst;
    const asked = [];
    const { mic, ipc, warns, scheduled } = micHarness(
      async () => assert.fail("linux probe must not call getUserMedia"),
      (_cmd, seconds) => {
        asked.push(seconds);
        return new Promise((resolve) => {
          resolveFirst = resolve;
        });
      },
      { timers: true }
    );
    const pending = mic.probe(ipc, "linux");
    assert.equal(scheduled.length, 1);
    assert.equal(scheduled[0].ms, 8000);
    scheduled[0].fn();
    assert.equal(await pending, "error");
    assert.equal(warns.length, 1);
    assert.equal(scheduled[0].cleared, true);
    assert.deepEqual(asked, [1]);

    // Resolving the stale first invoke after timeout must not start the 3s retry.
    resolveFirst("device=default in_rate=44100 in_samples=0 out_samples=0 peak=0.0000");
    await new Promise(setImmediate);
    assert.deepEqual(asked, [1]);
    assert.equal(warns.length, 1);
  }

  // Late rejection after timeout is swallowed without unhandledRejection or extra warning.
  {
    let rejectFirst;
    const unhandled = [];
    const onUnhandled = (reason) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);
    try {
      const asked = [];
      const { mic, ipc, warns, scheduled } = micHarness(
        async () => assert.fail("linux probe must not call getUserMedia"),
        (_cmd, seconds) => {
          asked.push(seconds);
          return new Promise((_resolve, reject) => {
            rejectFirst = reject;
          });
        },
        { timers: true }
      );
      const pending = mic.probe(ipc, "linux");
      scheduled[0].fn();
      assert.equal(await pending, "error");
      assert.equal(warns.length, 1);
      rejectFirst(new Error("sound server died"));
      await new Promise(setImmediate);
      assert.deepEqual(asked, [1]);
      assert.equal(warns.length, 1);
      assert.deepEqual(unhandled, []);
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }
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
    ["silent", "microphoneAccess.silent", false],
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
