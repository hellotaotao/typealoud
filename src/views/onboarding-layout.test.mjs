import assert from "node:assert/strict";
import test from "node:test";

const module = await import("./onboarding-layout.mjs").catch(() => ({}));
const small = "local-qwen", large = "local-qwen-large", nemotron = "local-nemotron";

test("onboarding uses named steps, with engine before permissions and no non-macOS Accessibility", () => {
  assert.equal(typeof module.onboardingSteps, "function", "named-step policy must exist");
  assert.deepEqual(module.onboardingSteps("macos"), ["welcome", "privacy", "engine", "polish", "microphone", "accessibility", "shortcut", "practice"]);
  for (const os of ["windows", "linux"]) assert.deepEqual(module.onboardingSteps(os), ["welcome", "privacy", "engine", "polish", "microphone", "shortcut", "practice"]);
  assert.deepEqual(module.onboardingSteps("macos", false), ["welcome", "privacy", "engine", "microphone", "accessibility", "shortcut", "practice"]);
});

test("onboarding offers Qwen and OpenRouter up front, OpenAI and Nemotron under more, and never 1.7B", () => {
  assert.equal(typeof module.onboardingEngineLayout, "function", "tier layout policy must exist");
  for (const [tier, main] of [
    ["qwen", [small, "openrouter"]],
    ["cloud-default", ["openrouter", small]],
  ]) {
    const layout = module.onboardingEngineLayout(tier, true);
    assert.deepEqual(layout.main.map(card => card.value), main);
    assert.deepEqual(layout.more.map(card => card.value), ["openai", nemotron]);
    const cards = [...layout.main, ...layout.more];
    assert.deepEqual(cards.filter(card => card.recommended).map(card => card.value), [small]);
    assert.equal(cards.some(card => card.value === large), false);
    assert.equal(module.onboardingEngineLayout(tier, false).more.some(card => card.value === nemotron), false);
  }
  assert.deepEqual(module.onboardingEngineLayout("unknown", false), module.onboardingEngineLayout("qwen", false));
});

test("selected downloading local engine permits Next but never unlocks practice", () => {
  assert.equal(typeof module.onboardingEngineState, "function", "selection and readiness must be separate");
  const settings = {provider: "local", model: "qwen", engineReady: false};
  assert.deepEqual(module.onboardingEngineState(settings, {qwen:{state:"downloading"}}), {selected: true, ready: false});
  for (const state of ["absent", "partial", "error"]) assert.deepEqual(module.onboardingEngineState(settings, {qwen:{state}}), {selected:false, ready:false});
  assert.deepEqual(module.onboardingEngineState({...settings, engineReady:true}, {qwen:{state:"ready"}}), {selected:true,ready:true});
  assert.deepEqual(module.onboardingEngineState({provider:"openrouter",engineReady:false}, {qwen:{state:"downloading"}}), {selected:false,ready:false});
});

const steps = module.onboardingSteps("windows", false);
const fresh = { onboardingCompleted: false, localCapable: true, provider: "local", model: "qwen3-asr-0.6b-q8_0", engineReady: false };

test("setup downloads the chosen local model by itself, but only once the user could have read why", () => {
  const auto = (settings = {}, status = { state: "absent" }, at = {}) =>
    module.onboardingAutoDownload({ ...fresh, ...settings }, status, { step: "engine", steps, declined: false, ...at });
  assert.equal(auto(), true);
  assert.equal(auto({}, { state: "partial" }, { step: "practice" }), true, "an interrupted download resumes on a later step");
  for (const step of ["welcome", "privacy"]) assert.equal(auto({}, { state: "absent" }, { step }), false, step);
  for (const state of ["ready", "downloading", "error"]) assert.equal(auto({}, { state }), false, state);
  assert.equal(auto({}, null), false, "an unknown status must not start anything");
  assert.equal(auto({ provider: "openrouter", model: "qwen/qwen3-asr-1.7b" }), false, "weak machines default to the cloud");
  assert.equal(auto({ model: "nemotron-3.5" }), false);
  assert.equal(auto({ localCapable: false }), false);
  assert.equal(auto({ onboardingCompleted: true }), false, "Help replays the guide without downloading");
  assert.equal(auto({}, { state: "partial" }, { declined: true }), false, "a stopped download stays stopped");
});

test("an unfinished guide reopens where it was left, or at the engine when that is what is missing", () => {
  const resume = (state) => module.onboardingResumeStep(steps, { engineReady: false, downloads: false, ...state });
  assert.equal(resume({ step: undefined }), "welcome");
  assert.equal(resume({ step: "accessibility" }), "welcome", "a step this platform does not have");
  assert.equal(resume({ step: "privacy" }), "privacy");
  assert.equal(resume({ step: "practice" }), "engine");
  assert.equal(resume({ step: "practice", downloads: true }), "practice");
  assert.equal(resume({ step: "shortcut", engineReady: true }), "shortcut");
});
