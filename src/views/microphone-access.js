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

  const LINUX_PROBE_TIMEOUT_MS = 8000;

  // WebKitGTK cannot record, and ALSA always lists a "default" device, so a
  // missing one shows up only when it is opened. A stream that opens but never
  // delivers audio is not a pass; a sound server can take over a second to start,
  // so silence gets one longer try.
  async function probeLinux(ipc) {
    let settled = false;
    let timedOut = false;
    let timerId = null;
    const timeoutPromise = new Promise((resolve) => {
      timerId = setTimeout(() => {
        if (settled) return;
        settled = true;
        timedOut = true;
        console.warn("Linux microphone probe timed out");
        resolve("error");
      }, LINUX_PROBE_TIMEOUT_MS);
    });

    const runProbe = async () => {
      try {
        let sawSamples = false;
        for (const seconds of [1, 3]) {
          if (timedOut) return "error";
          const summary = await ipc.invoke("probe-native-capture", seconds);
          if (timedOut) return "error";
          const text = String(summary || "");
          const hasSamples = !/\bin_samples=0\b/.test(text);
          const peakMatch = text.match(/\bpeak=([^\s]+)/);
          const peak = peakMatch ? Number(peakMatch[1]) : Number.NaN;
          // Summaries without a parseable peak (older format) count by in_samples alone.
          const hasSignal = Number.isFinite(peak) ? peak !== 0 : true;
          if (hasSamples) sawSamples = true;
          if (hasSamples && hasSignal) return "ok";
        }
        if (sawSamples) return "silent";
        console.warn("Linux microphone probe got no audio");
        return "error";
      } catch (error) {
        if (timedOut) return "error";
        const message = error?.message || String(error);
        if (/no default input device|no longer available|unplugged|no such (file|device)/i.test(message)) {
          return "no-device";
        }
        console.warn("Linux microphone probe failed:", error);
        return "error";
      } finally {
        settled = true;
      }
    };

    try {
      return await Promise.race([runProbe(), timeoutPromise]);
    } finally {
      if (timerId !== null) clearTimeout(timerId);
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
