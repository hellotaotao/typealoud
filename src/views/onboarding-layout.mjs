// Keep hardware presentation separate from persisted engine intent and readiness.
export function onboardingSteps(os, polishRelay = true) {
  // The shortcut step follows Accessibility: on macOS the key can't be heard,
  // and so can't be tested, until that permission is granted. The polish page
  // offers TypeAloud's free relay, so it waits until the relay is live.
  return ["welcome", "privacy", "engine", ...(polishRelay ? ["polish"] : []), "microphone", ...(os === "macos" ? ["accessibility"] : []), "shortcut", "practice"];
}

export function onboardingEngineLayout(localTier, nemotronSupported) {
  // Qwen 1.7B is a size inside the Qwen engine, offered from Settings once the
  // machine has shown it is fast enough; first-run only chooses local or cloud.
  const small = { value: "local-qwen", recommended: true };
  // OpenRouter is the main cloud choice: cheaper than OpenAI, and its MAI model
  // was more accurate in the 2026-11 comparison (docs/cloud-transcription.md).
  const cloud = { value: "openrouter" };
  const more = [{ value: "openai" }, ...(nemotronSupported ? [{ value: "local-nemotron" }] : [])];
  if (localTier === "cloud-default") {
    return { main: [{ ...cloud, note: "cloudDefault" }, { ...small, note: "localSlow" }], more };
  }
  return { main: [small, cloud], more };
}

export function onboardingEngineState(settings, statuses) {
  const valid = ["local", "openai", "openrouter"].includes(settings?.provider);
  const ready = valid && settings.engineReady === true;
  const downloading = settings?.provider === "local" && statuses[settings.model]?.state === "downloading";
  return { selected: ready || downloading, ready };
}

// Setup downloads the chosen Qwen model without a click: a new install otherwise
// leaves the guide with nothing that can transcribe. A machine that defaults to
// the cloud has another provider here, so nothing starts until its user picks
// local. `declined` means the user stopped a download; that stands.
export function onboardingAutoDownload(settings, status, { step, steps, declined }) {
  return settings?.onboardingCompleted === false &&
    settings.localCapable === true &&
    settings.provider === "local" &&
    /^qwen/.test(settings.model || "") &&
    ["absent", "partial"].includes(status?.state) &&
    steps.indexOf(step) >= steps.indexOf("engine") &&
    !declined;
}

// Where an unfinished guide reopens: the step it was left on, or the engine step
// when that was passed without an engine and no download will fix it by itself.
export function onboardingResumeStep(steps, { step, engineReady, downloads }) {
  if (!steps.includes(step)) return "welcome";
  const pastEngine = steps.indexOf(step) > steps.indexOf("engine");
  return pastEngine && !engineReady && !downloads ? "engine" : step;
}
