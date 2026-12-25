(function () {
  // Capture results are observations, not permanent OS permission grants.
  function outcomeForError(error) {
    if (["NotAllowedError", "PermissionDeniedError"].includes(error?.name)) return "denied";
    if (error?.name === "NotFoundError") return "no-device";
    return "error";
  }

  async function report(ipc, os, outcome) {
    if (os !== "windows") return null;
    try {
      return await ipc.invoke("report-microphone-capture", outcome);
    } catch (error) {
      console.warn("Failed to report microphone capture:", error);
      return null;
    }
  }

  async function open(ipc, os, constraints) {
    try {
      const stream = await navigator.mediaDevices.getUserMedia(constraints);
      // Reporting must not delay recording startup or take ownership of its stream.
      void report(ipc, os, "ok");
      return stream;
    } catch (error) {
      void report(ipc, os, outcomeForError(error));
      throw error;
    }
  }

  // WebKitGTK cannot record, and ALSA always lists a "default" device, so a
  // missing one shows up only when it is opened. A stream that opens but never
  // delivers audio is not a pass; a sound server can take over a second to start,
  // so silence gets one longer try.
  async function probeLinux(ipc) {
    try {
      for (const seconds of [1, 3]) {
        const summary = await ipc.invoke("probe-native-capture", seconds);
        if (!/\bin_samples=0\b/.test(summary)) return "ok";
      }
      console.warn("Linux microphone probe got no audio");
      return "error";
    } catch (error) {
      const message = error?.message || String(error);
      if (/no default input device|no longer available|unplugged|no such (file|device)/i.test(message)) {
        return "no-device";
      }
      console.warn("Linux microphone probe failed:", error);
      return "error";
    }
  }

  async function probe(ipc, os) {
    if (os === "linux") return probeLinux(ipc);
    let stream;
    let outcome = "ok";
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: {
        echoCancellation: false, noiseSuppression: false, autoGainControl: false,
      } });
    } catch (error) {
      outcome = outcomeForError(error);
    } finally {
      stream?.getTracks().forEach((track) => track.stop());
    }
    // Stop the permission probe before any IPC await. Nothing is encoded or uploaded.
    await report(ipc, os, outcome);
    return outcome;
  }

  window.TypeAloudMicrophone = { open, probe, report };
})();
