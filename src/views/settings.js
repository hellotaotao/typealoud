(function () {
let ipc = null;
let initI18n = () => "en";
let setLanguage = () => "en";
let applyI18n = () => {};
let t = (key) => key;

if (typeof document !== "undefined" && document.documentElement) {
  document.documentElement.setAttribute("data-settings-js-ran", "1");
}

const READY_TIMEOUT_MS = 3000;
const READY_POLL_MS = 25;
const THEME_PREFS = new Set(["auto", "midnight", "elegant"]);
const QWEN_LOCAL_MODEL = "qwen3-asr-0.6b-q8_0";
const QWEN_LARGE_LOCAL_MODEL = "qwen3-asr-1.7b-q8_0";
const NEMOTRON_LOCAL_MODEL = "nemotron-3.5-asr-streaming-0.6b-q8_0";
const LOCAL_QWEN_PROVIDER = "local-qwen";
const LOCAL_QWEN_LARGE_PROVIDER = "local-qwen-large";
const LOCAL_NEMOTRON_PROVIDER = "local-nemotron";
let currentThemePref = "elegant";

// First entry per provider is the effective default when switching provider
// (the rebuilt <select> lands on it) — keep it in sync with the backend
// default (settings.rs default_model / save_onboarding_api_key /
// perform_transcription_request's empty-model fallback). `recommended` adds a
// localized "★ 推荐" tag to the label.
//
// OpenAI is deliberately ONE row. `gpt-transcribe` ($0.0045/min, 2026-07-28)
// dominates the three models dropped on 2026-09-06:
//   - gpt-4o-transcribe ($0.006/min) — dearer, and measured WORST of the family
//     on Chinese punctuation (0/1/0 marks vs mini's 6/8/7, 2026-07-07).
//   - whisper-1 ($0.006/min) — dearer, oldest, collapses the same way, worst
//     prompt-leak offender.
//   - gpt-4o-mini-transcribe ($0.003/min) — the only real trade-off, and it
//     lost on quality: measured head-to-head 2026-09-07 (same 20 s run-on zh
//     clip, 3 reps each, both deterministic, both 92/92 words correct), it
//     emits HALF-WIDTH ASCII commas into Chinese text and runs the whole
//     utterance together as one sentence, where gpt-transcribe emits proper
//     full-width ，。 and segments it into two. scrub.rs does no width
//     normalization, so that lands in the user's document verbatim. The 33%
//     saving is ~$0.68/month at 15 min/day of real audio — not worth it.
const modelOptions = {
  // OpenRouter: chosen in the 2026-11 comparison (docs/cloud-transcription.md).
  // Keep in sync with settings.rs OPENROUTER_MODELS.
  openrouter: [
    { value: "qwen/qwen3-asr-1.7b", labelKey: "settings.model.options.qwenCloud", recommended: true },
    { value: "microsoft/mai-transcribe-2", labelKey: "settings.model.options.maiTranscribe" },
  ],
  openai: [
    { value: "gpt-transcribe", labelKey: "settings.model.options.gptTranscribe", recommended: true },
  ],
};

let currentSettings = {};
const engineCloudDrafts = new Map();
let expandedEngineProvider = null;
let pageEventsBound = false;
let shortcutSyncBound = false;
let shortcutPicker = null;
let linuxInputSyncBound = false;
let linuxTypingPanel = null;
let themeSyncBound = false;
let pendingAccessibilityRecheck = false;
let accessibilityRecheckTimer = null;
let settingsInitialized = false;
let activeSettingsTab = "dictation";

// Keep primary dictation controls together; low-frequency setup is collapsible.
const SETTINGS_TABS = ["dictation", "text", "app"];

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function translate(key, vars) {
  try {
    return typeof t === "function" ? t(key, vars) : key;
  } catch {
    return key;
  }
}

function normalizeThemePref(value) {
  return THEME_PREFS.has(value) ? value : "elegant";
}

function systemPrefersDark() {
  return !!(window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches);
}

function concreteTheme(pref) {
  const normalized = normalizeThemePref(pref);
  return normalized === "auto" ? (systemPrefersDark() ? "midnight" : "elegant") : normalized;
}

function applyTheme(value) {
  currentThemePref = normalizeThemePref(value);
  document.documentElement.setAttribute("data-theme", concreteTheme(currentThemePref));
}

function watchSystemTheme() {
  if (!window.matchMedia) {
    return;
  }
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
    if (currentThemePref === "auto") {
      document.documentElement.setAttribute("data-theme", concreteTheme(currentThemePref));
    }
  });
}

function getDependencies() {
  const bridge = window.__TYPEALOUD_IPC__;
  const i18nApi = window.TypeAloudI18n;

  if (
    bridge &&
    typeof bridge.invoke === "function" &&
    typeof bridge.on === "function" &&
    i18nApi &&
    typeof i18nApi.initI18n === "function" &&
    typeof i18nApi.setLanguage === "function" &&
    typeof i18nApi.applyI18n === "function" &&
    typeof i18nApi.t === "function"
  ) {
    return { bridge, i18nApi };
  }

  return null;
}

async function waitForDependencies() {
  const deadline = Date.now() + READY_TIMEOUT_MS;

  while (Date.now() < deadline) {
    const dependencies = getDependencies();
    if (dependencies) {
      return dependencies;
    }
    await delay(READY_POLL_MS);
  }

  return getDependencies();
}

async function initializeDependencies() {
  if (ipc) {
    return;
  }

  const dependencies = getDependencies() || (await waitForDependencies());
  if (!dependencies) {
    throw new Error("settings runtime dependencies unavailable");
  }

  ipc = dependencies.bridge;
  ({ initI18n, setLanguage, applyI18n, t } = dependencies.i18nApi);
}

// Keep the original selects as value holders; buttons use the same change path.
function renderSettingChoices() {
  for (const id of ["uiLanguageSelect", "themeSelect", "modelSelect"]) {
    const select = document.getElementById(id);
    if (!select) continue;
    let group = document.getElementById(`${id}Choices`);
    if (!group) {
      group = document.createElement("div");
      group.id = `${id}Choices`;
      group.className = id === "themeSelect" ? "theme-choices" : "segmented-choices";
      group.setAttribute("role", "group");
      select.after(group);
      select.hidden = true;
      select.addEventListener("change", renderSettingChoices);
    }
    group.setAttribute("aria-label", select.title);
    const order = id === "themeSelect" ? ["auto", "elegant", "midnight"]
      : id === "uiLanguageSelect" ? ["auto", "zh", "zh-Hant", "en"] : null;
    const options = Array.from(select.options);
    if (order) options.sort((a, b) => order.indexOf(a.value) - order.indexOf(b.value));
    if (id === "modelSelect") {
      renderModelChoices(select, group, options);
      continue;
    }
    const signature = options.map(option => option.value).join("|");
    if (group.dataset.options !== signature) {
      group.replaceChildren();
      group.dataset.options = signature;
      for (const option of options) {
        const button = document.createElement("button");
        button.type = "button";
        button.dataset.value = option.value;
        button.className = "setting-choice";
        if (id === "themeSelect") {
          const swatch = document.createElement("span");
          swatch.className = `theme-swatch theme-swatch-${option.value}`;
          swatch.setAttribute("aria-hidden", "true");
          button.appendChild(swatch);
        }
        const label = document.createElement("span");
        label.className = "choice-label";
        button.appendChild(label);
        button.addEventListener("click", () => {
          if (select.value === button.dataset.value) return;
          select.value = button.dataset.value;
          select.dispatchEvent(new Event("change", { bubbles: true }));
        });
        group.appendChild(button);
      }
    }
    for (const button of group.children) {
      const option = options.find(option => option.value === button.dataset.value);
      const modelLabels = {
        "qwen/qwen3-asr-1.7b": "Qwen3-ASR 1.7B",
        "microsoft/mai-transcribe-2": "MAI-Transcribe-2",
        "gpt-transcribe": "GPT Transcribe",
      };
      button.querySelector(".choice-label").textContent = id === "modelSelect"
        ? modelLabels[option.value] || option.textContent : option.textContent;
      button.title = option.textContent;
      button.setAttribute("aria-pressed", String(button.dataset.value === select.value));
      button.disabled = select.disabled;
    }
  }
}

// OpenAI's rate is from its model page; OpenRouter's are the per-second
// prices it billed in the 2026-11 comparison.
// https://developers.openai.com/api/docs/models/gpt-transcribe
// https://openrouter.ai/models?output_modalities=transcription
function renderModelChoices(select, group, options) {
  const single = options.length === 1;
  const hint = select.closest(".setting-item")?.querySelector(".setting-description");
  if (hint) {
    const key = single ? "settings.modelSingleHint" : "settings.modelMultipleHint";
    hint.setAttribute("data-i18n", key);
    hint.textContent = translate(key);
  }
  const signature = options.map(option => option.value).join("|");
  group.className = single ? "model-info" : "segmented-choices model-choices";
  if (group.dataset.options !== signature) {
    group.replaceChildren();
    group.dataset.options = signature;
    for (const option of options) {
      const item = document.createElement(single ? "div" : "button");
      item.dataset.value = option.value;
      item.className = single ? "model-summary" : "setting-choice model-choice";
      if (!single) {
        item.type = "button";
        item.addEventListener("click", () => {
          if (select.value === item.dataset.value) return;
          select.value = item.dataset.value;
          select.dispatchEvent(new Event("change", { bubbles: true }));
        });
      }
      for (const className of ["model-name", "model-recommended", "model-price", "model-detail"]) {
        const span = document.createElement("span");
        span.className = className;
        item.appendChild(span);
      }
      group.appendChild(item);
    }
  }
  const metadata = {
    "gpt-transcribe": ["GPT Transcribe", "modelOpenaiPrice", "modelOpenaiDetail"],
    "qwen/qwen3-asr-1.7b": ["Qwen3-ASR 1.7B", "modelQwenCloudPrice", "modelQwenCloudDetail"],
    "microsoft/mai-transcribe-2": ["MAI-Transcribe-2", "modelMaiPrice", "modelMaiDetail"],
  };
  for (const item of group.children) {
    const value = item.dataset.value;
    const data = metadata[value] || [value, "", ""];
    item.querySelector(".model-name").textContent = data[0];
    item.querySelector(".model-price").textContent = data[1] ? translate(`settings.${data[1]}`) : "";
    item.querySelector(".model-detail").textContent = data[2] ? translate(`settings.${data[2]}`) : "";
    const recommended = item.querySelector(".model-recommended");
    recommended.hidden = value !== "qwen/qwen3-asr-1.7b";
    recommended.textContent = translate("settings.engine.recommended");
    if (!single) {
      item.setAttribute("aria-pressed", String(value === select.value));
      item.disabled = select.disabled;
    }
  }
}

function updateModelOptions(provider) {
  const select = document.getElementById("modelSelect");
  if (!select) {
    return;
  }

  select.innerHTML = "";
  (modelOptions[provider] || []).forEach((opt) => {
    const option = document.createElement("option");
    option.value = opt.value;
    const label = opt.labelKey ? translate(opt.labelKey) : opt.label || opt.value;
    option.textContent = opt.recommended
      ? `${label} · ${translate("settings.model.recommendedTag")}`
      : label;
    select.appendChild(option);
  });
  renderSettingChoices();
}

const QWEN_CHOICES = [LOCAL_QWEN_PROVIDER, LOCAL_QWEN_LARGE_PROVIDER];
const QWEN_SIZE_SPECS = {
  [LOCAL_QWEN_PROVIDER]: { label: "0.6B", noteKey: "settings.engine.qwenSize.smallNote", download: "~1.0 GB", memory: "~1.4 GB" },
  [LOCAL_QWEN_LARGE_PROVIDER]: { label: "1.7B", noteKey: "settings.engine.qwenSize.largeNote", download: "~2.5 GB", memory: "~2.9 GB" },
};
// The 1.7B suggestion is based on how fast 0.6B actually runs here, not on
// the chip name. 1.7B decodes about 2.2x slower than 0.6B (M4 measurements
// in docs/local-asr.md). The wait is quoted for one 15-second sentence.
const QWEN_LARGE_SLOWDOWN = 2.2;
const QWEN_SENTENCE_SECONDS = 15;
const QWEN_SUGGEST_MAX_WAIT_SECONDS = 1.5;
const QWEN_SLOW_WAIT_SECONDS = 3;
const QWEN_MIN_SMALL_SAMPLES = 10;
const QWEN_MIN_LARGE_SAMPLES = 5;
// Measured decode speed per model: { [model]: { samples, medianRtf } }.
let qwenSpeed = {};

function isQwenChoice(choice) {
  return QWEN_CHOICES.includes(choice);
}

function qwenChoice() {
  if (isQwenChoice(expandedEngineProvider)) return expandedEngineProvider;
  const active = providerForSettings(currentSettings);
  if (isQwenChoice(active)) return active;
  return currentSettings.qwenModel === QWEN_LARGE_LOCAL_MODEL ? LOCAL_QWEN_LARGE_PROVIDER : LOCAL_QWEN_PROVIDER;
}

// Seconds to wait after releasing the key for one 15-second sentence, from
// this machine's own dictations. A size with too few samples of its own is
// estimated from the other one; null until there is enough to go on.
function qwenWaitEstimate(speed, model) {
  const small = speed?.[QWEN_LOCAL_MODEL];
  const large = speed?.[QWEN_LARGE_LOCAL_MODEL];
  const enough = (entry, minimum) => entry && entry.samples >= minimum && Number.isFinite(entry.medianRtf);
  let rtf = null;
  if (model === QWEN_LARGE_LOCAL_MODEL) {
    if (enough(large, QWEN_MIN_LARGE_SAMPLES)) rtf = large.medianRtf;
    else if (enough(small, QWEN_MIN_SMALL_SAMPLES)) rtf = small.medianRtf * QWEN_LARGE_SLOWDOWN;
  } else if (enough(small, QWEN_MIN_SMALL_SAMPLES)) {
    rtf = small.medianRtf;
  } else if (enough(large, QWEN_MIN_LARGE_SAMPLES)) {
    rtf = large.medianRtf / QWEN_LARGE_SLOWDOWN;
  }
  return rtf === null ? null : rtf * QWEN_SENTENCE_SECONDS;
}

// "suggest": 0.6B is in use, 1.7B is not downloaded, and 1.7B would still
// answer quickly here. "slow": 1.7B is in use and keeps people waiting.
function qwenSizeAdvice(speed, activeModel, largeState) {
  if (activeModel === QWEN_LOCAL_MODEL && !["ready", "downloading"].includes(largeState)) {
    const small = speed?.[QWEN_LOCAL_MODEL];
    const wait = small?.samples >= QWEN_MIN_SMALL_SAMPLES ? qwenWaitEstimate(speed, QWEN_LARGE_LOCAL_MODEL) : null;
    if (wait !== null && wait <= QWEN_SUGGEST_MAX_WAIT_SECONDS) return "suggest";
  }
  if (activeModel === QWEN_LARGE_LOCAL_MODEL) {
    const large = speed?.[QWEN_LARGE_LOCAL_MODEL];
    if (large?.samples >= QWEN_MIN_LARGE_SAMPLES && large.medianRtf * QWEN_SENTENCE_SECONDS > QWEN_SLOW_WAIT_SECONDS) {
      return "slow";
    }
  }
  return "";
}

function engineStatus(entry) {
  if (entry.local) {
    const status = localModelStatuses.get(localModelForProvider(entry.value));
    if (!status) return { key: "settings.permission.checking", tone: "busy" };
    if (status.state === "unknown") return { key: "settings.flow.unavailable", tone: "warn" };
    if (status.state === "ready") return { key: "settings.engine.status.ready", tone: "ok" };
    if (status.state === "downloading") return { key: "settings.engine.status.downloading", tone: "busy" };
    if (status.state === "broken") return { key: "settings.engine.status.broken", tone: "warn" };
    return { key: "settings.engine.status.needsDownload", tone: "warn" };
  }
  return !keyProblem(entry.value)
    ? { key: "settings.engine.status.keySet", tone: "ok" }
    : { key: "settings.engine.status.needsKey", tone: "warn" };
}

const byId = id => document.getElementById(id);
const flowText = (key, vars) => translate(`settings.flow.${key}`, vars);
let connection = null;
let pendingSettingsTarget = null;
let lastPolishProvider = null;

function blockedKey(provider, key) {
  return provider === "openrouter" ? !key.startsWith("sk-or-") : key.startsWith("sk-or-");
}

function keyUsage(provider) {
  const transcribes = currentSettings.provider === provider;
  const polishes = currentSettings.polishEnabled && currentSettings.polishMode === provider;
  return transcribes ? (polishes ? "both" : "transcription") : polishes ? "polish" : "unused";
}

// Suggest reuse once. Never follow later changes to the other feature.
function suggestProvider(kind, settings) {
  const polish = kind === "polish";
  const previous = settings.polishMode;
  if (polish && KEY_PROVIDER_NAMES[previous] &&
      (settings.polishEnabled || (previous === lastPolishProvider && !keyProblem(previous)))) return previous;
  if (!polish && settings.provider !== "local") return settings.provider;
  if (polish && settings.polishRelayEnabled && previous === "typealoud") return previous;
  const other = polish ? settings.provider : settings.polishEnabled && previous;
  return [other, previous, "openrouter", "openai"].find(p => KEY_PROVIDER_NAMES[p] && !keyProblem(p)) || "openrouter";
}

function keyProblem(provider, key = storedKey(provider)) {
  if (provider === "typealoud") return "";
  if (!key) return "missing";
  if (rejectedKeys.has(provider) || blockedKey(provider, key)) return "rejected";
  return "";
}

function polishModelName(model) {
  return translate(model === "terra" ? "settings.polish.modelTerra" : "settings.polish.modelLuna");
}

function renderPolishFields() {
  if (!byId("polishBadge")) return;
  const { polishEnabled: enabled, polishMode: provider, polishModel, removeFillerWords } = currentSettings;
  const style = normalizePolishStyle(currentSettings.polishStyle);
  const relay = provider === "typealoud";
  const problem = enabled && keyProblem(provider);
  const paused = enabled && (currentSettings.polishPaused || problem === "missing");
  const active = enabled && !paused && !problem;
  if (active) lastPolishProvider = provider;
  const name = KEY_PROVIDER_NAMES[provider];
  const shared = provider === currentSettings.provider;
  const badge = byId("polishBadge");
  badge.textContent = flowText(paused ? "paused" : problem ? "check" : !enabled ? "off" : relay ? "on" : style);
  badge.classList.toggle("warn", !!(paused || problem));
  badge.classList.toggle("inactive", !enabled);
  byId("polishDescription").textContent = !enabled ? flowText("description")
    : problem ? flowText(problem, { provider: name })
    : paused ? flowText("polishRefused", { provider: name })
    : relay ? translate("settings.polish.modeTypeAloud")
    : [name, polishModelName(polishModel), shared && flowText("shared")].filter(Boolean).join(" · ");
  byId("editPolish").textContent = flowText(problem ? "repair" : paused ? "resume" : enabled ? "adjust" : "enable");
  byId("editPolish").classList.toggle("btn-secondary", !!active);
  byId("polishStyleGroup").hidden = !enabled;
  byId("polishStyleChoices").hidden = byId("polishStyleLabel").hidden = relay || !active;
  byId("polishStyleChoices").querySelectorAll("button").forEach(button => {
    button.setAttribute("aria-pressed", String(button.dataset.polishStyle === style));
    button.title = translate(`settings.polish.style${button.dataset.polishStyle[0].toUpperCase() + button.dataset.polishStyle.slice(1)}Desc`);
  });
  const local = currentSettings.provider === "local";
  const audio = local ? flowText("audioLocal") : flowText("audioCloud", { provider: KEY_PROVIDER_NAMES[currentSettings.provider] });
  const sendsText = enabled && !paused && (relay || !!storedKey(provider));
  byId("flowIcon").textContent = local && !sendsText ? "lock" : "cloud_queue";
  byId("flowPrivacy").textContent = local && !sendsText ? flowText("offline")
    : [audio, sendsText ? flowText(provider) : flowText("noPolish")].join(" ");
  byId("flowResult").textContent = flowText(active ? "example_" + (relay ? "standard" : style)
    : removeFillerWords === false ? "raw" : "clean");
}

function saveConnection(provider, key, usage) {
  return queueSettingsOperation(async () => {
    // One backend mutation for the key and its intended use. null reuses the
    // provider's stored key, while an empty string explicitly removes it.
    const snapshot = await ipc.invoke("set-api-key", provider, key, usage);
    if (!snapshot?.provider) throw new Error("Missing settings snapshot");
    currentSettings = snapshot;
    if (key !== null) {
      byId(KEY_INPUT_IDS[provider]).value = key;
      verifiedKeys[provider] = !!key;
      rejectedKeys.delete(provider);
    }
    toggleProviderFields(byId("providerSelect").value);
    renderEngineCards();
    renderKeyEditors();
    void renderPolishStats();
  });
}

function renderEngineCards() {
  const choice = providerForSettings(currentSettings);
  const local = currentSettings.provider === "local";
  const status = engineStatus({ value: choice, local });
  const badge = byId("transcriptionBadge");
  badge.textContent = flowText(local ? "local" : "cloud");
  badge.classList.toggle("warn", status.tone !== "ok");
  byId("transcriptionSummary").textContent = [
    !local && KEY_PROVIDER_NAMES[choice], engineTargetLabel(currentSettings),
    (local || status.tone !== "ok") && translate(status.key),
  ].filter(Boolean).join(" · ");
  renderPolishFields();
  if (connection?.kind === "transcription") {
    renderQwenSizePicker();
    renderConnection();
  }
}

function resetInput(input) {
  input.value = "";
  if (input.type === "text") toggleKeyReveal(input.parentElement.querySelector(".reveal-btn"));
}

function selectService(provider) {
  if (connection.kind === "transcription" &&
      !Array.from(byId("providerSelect").options).some(option => option.value === provider)) return;
  const input = byId("connectionInput");
  if (connection.provider !== provider) {
    resetInput(input);
    byId("connectionModels").open = false;
    byId("connectionError").textContent = "";
  }
  connection.provider = provider;
  if (connection.kind === "transcription") inspectEngine(provider);
  renderConnection();
}

function openConnection(kind, choice) {
  if (connection) return;
  engineCloudDrafts.clear();
  expandedEngineProvider = null;
  const service = suggestProvider(kind, currentSettings);
  const installed = providerForSettings(currentSettings);
  const active = installed === LOCAL_NEMOTRON_PROVIDER && !currentSettings.nemotronSupported ? qwenChoice() : installed;
  connection = {
    kind, service, provider: null, model: normalizePolishModel(currentSettings.polishModel),
    local: localModelForProvider(active) ? active : qwenChoice(), expanded: false, busy: false,
  };
  const manage = kind === "manage";
  byId("connectionError").textContent = "";
  byId("connectionTitle").textContent = flowText(manage ? "manage" : kind === "transcription"
    ? "transcription" : currentSettings.polishPaused ? "resume" : currentSettings.polishEnabled ? "adjust" : "enable");
  byId("connectionContent").hidden = manage;
  byId("apiKeysGroup").hidden = !manage;
  byId("applyConnection").hidden = manage;
  byId("cancelConnection").textContent = manage ? flowText("done") : translate("settings.apiKey.cancel");
  byId("engineAdvanced").open = false;
  byId("connectionModels").open = false;
  if (manage) resetKeyEditorStatuses();
  else {
    const target = choice === LOCAL_NEMOTRON_PROVIDER && !currentSettings.nemotronSupported ? active : choice;
    selectService(target || (kind === "transcription" ? active : service));
  }
  byId("connectionDialog").showModal();
  byId("connectionDialog").scrollTop = 0;
  byId("connectionTitle").focus({ preventScroll: true });
}

function renderConnection() {
  if (!connection || connection.kind === "manage") return;
  const { kind, provider, model, expanded, busy } = connection;
  const transcribe = kind === "transcription";
  const local = !!localModelForProvider(provider);
  const apply = byId("applyConnection");
  byId("transcriptionLocation").hidden = !transcribe;
  byId("localChoices").hidden = !local;
  byId("cloudChoices").hidden = local;
  byId("transcriptionLocation").querySelectorAll("button").forEach(button => {
    button.setAttribute("aria-pressed", String(button.dataset.location === (local ? "local" : "cloud")));
  });
  if (local) {
    const qwen = isQwenChoice(provider);
    connection.local = provider;
    if (qwen) connection.qwen = provider;
    const status = localModelStatuses.get(localModelForProvider(provider));
    byId("localFamilies").hidden = !currentSettings.nemotronSupported;
    byId("chooseQwen").setAttribute("aria-pressed", String(qwen));
    byId("chooseNemo").setAttribute("aria-pressed", String(!qwen));
    byId("nemoInfo").hidden = qwen;
    byId("qwenSizePicker").hidden = !qwen;
    const state = status?.state;
    const canDownload = ["absent", "partial", "error", "broken"].includes(state);
    apply.textContent = state === "ready" ? flowText("useLocal")
      : !canDownload ? flowText("done")
      : state === "broken" ? translate("settings.localModel.repair")
      : shouldSwitchAfterDownload() ? flowText("downloadSwitch")
      : translate(state === "partial" ? "settings.localModel.resume" : "settings.localModel.download");
    apply.disabled = busy;
    return;
  }

  connection.service = provider;
  const relay = provider === "typealoud";
  const name = KEY_PROVIDER_NAMES[provider];
  const key = !relay && storedKey(provider);
  const reusable = key && !keyProblem(provider);
  const reuse = reusable && !expanded;
  byId("connectionSaved").hidden = !reuse;
  byId("serviceOptions").hidden = !!reuse;
  byId("connectionKey").hidden = relay || !!reusable;
  const other = transcribe ? currentSettings.polishEnabled && currentSettings.polishMode : currentSettings.provider;
  const usage = p => {
    const problem = keyProblem(p);
    if (problem) return flowText(problem, { provider: KEY_PROVIDER_NAMES[p] });
    const label = !verifiedKeys[p] ? flowText("unverified")
      : p === other ? flowText(transcribe ? "reusePolish" : "reuseTranscription") : flowText("savedKey");
    return label + " · " + maskKey(storedKey(p));
  };
  if (reuse) {
    byId("savedService").textContent = name;
    byId("savedUsage").textContent = usage(provider);
  }
  byId("serviceOptions").querySelectorAll("button").forEach(button => {
    const p = button.dataset.service;
    button.setAttribute("aria-pressed", String(p === provider));
    if (p === "typealoud") button.hidden = transcribe || !currentSettings.polishRelayEnabled;
    else button.querySelector("small").textContent = usage(p);
  });
  if (!relay) {
    byId("connectionLabel").textContent = translate(`settings.apiKey.${provider}Placeholder`);
    byId("connectionImpact").textContent = provider === other ? flowText(transcribe ? "affectsPolish" : "affectsTranscription") : "";
  }
  byId("connectionModels").hidden = relay;
  byId("modelItem").hidden = !transcribe;
  byId("polishModelGroup").hidden = transcribe;
  const canChooseModel = !transcribe || modelOptions[provider]?.length > 1;
  byId("connectionModelLabel").textContent = flowText(canChooseModel ? "changeModel" : "model", {
    model: transcribe ? engineTargetLabel(inspectedEngineTarget()) : polishModelName(model),
  });
  byId("polishModelChoices").querySelectorAll("button").forEach(button => {
    button.setAttribute("aria-pressed", String(button.dataset.polishModel === model));
  });
  byId("polishModelNote").textContent = translate(model === "terra" ? "settings.polish.modelTerraDesc" : "settings.polish.modelLunaDesc");
  byId("connectionPrivacy").textContent = transcribe ? flowText("upload", { provider: name })
    : relay ? translate("settings.polish.privacyTypeAloud") : flowText(provider) + " " + flowText("billing", { provider: name });
  apply.textContent = busy ? translate("settings.apiKey.checking") : relay ? flowText("enable")
    : !reusable || !verifiedKeys[provider] ? flowText(transcribe ? "verifyTranscription" : "verifyPolish")
    : !transcribe && currentSettings.polishPaused && provider === currentSettings.polishMode ? flowText("resume")
    : flowText(transcribe ? "useTranscription" : "usePolish", { provider: name });
  apply.disabled = busy || (!relay && !reusable && !byId("connectionInput").value.trim());
}

async function applyConnection() {
  if (!connection || connection.busy || byId("applyConnection").disabled) return;
  const { provider, kind, model } = connection;
  const local = localModelForProvider(provider);
  const dialog = byId("connectionDialog");
  const error = byId("connectionError");
  error.textContent = "";
  connection.busy = true;
  byId("connectionContent").inert = true;
  renderConnection();
  try {
    if (local) {
      const state = localModelStatuses.get(local)?.state;
      if (["absent", "partial", "error", "broken"].includes(state)) {
        void handleLocalModelAction({ switchWhenReady: shouldSwitchAfterDownload() });
        return;
      }
      if (state === "ready" && !await activateEngine({ provider: "local", model: local })) {
        error.textContent = translate("settings.engine.switchFailed");
        return;
      }
    } else if (provider === "typealoud") {
      if (!currentSettings.polishRelayEnabled || !await updatePolish({ polishMode: provider, polishEnabled: true })) {
        error.textContent = translate("settings.saveError");
        return;
      }
    } else {
      const key = keyProblem(provider) ? byId("connectionInput").value.trim() : null;
      const usage = { kind, model: kind === "transcription" ? inspectedEngineTarget().model : model };
      if (key !== null && (!key || blockedKey(provider, key))) {
        error.textContent = flowText("wrongKey", { provider: KEY_PROVIDER_NAMES[provider] });
        return;
      }
      if (key !== null || !verifiedKeys[provider]) {
        const result = key === null ? await verifyStoredKey(provider) : await checkKey(provider, key);
        if (result.status !== "valid") {
          const status = keyCheckStatus("test", provider, result);
          error.textContent = translate(status.key, status.vars);
          return;
        }
      }
      await saveConnection(provider, key, usage);
      showSaveStatus("ok", translate("settings.saved"));
    }
    dialog.close();
  } catch {
    error.textContent = translate("settings.saveError");
  } finally {
    connection.busy = false;
    byId("connectionContent").inert = false;
    renderConnection();
  }
}

function setupConnections() {
  const dialog = byId("connectionDialog");
  const busy = () => connection?.busy || [...keyEditorStates.values()].some(state => state.busy);
  const cancel = () => { if (!busy()) dialog.close(); };
  byId("manageKeys").onclick = () => openConnection("manage");
  byId("editTranscription").onclick = () => openConnection("transcription");
  byId("editPolish").onclick = () => openConnection("polish");
  byId("closeConnection").onclick = byId("cancelConnection").onclick = cancel;
  dialog.addEventListener("cancel", event => { if (busy()) event.preventDefault(); });
  dialog.addEventListener("close", () => {
    resetInput(byId("connectionInput"));
    dialog.querySelectorAll(".key-editor[data-provider]").forEach(closeKeyEditor);
    connection = null;
    inspectedLocalModel = expandedEngineProvider = null;
    setSelectValue(byId("providerSelect"), providerForSettings(currentSettings), "openrouter");
    toggleProviderFields(byId("providerSelect").value);
    if (pendingSettingsTarget) {
      const target = pendingSettingsTarget;
      pendingSettingsTarget = null;
      void showSettings(target);
    }
  });
  byId("applyConnection").onclick = applyConnection;
  byId("connectionInput").oninput = () => {
    byId("connectionError").textContent = "";
    renderConnection();
  };
  byId("connectionInput").onkeydown = event => {
    if (event.key === "Enter" && !event.isComposing) void applyConnection();
  };
  byId("changeService").onclick = () => {
    connection.expanded = true;
    renderConnection();
    byId("serviceOptions").querySelector('[aria-pressed="true"]').focus();
  };
  byId("serviceOptions").onclick = event => {
    const button = event.target.closest("[data-service]");
    if (button) selectService(button.dataset.service);
  };
  byId("transcriptionLocation").onclick = event => {
    const button = event.target.closest("[data-location]");
    if (button) selectService(button.dataset.location === "local" ? connection.local : connection.service);
  };
  byId("chooseQwen").onclick = () => selectService(connection.qwen || qwenChoice());
  byId("chooseNemo").onclick = () => selectService(LOCAL_NEMOTRON_PROVIDER);
  byId("polishModelChoices").onclick = event => {
    const button = event.target.closest("[data-polish-model]");
    if (!button) return;
    connection.model = normalizePolishModel(button.dataset.polishModel);
    renderConnection();
  };
  byId("polishStyleChoices").onclick = event => {
    const button = event.target.closest("[data-polish-style]");
    if (button) void updatePolish({ polishStyle: normalizePolishStyle(button.dataset.polishStyle) });
  };
  byId("disablePolish").onclick = () => void updatePolish({ polishEnabled: false });
}

function qwenSizeBadge(choice) {
  const status = localModelStatuses.get(localModelForProvider(choice));
  if (status?.state === "ready" && choice === providerForSettings(currentSettings)) return translate("settings.engine.qwenSize.inUse");
  if (status?.state === "ready") return translate("settings.engine.qwenSize.ready");
  if (status?.state === "downloading") {
    const percent = status.totalBytes ? Math.floor(100 * (status.downloadedBytes || 0) / status.totalBytes) : 0;
    return translate("settings.engine.qwenSize.downloading", { percent });
  }
  if (status?.state === "broken") return translate("settings.engine.status.broken");
  return translate("settings.engine.qwenSize.absent");
}

function formatWait(seconds) {
  return seconds === null
    ? translate("settings.engine.qwenSize.waitUnknown")
    : translate("settings.engine.qwenSize.waitValue", { seconds: seconds < 10 ? seconds.toFixed(1) : Math.round(seconds) });
}

// The two Qwen sizes, with what each costs here and,
// when this machine is fast enough, a nudge towards 1.7B.
function renderQwenSizePicker() {
  const picker = document.getElementById("qwenSizePicker");
  if (!picker) return;
  const active = providerForSettings(currentSettings);
  const inspected = qwenChoice();
  const label = document.createElement("div");
  label.className = "qwen-size-label";
  label.textContent = translate("settings.engine.qwenSize.label");
  const options = document.createElement("div");
  options.className = "qwen-size-options";
  QWEN_CHOICES.forEach((choice) => {
    const spec = QWEN_SIZE_SPECS[choice];
    const button = document.createElement("button");
    button.type = "button";
    button.id = `qwen-size-${choice}`;
    button.className = `qwen-size-option${choice === active ? " in-use" : ""}`;
    button.setAttribute("aria-pressed", String(choice === inspected));
    button.disabled = engineSwitchPending;
    const head = document.createElement("span");
    head.className = "qwen-size-head";
    const name = document.createElement("strong");
    name.textContent = spec.label;
    const note = document.createElement("span");
    note.className = "qwen-size-note";
    note.textContent = translate(spec.noteKey);
    const badge = document.createElement("span");
    badge.className = "qwen-size-badge";
    badge.classList.toggle("warn", localModelStatuses.get(localModelForProvider(choice))?.state === "broken");
    badge.textContent = qwenSizeBadge(choice);
    head.append(name, note, badge);
    const specs = document.createElement("dl");
    specs.className = "qwen-size-specs";
    [
      ["settings.engine.qwenSize.download", spec.download],
      ["settings.engine.qwenSize.memory", spec.memory],
      ["settings.engine.qwenSize.wait", formatWait(qwenWaitEstimate(qwenSpeed, localModelForProvider(choice)))],
    ].forEach(([key, value]) => {
      const term = document.createElement("dt");
      term.textContent = translate(key);
      const detail = document.createElement("dd");
      detail.textContent = value;
      specs.append(term, detail);
    });
    button.append(head, specs);
    button.addEventListener("click", () => void chooseQwenSize(choice));
    options.appendChild(button);
  });
  const children = [label, options];
  const activeModel = isQwenChoice(active) ? localModelForProvider(active) : "";
  const advice = qwenSizeAdvice(qwenSpeed, activeModel, localModelStatuses.get(QWEN_LARGE_LOCAL_MODEL)?.state);
  if (advice) {
    const hint = document.createElement("div");
    hint.className = `qwen-size-hint${advice === "slow" ? " slow" : ""}`;
    const text = document.createElement("p");
    text.textContent = advice === "slow"
      ? translate("settings.engine.qwenSize.slow", { seconds: formatSeconds(qwenWaitEstimate(qwenSpeed, QWEN_LARGE_LOCAL_MODEL)) })
      : translate("settings.engine.qwenSize.suggest");
    const action = document.createElement("button");
    action.type = "button";
    action.id = "qwenSizeHintAction";
    action.className = "btn";
    action.disabled = engineSwitchPending;
    action.textContent = translate(advice === "slow" ? "settings.engine.qwenSize.slowAction" : "settings.engine.qwenSize.suggestAction");
    action.addEventListener("click", () => {
      chooseQwenSize(advice === "slow" ? LOCAL_QWEN_PROVIDER : LOCAL_QWEN_LARGE_PROVIDER);
      if (advice === "suggest") void handleLocalModelAction({ switchWhenReady: true });
      else void applyConnection();
    });
    hint.append(text, action);
    children.push(hint);
  }
  const focus = picker.contains(document.activeElement) && document.activeElement.id;
  picker.replaceChildren(...children);
  if (focus) byId(focus)?.focus({ preventScroll: true });
}

function formatSeconds(seconds) {
  return seconds === null ? "?" : seconds < 10 ? seconds.toFixed(1) : String(Math.round(seconds));
}

// Only an explicit download of another Qwen size can carry a switch intent.
function shouldSwitchAfterDownload() {
  return isQwenChoice(providerForSettings(currentSettings))
    && isQwenChoice(byId("providerSelect").value) && selectedLocalModel() !== currentSettings.model;
}

function chooseQwenSize(choice) {
  selectService(choice);
}

function localModelForProvider(provider) {
  if (provider === LOCAL_QWEN_LARGE_PROVIDER) return QWEN_LARGE_LOCAL_MODEL;
  if (provider === LOCAL_NEMOTRON_PROVIDER) {
    return NEMOTRON_LOCAL_MODEL;
  }
  if (provider === LOCAL_QWEN_PROVIDER) {
    return QWEN_LOCAL_MODEL;
  }
  return "";
}

function providerForSettings(settings) {
  if (settings?.provider !== "local") {
    return settings?.provider || "openrouter";
  }
  if (settings.model === QWEN_LARGE_LOCAL_MODEL) return LOCAL_QWEN_LARGE_PROVIDER;
  return settings.model === NEMOTRON_LOCAL_MODEL
    ? LOCAL_NEMOTRON_PROVIDER
    : LOCAL_QWEN_PROVIDER;
}

// Nemotron is wired for Apple Silicon and Windows x64. On other build targets it
// is not merely "not downloaded yet" — it cannot run. Drop the option instead
// of letting it be picked. This is a compile-time constant per build
// (`nemotronSupported`), so removing the node once is enough.
function applyNemotronAvailability() {
  if (currentSettings.nemotronSupported) {
    return;
  }
  document
    .querySelector(`#providerSelect option[value="${LOCAL_NEMOTRON_PROVIDER}"]`)
    ?.remove();
  document.getElementById("nemotronLatencyItem")?.classList.add("hidden");
}

// Only a credential check can reject the shared key. A polish failure is
// independent and persisted by the backend, even before Settings is opened.
const rejectedKeys = new Set();
let verifiedKeys = {};

let polishStatsVersion = 0;
async function renderPolishStats() {
  const note = document.getElementById("polishStats");
  if (!note) return;
  const version = ++polishStatsVersion;
  let stats = null;
  try {
    stats = await ipc.invoke("get-polish-stats", 7);
  } catch (error) {
    console.warn("Failed to load polish stats:", error);
  }
  if (version !== polishStatsVersion) return;
  const enabled = currentSettings.polishEnabled;
  // Past use stays visible after polish is turned off; nothing to say otherwise.
  note.classList.toggle("hidden", !enabled && !(stats?.sent > 0));
  note.textContent = window.TypeAloudI18n?.formatPolishStats(stats) ?? "";
}

// --- API key editors ---
// The manager and both setup flows read the same saved keys. Drafts never
// reach these fields until verification and the settings write both succeed.
const KEY_INPUT_IDS = { openrouter: "apiKeyOpenRouter", openai: "apiKeyOpenAI" };
const KEY_PROVIDER_NAMES = { openrouter: "OpenRouter", openai: "OpenAI" };
const keyEditorStates = new Map();

function storedKey(provider) {
  return document.getElementById(KEY_INPUT_IDS[provider])?.value.trim() || "";
}

// The provider prefix and the last four characters: enough to tell keys apart.
function maskKey(key) {
  const prefix = key.startsWith("sk-or-") ? "sk-or-" : key.startsWith("sk-") ? "sk-" : "";
  return `${prefix}…${key.slice(-4)}`;
}

function keyEditorState(editor) {
  if (!keyEditorStates.has(editor.id)) {
    keyEditorStates.set(editor.id, { editing: false, busy: false, status: null });
  }
  return keyEditorStates.get(editor.id);
}

function buildKeyEditor(editor) {
  const provider = editor.dataset.provider;
  const inputId = `${editor.id}Input`;
  editor.innerHTML = `
    <div class="key-editor-row key-editor-saved">
      <span class="key-saved-text"></span>
      <button type="button" class="btn-secondary key-btn" data-action="test" data-i18n="settings.apiKey.test">Test</button>
      <button type="button" class="btn-secondary key-btn" data-action="change" data-i18n="settings.apiKey.change">Change</button>
      <button type="button" class="btn-secondary key-btn" data-action="delete" data-i18n="settings.apiKey.delete">Delete</button>
    </div>
    <div class="key-editor-row key-editor-edit">
      <span class="key-input-wrap">
        <input type="password" class="input api-key-input" id="${inputId}" autocomplete="off" autocapitalize="off" spellcheck="false" data-i18n="settings.apiKey.${provider}Placeholder" data-i18n-attr="placeholder,aria-label" />
        <button type="button" class="reveal-btn material-icons" data-target="${inputId}" data-i18n="settings.apiKey.reveal" data-i18n-attr="aria-label,title">visibility</button>
      </span>
      <button type="button" class="btn-secondary key-btn" data-action="save" data-i18n="settings.apiKey.save">Save</button>
      <button type="button" class="btn-secondary key-btn" data-action="cancel" data-i18n="settings.apiKey.cancel">Cancel</button>
    </div>
    <p class="key-status" role="status" aria-live="polite"></p>`;
  applyI18n(editor);
  const input = editor.querySelector("input");
  editor.querySelector(".reveal-btn").addEventListener("click", (event) => toggleKeyReveal(event.currentTarget));
  input.addEventListener("input", () => renderKeyEditor(editor));
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      void saveKeyFromEditor(editor);
    } else if (event.key === "Escape" && storedKey(provider)) {
      event.preventDefault();
      closeKeyEditor(editor);
    }
  });
  editor.querySelectorAll("[data-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const action = button.getAttribute("data-action");
      if (action === "save") void saveKeyFromEditor(editor);
      else if (action === "test") void testStoredKey(editor);
      else if (action === "delete") void deleteStoredKey(editor);
      else if (action === "change") openKeyEditor(editor);
      else if (action === "cancel") closeKeyEditor(editor);
    });
  });
}

function setupKeyEditors() {
  document.querySelectorAll(".key-editor[data-provider]").forEach((editor) => {
    buildKeyEditor(editor);
    renderKeyEditor(editor);
  });
}

function renderKeyEditor(editor) {
  const provider = editor.dataset.provider;
  const state = keyEditorState(editor);
  const key = storedKey(provider);
  const editing = state.editing || !key;
  byId("keyUsage-" + provider).textContent = flowText("usage_" + keyUsage(provider));
  const input = editor.querySelector("input");
  editor.querySelector(".key-editor-saved").hidden = editing;
  editor.querySelector(".key-editor-edit").hidden = !editing;
  editor.querySelector(".key-saved-text").textContent = key
    ? [flowText(verifiedKeys[provider] ? "verified" : "unverified"), maskKey(key)].join(" · ")
    : "";
  editor.querySelector('[data-action="cancel"]').hidden = !key;
  editor.querySelectorAll("button").forEach((button) => {
    button.disabled = state.busy;
  });
  input.disabled = state.busy;
  editor.querySelector('[data-action="save"]').disabled = state.busy || !input.value.trim();
  const status = editor.querySelector(".key-status");
  status.textContent = state.status ? translate(state.status.key, state.status.vars) : "";
  status.dataset.tone = state.status?.tone || "";
  status.hidden = !state.status;
}

function renderKeyEditors() {
  document.querySelectorAll(".key-editor[data-provider]").forEach(renderKeyEditor);
}

// Page (re)loads drop old results; a half-typed key stays.
function resetKeyEditorStatuses() {
  keyEditorStates.forEach((state) => {
    if (!state.busy) state.status = null;
  });
  renderKeyEditors();
}

function openKeyEditor(editor) {
  const state = keyEditorState(editor);
  state.editing = true;
  state.status = null;
  renderKeyEditor(editor);
  editor.querySelector("input")?.focus();
}

function closeKeyEditor(editor) {
  const state = keyEditorState(editor);
  state.editing = false;
  state.status = null;
  resetInput(editor.querySelector("input"));
  renderKeyEditor(editor);
}

async function checkKey(provider, key) {
  try {
    return await ipc.invoke("check-api-key", provider, key);
  } catch {
    return { status: "unreachable", balance: null };
  }
}

async function verifyStoredKey(provider) {
  const result = await checkKey(provider, null);
  if (result.status === "invalid") rejectedKeys.add(provider);
  if (result.status === "valid") rejectedKeys.delete(provider);
  if (result.status !== "unreachable") verifiedKeys[provider] = result.status === "valid";
  return result;
}

// Home calls this only after a user clicks a service, never on a status refresh.
async function verifyHomeKey(provider, keys) {
  const key = String(keys?.[KEY_INPUT_IDS[provider]] || "").trim();
  if (keyProblem(provider, key)) return false;
  if (keys.verifiedKeys?.[provider]) return true;
  const result = await verifyStoredKey(provider);
  if (result.status === "unreachable") {
    const status = keyCheckStatus("test", provider, result);
    throw new Error(translate(status.key, status.vars));
  }
  return result.status === "valid";
}

function keyCheckStatus(prefix, provider, result) {
  const vars = { provider: KEY_PROVIDER_NAMES[provider] };
  if (result.status === "invalid") return { key: `settings.apiKey.${prefix}Invalid`, vars, tone: "error" };
  if (result.status === "unreachable") return { key: `settings.apiKey.${prefix}Unreachable`, vars, tone: "warn" };
  if (typeof result.balance === "number") {
    return { key: `settings.apiKey.${prefix}ValidBalance`, vars: { ...vars, balance: `$${result.balance.toFixed(2)}` }, tone: "ok" };
  }
  return { key: `settings.apiKey.${prefix}Valid`, vars, tone: "ok" };
}

async function runKeyEditorTask(editor, task) {
  const state = keyEditorState(editor);
  if (state.busy) return;
  state.busy = true;
  state.status = { key: "settings.apiKey.checking", tone: "busy" };
  renderKeyEditor(editor);
  try {
    await task(state);
  } finally {
    state.busy = false;
    renderKeyEditor(editor);
  }
}

function saveKeyFromEditor(editor) {
  const provider = editor.dataset.provider;
  const input = editor.querySelector("input");
  const key = input.value.trim();
  if (!key) return Promise.resolve();
  return runKeyEditorTask(editor, async (state) => {
    if (blockedKey(provider, key)) {
      state.status = { key: "settings.flow.wrongKey", vars: { provider: KEY_PROVIDER_NAMES[provider] }, tone: "error" };
      return;
    }
    const result = await checkKey(provider, key);
    if (result.status !== "valid") {
      state.status = keyCheckStatus("test", provider, result);
      return;
    }
    try {
      await saveConnection(provider, key, null);
    } catch {
      state.status = { key: "settings.apiKey.saveFailed", tone: "error" };
      return;
    }
    resetInput(input);
    state.editing = false;
    state.status = keyCheckStatus("save", provider, result);
  });
}

function testStoredKey(editor) {
  const provider = editor.dataset.provider;
  const key = storedKey(provider);
  if (!key) return Promise.resolve();
  return runKeyEditorTask(editor, async (state) => {
    const result = blockedKey(provider, key) ? { status: "invalid" } : await verifyStoredKey(provider);
    state.status = keyCheckStatus("test", provider, result);
    renderEngineCards();
  });
}

async function deleteStoredKey(editor) {
  const provider = editor.dataset.provider;
  if (!storedKey(provider)) return;
  const usage = keyUsage(provider);
  const lines = [translate("settings.apiKey.deleteConfirm", { provider: KEY_PROVIDER_NAMES[provider] })];
  let fallback = null;
  if (usage === "both" || usage === "transcription") {
    fallback = [currentSettings.qwenModel, QWEN_LOCAL_MODEL, QWEN_LARGE_LOCAL_MODEL].find(model =>
      localModelStatuses.get(model)?.state === "ready") || null;
    lines.push(fallback ? flowText("fallback", { model: engineTargetLabel({ provider: "local", model: fallback }) })
      : flowText("pauseTranscription"));
  }
  if (usage === "both" || usage === "polish") lines.push(flowText("stopPolish"));
  if (!confirm(lines.join("\n"))) return;
  await runKeyEditorTask(editor, async state => {
    try {
      await saveConnection(provider, "", { kind: "remove", fallback });
      state.status = null;
    } catch {
      state.status = { key: "settings.apiKey.saveFailed", tone: "error" };
    }
  });
}

function normalizePolishStyle(value) {
  if (value === "light" || value === "deep") return value;
  return "standard";
}
function normalizePolishModel(value) {
  return value === "terra" || value === "gpt-6.1-terra" ? "terra" : "luna";
}
function toggleProviderFields(providerChoice) {
  const provider = localModelForProvider(providerChoice) ? "local" : providerChoice;
  const isLocal = provider === "local";
  const advanced = document.getElementById("engineAdvanced");
  advanced?.classList.toggle("hidden", !isLocal && !inspectedLocalModel);

  const modelItem = document.getElementById("modelItem");
  const nemotronLatencyItem = document.getElementById("nemotronLatencyItem");

  // Language is a shared setting for the active engine, not the inspected card.
  // Qwen ignores it; Nemotron and cloud requests carry the saved value.
  const activeProvider = providerForSettings(currentSettings);
  const isQwen = [LOCAL_QWEN_PROVIDER, LOCAL_QWEN_LARGE_PROVIDER].includes(activeProvider);
  const languageSelect = document.getElementById("languageSelect");
  if (languageSelect) {
    languageSelect.disabled = isQwen;
  }
  // Qwen has nothing to choose here, so the whole row goes rather than sitting
  // there with a note and no control.
  document.getElementById("languageSettingItem")?.classList.toggle("hidden", isQwen);
  document.getElementById("languageLocalNote")?.classList.toggle("hidden", !isQwen);
  document.getElementById("languageDescription")?.classList.toggle("hidden", isQwen);
  document.getElementById("languageControl")?.classList.toggle("hidden", isQwen);

  modelItem?.classList.toggle("hidden", isLocal);
  const configurationProvider = inspectedLocalModel
    ? providerForSettings({ provider: "local", model: inspectedLocalModel })
    : providerChoice;
  nemotronLatencyItem?.classList.toggle("hidden", configurationProvider !== LOCAL_NEMOTRON_PROVIDER);
  // GPU acceleration applies to the Qwen engine only: Nemotron runs on its
  // own runtime, and platforms without a GPU pack have nothing to switch.
  document
    .getElementById("localComputeItem")
    ?.classList.toggle(
      "hidden",
      !gpuRuntimeSupported || ![LOCAL_QWEN_PROVIDER, LOCAL_QWEN_LARGE_PROVIDER].includes(configurationProvider)
    );
}

// --- Local model panel (provider "local") ---
const localModelStatuses = new Map();
const localModelStatusRequests = new Map();
// Size of the selected local model, for the delete confirmation.
let localModelTotalBytes = 0;
let localModelState = "absent"; // absent | partial | downloading | ready
// Only downloads started here are tracked by the Settings panel.
let localModelDownloadStartedHere = "";
let inspectedLocalModel = null;
let localModelSyncBound = false;
// Qwen models whose download failed in this run: they get "Install from files".
const localModelDownloadFailed = new Set();
let updatesPanelBound = false;
let currentAppVersion = "";
let diagnosticLogPanelBound = false;
let diagnosticLogLoaded = false;
let diagnosticLogLoading = false;
let currentDiagnosticLog = null;

function formatGB(bytes) {
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function selectedLocalModel() {
  const provider = document.getElementById("providerSelect")?.value;
  return inspectedLocalModel || localModelForProvider(provider) || QWEN_LOCAL_MODEL;
}

function renderLocalModelPanel(status) {
  // The Qwen card reports the same state, so re-render it whenever this does.
  window.setTimeout(renderEngineCards, 0);
  const item = document.getElementById("localModelItem");
  const statusEl = document.getElementById("localModelStatus");
  const actionBtn = document.getElementById("localModelActionBtn");
  const deleteBtn = document.getElementById("localModelDeleteBtn");
  const progressEl = document.getElementById("localModelProgress");
  if (!item || !statusEl || !actionBtn || !deleteBtn || !progressEl) {
    return;
  }
  localModelState = status.state;
  localModelTotalBytes = status.totalBytes || 0;
  const provider = document.getElementById("providerSelect")?.value;
  item.classList.toggle("hidden", !inspectedLocalModel && !localModelForProvider(provider));
  const advanced = document.getElementById("engineAdvanced");
  if (advanced) {
    const visible = !!inspectedLocalModel || !!localModelForProvider(provider);
    advanced.classList.toggle("hidden", !visible);
    if (visible && status.state !== "ready") advanced.open = true;
  }


  const pct = status.totalBytes ? (status.downloadedBytes || 0) / status.totalBytes : 0;
  progressEl.value = Math.round(pct * 1000);
  progressEl.classList.toggle("hidden", status.state !== "downloading");
  // Also offered in the "partial" state: an interrupted download leaves up to
  // ~1 GB of .part files behind, and resuming is not the only way out of it.
  const isPartial = status.state === "partial";
  const isBroken = status.state === "broken";
  deleteBtn.classList.toggle("hidden", status.state !== "ready" && !isPartial && !isBroken);
  deleteBtn.textContent = translate(
    isPartial ? "settings.localModel.deletePartial" : "settings.localModel.delete"
  );

  renderManualInstallEntry(status.state);
  if (status.state === "unsupported") {
    statusEl.textContent = translate("settings.localModel.statusUnsupported");
    actionBtn.classList.add("hidden");
    deleteBtn.classList.add("hidden");
  } else if (status.state === "ready") {
    statusEl.textContent = translate("settings.localModel.statusReady", {
      size: formatGB(status.totalBytes),
    });
    actionBtn.classList.add("hidden");
  } else if (status.state === "downloading") {
    statusEl.textContent = translate("settings.localModel.statusDownloading", {
      done: formatGB(status.downloadedBytes),
      total: formatGB(status.totalBytes),
    });
    actionBtn.classList.remove("hidden");
    actionBtn.textContent = translate("settings.localModel.cancel");
  } else if (isBroken) {
    // The files are all here; downloading again replaces the engine's program.
    statusEl.textContent = translate("settings.localModel.statusBroken");
    actionBtn.classList.remove("hidden");
    actionBtn.textContent = translate("settings.localModel.repair");
  } else {
    statusEl.textContent =
      status.state === "partial"
        ? translate("settings.localModel.statusPartial")
        : translate("settings.localModel.statusAbsent", { total: formatGB(status.totalBytes) });
    // The primary action handles downloads. The panel only offers cancellation.
    actionBtn.classList.add("hidden");
  }
}

async function refreshLocalModelStatus() {
  if (!ipc) return;
  void ipc.invoke("get-local-speed").then((speed) => {
    qwenSpeed = speed || {};
    renderQwenSizePicker();
  }).catch(() => {});
  const models = new Set([selectedLocalModel()]);
  for (const option of document.getElementById("providerSelect")?.options || []) {
    const model = localModelForProvider(option.value);
    if (model) models.add(model);
  }
  await Promise.all([...models].map(async (model) => {
    const request = (localModelStatusRequests.get(model) || 0) + 1;
    localModelStatusRequests.set(model, request);
    try {
      const status = await ipc.invoke("get-local-model-status", model);
      if (localModelStatusRequests.get(model) !== request) return;
      localModelStatuses.set(model, status);
      if (model === selectedLocalModel()) renderLocalModelPanel(status);
    } catch (error) {
      if (localModelStatusRequests.get(model) !== request) return;
      localModelStatuses.set(model, { state: "unknown" });
      console.error("Failed to fetch local model status:", model, error);
    }
  }));
  renderEngineCards();
}

async function handleLocalModelAction({ switchWhenReady = false } = {}) {
  try {
    if (localModelState === "downloading") {
      localModelDownloadStartedHere = "";
      await ipc.invoke("cancel-local-model-download");
      return; // terminal event repaints the panel
    }
    // Optimistic repaint, then kick the (long-running) download; progress
    // events keep the panel live. Errors surface via the "error" event too.
    const model = selectedLocalModel();
    localModelDownloadStartedHere = model;
    const pending = { state: "downloading", downloadedBytes: 0, totalBytes: 1 };
    localModelStatuses.set(model, pending);
    renderLocalModelPanel(pending);
    await ipc.invoke("download-local-model", model, switchWhenReady);
  } catch (error) {
    console.error("Local model download failed:", error);
  } finally {
    void refreshLocalModelStatus();
  }
}

// Offered once a download of a Qwen model has failed in this run, while the
// model is still missing.
function manualInstallOffered(model, state) {
  return model !== NEMOTRON_LOCAL_MODEL && localModelDownloadFailed.has(model) &&
    !["ready", "broken", "downloading", "unsupported"].includes(state);
}

function renderManualInstallEntry(state) {
  const model = selectedLocalModel();
  const offered = manualInstallOffered(model, state);
  document.getElementById("localModelManualBtn")?.classList.toggle("hidden", !offered);
  const hint = document.getElementById("localModelManualHint");
  if (!hint) return;
  hint.classList.toggle("hidden", !offered);
  if (offered) void manualInstallHint(model).then((text) => { hint.textContent = text; });
}

async function manualInstallHint(model) {
  const files = await ipc.invoke("get-manual-install-files", model).catch(() => []);
  return translate("settings.localModel.manualHint", { files: (files || []).join(", ") });
}

// The message after a manual install, from the counts the backend returns.
function manualInstallMessage(result, files) {
  const lines = [];
  if (result.installed) lines.push(translate("settings.localModel.manualInstalled", { count: result.installed }));
  if (result.rejected) lines.push(translate("settings.localModel.manualRejected", { count: result.rejected }));
  if (result.missing) lines.push(translate("settings.localModel.manualMissing", { files: files.join(", ") }));
  if (!result.installed && !result.missing) lines.push(translate("settings.localModel.manualNothing"));
  return lines.join("\n");
}

// Let the user pick model files they got another way. Returns true when the
// model then has every model file; the caller finishes the rest (the runtime)
// with a normal download, which skips files already in place.
async function installLocalModelFiles(model) {
  try {
    const result = await ipc.invoke("install-local-model-files", model);
    if (!result) return false;
    const files = await ipc.invoke("get-manual-install-files", model).catch(() => []);
    if (result.installed) localModelDownloadFailed.delete(model);
    alert(manualInstallMessage(result, files || []));
    void refreshLocalModelStatus();
    return result.missing === 0;
  } catch (error) {
    alert(translate("settings.localModel.manualFailed", { reason: String(error?.message || error) }));
    return false;
  }
}

async function handleManualInstall() {
  const model = selectedLocalModel();
  if (!await installLocalModelFiles(model)) return;
  const status = await ipc.invoke("get-local-model-status", model).catch(() => null);
  if (status && status.state !== "ready") await handleLocalModelAction();
}

async function handleLocalModelDelete() {
  const confirmKey =
    localModelState === "partial"
      ? "settings.localModel.deletePartialConfirm"
      : "settings.localModel.deleteConfirm";
  if (!confirm(translate(confirmKey, { size: formatGB(localModelTotalBytes) }))) {
    return;
  }
  try {
    await ipc.invoke("delete-local-model", selectedLocalModel());
    await refreshLocalModelStatus();
  } catch (error) {
    console.error("Failed to delete local model:", error);
  }
}

function setupLocalModelSync() {
  if (localModelSyncBound || !ipc) {
    return;
  }
  localModelSyncBound = true;
  ipc.on("local-engine-changed", () => void refreshLocalModelStatus());
  ipc.on("local-model-download-progress", (_event, payload) => {
    if (!payload) {
      return;
    }
    const model = payload.model || selectedLocalModel();
    if (payload.state === "error" && model !== NEMOTRON_LOCAL_MODEL) localModelDownloadFailed.add(model);
    localModelStatusRequests.set(model, (localModelStatusRequests.get(model) || 0) + 1);
    if (payload.state === "downloading") {
      localModelStatuses.set(model, payload);
      renderEngineCards();
    } else {
      void refreshLocalModelStatus();
    }
    if (payload.state === "ready") {
      // A download requested with "use it when ready" has switched the engine
      // in the backend just before this event; show the engine now in use.
      void queueSettingsOperation(refreshSettingsSnapshot).then(renderEngineCards, () => {});
    }
    if (payload.model && payload.model !== selectedLocalModel()) {
      return;
    }
    if (payload.state === "error") {
      alert(translate("settings.localModel.downloadFailed", { reason: payload.message || "" }));
    }
    if (payload.state === "downloading") {
      renderLocalModelPanel({
        state: "downloading",
        downloadedBytes: payload.downloadedBytes || 0,
        totalBytes: payload.totalBytes || 0,
      });
    } else {
      // ready/cancelled/error: re-derive the real on-disk state.
      void refreshLocalModelStatus();
    }
    if (payload.state === "ready" && localModelDownloadStartedHere === selectedLocalModel()) {
      localModelDownloadStartedHere = "";
      renderEngineCards();
    }
  });

}

// --- GPU acceleration panel (local Qwen engine) ---
// The GPU runtime is an optional ~33 MB pack fetched on demand: the required
// runtime is CPU-only, and which backend runs is decided by which pack the
// process is started from, not by a flag. Qwen only — Nemotron ships its own
// runtime and is unaffected by this setting.
let gpuRuntimeSupported = false;
let gpuRuntimeState = "absent"; // absent | downloading | ready
let gpuRuntimeStatus = null;
let gpuRuntimeSyncBound = false;

function formatMB(bytes) {
  return `${Math.round((bytes || 0) / 1024 / 1024)} MB`;
}

function renderLocalComputePanel(status) {
  const statusEl = document.getElementById("localComputeStatus");
  const select = document.getElementById("localComputeSelect");
  const actionBtn = document.getElementById("localComputeActionBtn");
  const deleteBtn = document.getElementById("localComputeDeleteBtn");
  const progressEl = document.getElementById("localComputeProgress");
  if (!statusEl || !select || !actionBtn || !deleteBtn || !progressEl) {
    return;
  }
  gpuRuntimeState = status.state;
  renderGpuDeviceSelect(status, select.value === "gpu");

  const pct = status.totalBytes ? (status.downloadedBytes || 0) / status.totalBytes : 0;
  progressEl.value = Math.round(pct * 1000);
  progressEl.classList.toggle("hidden", status.state !== "downloading");
  deleteBtn.classList.toggle("hidden", status.state !== "ready");
  deleteBtn.textContent = translate("settings.localCompute.delete");
  actionBtn.classList.add("hidden");

  if (status.state === "downloading") {
    statusEl.textContent = translate("settings.localCompute.statusDownloading", {
      done: formatMB(status.downloadedBytes),
      total: formatMB(status.totalBytes),
    });
    actionBtn.classList.remove("hidden");
    actionBtn.textContent = translate("settings.localCompute.cancel");
    return;
  }
  // The copy follows the control the user is looking at, not the saved value:
  // the select can be ahead of the config until Save.
  if (select.value !== "gpu") {
    statusEl.textContent = translate("settings.localCompute.statusCpu");
    return;
  }
  if (status.state !== "ready") {
    statusEl.textContent = translate("settings.localCompute.statusAbsent", {
      total: formatMB(status.totalBytes),
    });
    actionBtn.classList.remove("hidden");
    actionBtn.textContent = translate(
      status.downloadedBytes > 0
        ? "settings.localCompute.retry"
        : "settings.localCompute.download"
    );
    return;
  }
  if (status.fellBack) {
    statusEl.textContent = translate("settings.localCompute.statusFellBack");
    return;
  }
  // An installed pack that lists no device is the "no driver / unusable GPU"
  // case — say so, because the transcription silently runs on the CPU.
  const devices = status.devices || [];
  const inUse = devices.find((device) => device.id === status.device) || devices[0];
  statusEl.textContent = inUse
    ? translate("settings.localCompute.statusReady", { device: inUse.name })
    : translate("settings.localCompute.statusNoDevice");
}

// A machine with two GPUs (say AMD and NVIDIA) gets a second select to pick
// one; with a single GPU there is nothing to choose and it stays hidden.
function renderGpuDeviceSelect(status, gpuSelected) {
  const deviceSelect = document.getElementById("localGpuDeviceSelect");
  if (!deviceSelect) return;
  const devices = status.devices || [];
  const show = gpuSelected && status.state === "ready" && devices.length > 1;
  deviceSelect.classList.toggle("hidden", !show);
  if (!show) return;
  // Two identical cards share a name; their llama.cpp id tells them apart.
  const names = devices.map((device) => device.name);
  deviceSelect.replaceChildren(...devices.map((device) => {
    const option = document.createElement("option");
    option.value = device.id;
    const label = names.filter((name) => name === device.name).length > 1
      ? `${device.name} (${device.id})`
      : device.name;
    // The one used when nothing is picked: Windows' high-performance GPU.
    option.textContent = device.id === status.recommendedDevice
      ? `${label} · ${translate("home.engineRecommended")}`
      : label;
    return option;
  }));
  deviceSelect.value = status.device || devices[0].id;
}

async function handleGpuDeviceChange(event) {
  // Saved on its own: keep the settings form's autosave out of it.
  event.stopPropagation();
  const device = event.target.value;
  try {
    currentSettings.localGpuDevice = await ipc.invoke("set-gpu-device", device);
    showSaveStatus("ok", translate("settings.saved"));
  } catch (error) {
    console.error("Failed to choose the GPU:", error);
    showSaveStatus("error", translate("settings.saveError"));
  }
  await refreshGpuRuntimeStatus();
}

async function refreshGpuRuntimeStatus() {
  if (!ipc || !gpuRuntimeSupported) {
    return;
  }
  try {
    const status = await ipc.invoke("get-gpu-runtime-status");
    // The status reports the pack size as sizeBytes; progress events use
    // totalBytes. Normalize here so the panel has one shape to render.
    gpuRuntimeStatus = { ...status, totalBytes: status.sizeBytes };
    renderLocalComputePanel(gpuRuntimeStatus);
  } catch (error) {
    console.error("Failed to fetch GPU runtime status:", error);
  }
}

async function handleGpuRuntimeAction() {
  try {
    if (gpuRuntimeState === "downloading") {
      await ipc.invoke("cancel-gpu-runtime-download");
      return; // the terminal event repaints the panel
    }
    renderLocalComputePanel({
      ...(gpuRuntimeStatus || {}),
      state: "downloading",
      downloadedBytes: 0,
      totalBytes: gpuRuntimeStatus?.totalBytes || 1,
    });
    await ipc.invoke("download-gpu-runtime");
  } catch (error) {
    console.error("GPU runtime download failed:", error);
  }
}

async function handleGpuRuntimeDelete() {
  if (!confirm(translate("settings.localCompute.deleteConfirm"))) {
    return;
  }
  try {
    await ipc.invoke("delete-gpu-runtime");
    // The backend also rewrites a saved "gpu" back to "auto"; mirror it here so
    // the form cannot save the removed backend straight back in.
    const select = document.getElementById("localComputeSelect");
    if (select?.value === "gpu") {
      select.value = "auto";
    }
    currentSettings.localCompute = "auto";
    await refreshGpuRuntimeStatus();
    void renderBuildLine();
    renderEngineCards();
  } catch (error) {
    console.error("Failed to remove the GPU runtime:", error);
  }
}

// Picking the GPU with nothing installed is a request to install it — the
// setting on its own would save and then quietly keep running on the CPU.
function handleLocalComputeChange() {
  const select = document.getElementById("localComputeSelect");
  if (select?.value === "gpu" && gpuRuntimeState === "absent") {
    void handleGpuRuntimeAction();
    return;
  }
  renderLocalComputePanel(
    gpuRuntimeStatus || { state: gpuRuntimeState, downloadedBytes: 0, totalBytes: 0, devices: [] }
  );
}

function setupGpuRuntimeSync() {
  if (gpuRuntimeSyncBound || !ipc) {
    return;
  }
  gpuRuntimeSyncBound = true;
  ipc.on("local-gpu-runtime-progress", (_event, payload) => {
    if (!payload) {
      return;
    }
    if (payload.state === "error") {
      alert(translate("settings.localCompute.downloadFailed", { reason: payload.message || "" }));
    }
    if (payload.state === "downloading") {
      renderLocalComputePanel({
        state: "downloading",
        downloadedBytes: payload.downloadedBytes || 0,
        totalBytes: payload.totalBytes || 0,
        devices: [],
      });
    } else {
      // ready/cancelled/error/absent: re-derive the real on-disk state.
      void refreshGpuRuntimeStatus();
    }
  });
}

function revealLocalModelPanel(model = QWEN_LOCAL_MODEL) {
  openConnection("transcription", providerForSettings({ provider: "local", model }));
  byId("engineAdvanced").open = true;
}

function renderUpdateStatus(status) {
  const statusEl = document.getElementById("updateStatus");
  const checkBtn = document.getElementById("checkUpdatesBtn");
  const installBtn = document.getElementById("installUpdateBtn");
  if (!statusEl || !checkBtn || !installBtn) {
    return;
  }

  const state = status?.state || "idle";
  const version = status?.version || "";
  statusEl.title = "";
  checkBtn.disabled = state === "checking" || state === "downloading";
  checkBtn.classList.toggle("hidden", state === "ready" || state === "storeManaged");
  installBtn.classList.toggle("hidden", state !== "ready");

  if (state === "checking") {
    statusEl.textContent = translate("settings.updates.checking");
  } else if (state === "downloading") {
    statusEl.textContent = translate("settings.updates.downloading", { version });
  } else if (state === "ready") {
    statusEl.textContent = translate("settings.updates.ready", { version });
  } else if (state === "error") {
    // The updater's own message is technical and can run to a paragraph; it
    // stays in the tooltip and the log.
    statusEl.textContent = translate("settings.updates.error");
    statusEl.title = status?.message || "";
  } else if (state === "upToDate") {
    statusEl.textContent = translate("settings.updates.upToDate", { version: currentAppVersion });
  } else if (state === "storeManaged") {
    // The Microsoft Store build: the Store installs new versions itself.
    statusEl.textContent = translate("settings.updates.storeManaged", { version: currentAppVersion });
  } else {
    statusEl.textContent = currentAppVersion ? `v${currentAppVersion}` : "";
  }
}

async function refreshUpdateStatus() {
  try {
    renderUpdateStatus(await ipc.invoke("get-update-status"));
  } catch {
    renderUpdateStatus({ state: "idle" });
  }
}

async function setupUpdatesPanel() {
  if (updatesPanelBound || !ipc) {
    return;
  }
  updatesPanelBound = true;

  ipc.on("update-status", (_event, payload) => {
    if (payload) {
      renderUpdateStatus(payload);
    }
  });

  document.getElementById("checkUpdatesBtn")?.addEventListener("click", async () => {
    try {
      renderUpdateStatus(await ipc.invoke("check-for-updates"));
    } catch (error) {
      renderUpdateStatus({ state: "error", message: String(error) });
    }
  });

  document.getElementById("installUpdateBtn")?.addEventListener("click", async () => {
    try {
      await ipc.invoke("install-update-and-restart");
    } catch (error) {
      renderUpdateStatus({ state: "error", message: String(error) });
    }
  });

  try {
    // Dev-channel builds show the local build counter alongside the version;
    // official CI builds stay a clean "1.6.1". Remote versions in the
    // downloading/ready strings are untouched.
    const info = await ipc.invoke("get-build-info");
    currentAppVersion =
      info.channel === "official" ? info.version : `${info.version} · dev.${info.buildNumber}`;
  } catch {
    currentAppVersion = "";
  }
  await refreshUpdateStatus();
}

function formatDiagnosticLogSize(bytes) {
  const size = Number.isFinite(bytes) ? Math.max(0, bytes) : 0;
  if (size < 1024) {
    return `${size} B`;
  }
  if (size < 1024 * 1024) {
    return `${(size / 1024).toFixed(1)} KB`;
  }
  return `${(size / 1024 / 1024).toFixed(2)} MB`;
}

function renderDiagnosticLog(result) {
  const contentElement = document.getElementById("diagnosticLogContent");
  const statusElement = document.getElementById("diagnosticLogStatus");
  const copyButton = document.getElementById("copyDiagnosticLogBtn");
  if (!contentElement || !statusElement || !copyButton) {
    return;
  }

  currentDiagnosticLog = result;
  const content = typeof result?.content === "string" ? result.content : "";
  contentElement.value = content;
  copyButton.disabled = !content;
  if (!content) {
    statusElement.textContent = translate("settings.diagnostics.empty");
    return;
  }

  const locale = { zh: "zh-CN", "zh-Hant": "zh-TW", en: "en-US" }[currentSettings?.uiLanguage];
  const modifiedAt = Number(result.modifiedAtUnixMs);
  const time = modifiedAt > 0 ? new Date(modifiedAt).toLocaleString(locale) : "—";
  statusElement.textContent = translate(
    result.truncated ? "settings.diagnostics.truncated" : "settings.diagnostics.loaded",
    {
      size: formatDiagnosticLogSize(Number(result.sizeBytes)),
      time,
    }
  );
}

async function refreshDiagnosticLog() {
  if (!ipc || diagnosticLogLoading) {
    return;
  }

  const statusElement = document.getElementById("diagnosticLogStatus");
  const refreshButton = document.getElementById("refreshDiagnosticLogBtn");
  const copyButton = document.getElementById("copyDiagnosticLogBtn");
  diagnosticLogLoading = true;
  if (statusElement) {
    statusElement.textContent = translate("settings.diagnostics.loading");
  }
  if (refreshButton) {
    refreshButton.disabled = true;
  }
  if (copyButton) {
    copyButton.disabled = true;
  }

  try {
    const result = await ipc.invoke("get-diagnostic-log");
    diagnosticLogLoaded = true;
    renderDiagnosticLog(result);
  } catch (error) {
    if (statusElement) {
      statusElement.textContent = translate("settings.diagnostics.loadError", {
        message: String(error),
      });
    }
  } finally {
    diagnosticLogLoading = false;
    if (refreshButton) {
      refreshButton.disabled = false;
    }
    if (copyButton) {
      copyButton.disabled = !document.getElementById("diagnosticLogContent")?.value;
    }
  }
}

async function copyDiagnosticLog() {
  const content = document.getElementById("diagnosticLogContent")?.value || "";
  const statusElement = document.getElementById("diagnosticLogStatus");
  if (!content || !statusElement) {
    return;
  }

  try {
    await ipc.invoke("copy-to-clipboard", content, null);
    statusElement.textContent = translate("settings.diagnostics.copied");
  } catch (error) {
    statusElement.textContent = translate("settings.diagnostics.copyError", {
      message: String(error),
    });
  }
}

async function refreshUsagePreview() {
  const contentElement = document.getElementById("usagePreviewContent");
  const statusElement = document.getElementById("usagePreviewStatus");
  if (!ipc || !contentElement || !statusElement) {
    return;
  }
  try {
    const preview = await ipc.invoke("get-usage-preview");
    const batch = Array.isArray(preview?.batch) ? preview.batch : [];
    if (!preview?.enabled) {
      contentElement.value = "";
      statusElement.textContent = translate("settings.usageStats.previewOff");
      return;
    }
    if (!batch.length) {
      contentElement.value = "";
      statusElement.textContent = translate("settings.usageStats.previewEmpty");
      return;
    }
    const text = JSON.stringify({ endpoint: preview.endpoint, batch }, null, 2);
    contentElement.value = text;
    statusElement.textContent = translate("settings.usageStats.previewLoaded", {
      count: batch.length,
      size: formatDiagnosticLogSize(new TextEncoder().encode(JSON.stringify(batch)).length),
    });
  } catch (error) {
    statusElement.textContent = translate("settings.diagnostics.loadError", {
      message: String(error),
    });
  }
}

function setupUsagePreviewPanel() {
  const panel = document.getElementById("usagePreviewPanel");
  if (!panel || panel.dataset.bound) {
    return;
  }
  panel.dataset.bound = "1";
  panel.addEventListener("toggle", () => {
    if (panel.open) void refreshUsagePreview();
  });
  document.getElementById("refreshUsagePreviewBtn")?.addEventListener("click", () => {
    void refreshUsagePreview();
  });
  // Turning statistics off deletes the local counts; show that right away.
  // The page-level change handler queues the save after this listener runs.
  document.getElementById("usageStatsCheck")?.addEventListener("change", () => {
    if (!panel.open) return;
    window.setTimeout(() => {
      void Promise.resolve(saveSettings.pending).then(refreshUsagePreview);
    }, 0);
  });
}

function setupDiagnosticLogPanel() {
  if (diagnosticLogPanelBound) {
    return;
  }
  const panel = document.getElementById("diagnosticLogPanel");
  if (!panel) {
    return;
  }

  panel.addEventListener("toggle", () => {
    if (panel.open && !diagnosticLogLoaded) {
      void refreshDiagnosticLog();
    }
  });
  document.getElementById("refreshDiagnosticLogBtn")?.addEventListener("click", () => {
    void refreshDiagnosticLog();
  });
  document.getElementById("copyDiagnosticLogBtn")?.addEventListener("click", () => {
    void copyDiagnosticLog();
  });
  diagnosticLogPanelBound = true;

  if (panel.open) {
    void refreshDiagnosticLog();
  }
}

function toggleKeyReveal(button) {
  const input = document.getElementById(button.getAttribute("data-target"));
  if (!input) {
    return;
  }
  const reveal = input.type === "password";
  input.type = reveal ? "text" : "password";
  button.textContent = reveal ? "visibility_off" : "visibility";
  const label = translate(reveal ? "settings.apiKey.hide" : "settings.apiKey.reveal");
  button.setAttribute("aria-label", label);
  button.setAttribute("title", label);
}

// Ordinary fields autosave. Service, model and key drafts commit only on confirmation.
let saveStatusTimer = null;

function showSaveStatus(state, message) {
  const element = document.getElementById("saveStatus");
  if (!element) {
    return;
  }
  window.clearTimeout(saveStatusTimer);
  element.textContent = message;
  element.classList.toggle("save-status-error", state === "error");
  element.classList.toggle("save-status-ok", state === "ok");
  if (state === "ok") {
    // A confirmation only has to be caught out of the corner of the eye; a
    // failure stays until the next attempt says otherwise.
    saveStatusTimer = window.setTimeout(() => {
      element.textContent = "";
      element.classList.remove("save-status-ok");
    }, 1600);
  }
}

// Text inputs commit on blur, but a key pasted and left alone should not sit
// unsaved either — hence a debounce on top.
let commitTimer = null;

function commitSoon(delayMs = 700) {
  window.clearTimeout(commitTimer);
  commitTimer = window.setTimeout(() => {
    commitTimer = null;
    void saveSettings();
  }, delayMs);
}

// Advanced hardware preferences still autosave; service drafts do not.
function isFormField(target) {
  if (target?.id === "localComputeSelect" || target?.id === "nemotronLatencySelect") return true;
  return !target?.closest?.(".key-editor, #connectionDialog");
}

function commitNow(event) {
  if (event && !isFormField(event.target)) return;
  window.clearTimeout(commitTimer);
  commitTimer = null;
  void saveSettings();
}

function setSelectValue(element, value, fallback) {
  if (!element) {
    return;
  }

  const hasOption = Array.from(element.options).some((option) => option.value === value);
  element.value = hasOption ? value : fallback;
}

function inspectEngine(providerChoice) {
  const select = document.getElementById("providerSelect");
  if (!select || !Array.from(select.options).some((option) => option.value === providerChoice)) return;
  const previousChoice = expandedEngineProvider;
  expandedEngineProvider = providerChoice;
  const modelSelect = document.getElementById("modelSelect");
  if (modelOptions[previousChoice]?.some((option) => option.value === modelSelect?.value)) {
    engineCloudDrafts.set(previousChoice, modelSelect.value);
  }
  select.value = providerChoice;
  inspectedLocalModel = localModelForProvider(providerChoice) || null;
  if (inspectedLocalModel) {
    const status = localModelStatuses.get(inspectedLocalModel);
    if (status) renderLocalModelPanel(status);
    else document.getElementById("localModelItem")?.classList.add("hidden");
  } else {
    const candidate = engineCloudDrafts.get(providerChoice)
      || (currentSettings.provider === providerChoice ? currentSettings.model : "");
    updateModelOptions(providerChoice);
    if (candidate) {
      setSelectValue(modelSelect, candidate, modelSelect?.options[0]?.value || "");
      renderSettingChoices();
    }
  }
  toggleProviderFields(providerChoice);
  renderEngineCards();
  void refreshLocalModelStatus();
}

function handleProviderChange(event) {
  inspectEngine(event.target.value || "openrouter");
}

function handleThemeChange(event) {
  applyTheme(event.target.value);
}

function handleUiLanguageChange(event) {
  setLanguage(event.target.value);
  applyI18n(document);
  renderEngineCards();
  renderKeyEditors();
  shortcutPicker?.refresh();
  if (currentSettings?.os === "linux") {
    renderRecordShortcut();
    renderLinuxTypingSetting();
  }
  if (currentDiagnosticLog) {
    renderDiagnosticLog(currentDiagnosticLog);
  }
  void checkMicrophonePermissionStatus();
  void checkAccessibilityStatus();
  void refreshUpdateStatus();
}

function activateSettingsTab(tabName, focus = false) {
  const target = SETTINGS_TABS.includes(tabName) ? tabName : "dictation";
  activeSettingsTab = target;

  document.querySelectorAll("[data-settings-tab]").forEach((tab) => {
    const active = tab.getAttribute("data-settings-tab") === target;
    tab.classList.toggle("active", active);
    tab.setAttribute("aria-selected", active ? "true" : "false");
    tab.tabIndex = active ? 0 : -1;
    if (active && focus) {
      tab.focus();
    }
  });

  document.querySelectorAll(".settings-panel").forEach((panel) => {
    const active = panel.id === `settings-panel-${target}`;
    panel.classList.toggle("active", active);
    panel.hidden = !active;
  });
}

function handleSettingsTabClick(event) {
  activateSettingsTab(event.currentTarget.getAttribute("data-settings-tab"));
}

function handleSettingsTabKeydown(event) {
  if (event.key !== "ArrowRight" && event.key !== "ArrowLeft" && event.key !== "Home" && event.key !== "End") {
    return;
  }
  event.preventDefault();
  const current = SETTINGS_TABS.indexOf(activeSettingsTab);
  let next = current;
  if (event.key === "ArrowRight") {
    next = (current + 1) % SETTINGS_TABS.length;
  } else if (event.key === "ArrowLeft") {
    next = (current - 1 + SETTINGS_TABS.length) % SETTINGS_TABS.length;
  } else if (event.key === "Home") {
    next = 0;
  } else if (event.key === "End") {
    next = SETTINGS_TABS.length - 1;
  }
  activateSettingsTab(SETTINGS_TABS[next], true);
}

function bindEventHandlers() {
  if (pageEventsBound) {
    return;
  }

  watchSystemTheme();

  const providerSelect = document.getElementById("providerSelect");
  const checkPermissionButton = document.getElementById("checkPermission");
  const checkAccessibilityButton = document.getElementById("checkAccessibility");
  const uiLanguageSelect = document.getElementById("uiLanguageSelect");
  const themeSelect = document.getElementById("themeSelect");

  providerSelect?.addEventListener("change", handleProviderChange);
  document.getElementById("modelSelect")?.addEventListener("change", renderConnection);
  checkPermissionButton?.addEventListener("click", () => {
    void requestMicrophonePermission();
  });
  document.getElementById("recheckPermissions")?.addEventListener("click", () => {
    void recheckPermissions();
  });
  document.getElementById("openDictionaryBtn")?.addEventListener("click", () => {
    // Dictation is where you configure a dictation; the dictionary is part of
    // that, even though its editor is its own page.
    window.showPage?.("dictionary");
  });
  document.getElementById("revealAppForAccessibility")?.addEventListener("click", () => {
    void ipc.invoke("reveal-app-in-finder").catch((error) => {
      console.error("Failed to reveal the app:", error);
    });
  });
  document.getElementById("revealAppBtn")?.addEventListener("click", () => {
    void ipc.invoke("reveal-app-in-finder").catch((error) => {
      console.error("Failed to reveal the app:", error);
    });
  });
  checkAccessibilityButton?.addEventListener("click", () => {
    void handleAccessibilityPermission();
  });
  uiLanguageSelect?.addEventListener("change", handleUiLanguageChange);
  themeSelect?.addEventListener("change", handleThemeChange);

  document.querySelectorAll(".reveal-btn").forEach((button) => {
    button.addEventListener("click", () => toggleKeyReveal(button));
  });

  document.getElementById("localModelActionBtn")?.addEventListener("click", () => {
    void handleLocalModelAction();
  });
  document.getElementById("localComputeActionBtn")?.addEventListener("click", () => {
    void handleGpuRuntimeAction();
  });
  document.getElementById("localComputeDeleteBtn")?.addEventListener("click", () => {
    void handleGpuRuntimeDelete();
  });
  document
    .getElementById("localComputeSelect")
    ?.addEventListener("change", handleLocalComputeChange);
  document
    .getElementById("localGpuDeviceSelect")
    ?.addEventListener("change", (event) => void handleGpuDeviceChange(event));
  document.getElementById("localModelDeleteBtn")?.addEventListener("click", () => {
    void handleLocalModelDelete();
  });
  document.getElementById("localModelManualBtn")?.addEventListener("click", () => {
    void handleManualInstall();
  });

  // Only edits inside Settings commit. History search and the dictionary live
  // in the same main window and must not trigger a settings write.
  const settingsPage = document.querySelector("#settings-page");
  settingsPage?.addEventListener("change", commitNow);
  setupKeyEditors();
  ipc.on("polish-stats-updated", () => void renderPolishStats());
  ipc.on("polish-key-rejected", refreshPolishPause);
  setupConnections();
  settingsPage?.addEventListener("input", (event) => {
    // Selects and checkboxes already fired `change`; only free text needs the
    // debounce, and re-committing on every keystroke would rewrite the config
    // file per character.
    if (event.target instanceof HTMLInputElement && event.target.type !== "checkbox" && isFormField(event.target)) {
      commitSoon();
    }
  });
  settingsPage?.addEventListener(
    "blur",
    (event) => {
      if (event.target instanceof HTMLInputElement && event.target.type !== "checkbox" && isFormField(event.target)) {
        commitNow();
      }
    },
    true
  );

  // Permission state can change while another main-window page is active or
  // while System Settings is in front. Refresh quietly whenever the app comes
  // back; the debounced gated recheck stays for the guided flow, where the TCC
  // grant can land a beat after refocus.
  window.addEventListener("focus", () => {
    void refreshAccessibilityQuietly();
    void checkMicrophonePermissionStatus({ quiet: true });
    scheduleAccessibilityRecheck();
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      void refreshAccessibilityQuietly();
      void checkMicrophonePermissionStatus({ quiet: true });
      scheduleAccessibilityRecheck();
    }
  });

  // The backend broadcasts every real Accessibility state change (wizard
  // grant, main-window rechecks), so re-render without waiting for the next
  // visit to Settings.
  ipc.on("microphone-status-changed", () => {
    void checkMicrophonePermissionStatus();
  });
  document.getElementById("openWindowsMicrophoneSettings")?.addEventListener("click", async () => {
    try { await ipc.invoke("open-microphone-settings"); await checkMicrophonePermissionStatus(); }
    catch {
      document.getElementById("permissionStatus").textContent = translate("microphoneAccess.settingsFailed");
    }
  });

  ipc.on("accessibility-permission-changed", () => {
    void refreshAccessibilityQuietly();
  });

  document.querySelectorAll("[data-settings-tab]").forEach((tab) => {
    tab.addEventListener("click", handleSettingsTabClick);
    tab.addEventListener("keydown", handleSettingsTabKeydown);
  });

  pageEventsBound = true;
}

// Permissions are install-time state, not a setting anyone returns to. When
// both are granted the two rows collapse into one line; the moment one is
// missing they expand again, with the button that fixes it.
const permissionState = { microphone: null, accessibility: null };
let microphoneProbeBusy = false;
let microphoneRefreshVersion = 0;
let linuxMicrophoneOutcome = null;

function renderPermissionSummary() {
  const allGranted =
    permissionState.microphone === true && permissionState.accessibility === true;
  document.getElementById("permissionSummary")?.classList.toggle("hidden", !allGranted);
  for (const id of ["permissionStatus", "accessibilityStatus"]) {
    document
      .getElementById(id)
      ?.closest(".setting-item")
      ?.classList.toggle("hidden", allGranted);
  }
}

function renderAccessibilityStatus(result) {
  const statusElement = document.getElementById("accessibilityStatus");
  if (!statusElement) {
    return;
  }

  let ok = false;
  if (!result) {
    statusElement.textContent = translate("settings.permission.error");
    statusElement.className = "permission-status denied";
  } else if (result.granted) {
    statusElement.textContent = translate("settings.accessibility.granted");
    statusElement.className = "permission-status granted";
    ok = true;
  } else if (result.status === "not_required") {
    statusElement.textContent = translate("settings.accessibility.notRequired");
    statusElement.className = "permission-status granted";
    ok = true;
  } else {
    statusElement.textContent = translate("settings.accessibility.denied");
    statusElement.className = "permission-status denied";
  }

  // Once granted there's nothing to act on, so hide the check button.
  document.getElementById("checkAccessibility")?.classList.toggle("hidden", ok);
  // The Finder route matters only while the grant is missing: a TypeAloud row
  // that never appears in the Accessibility list is fixed by dragging the app in.
  document.getElementById("accessibilityRevealRow")?.classList.toggle("hidden", ok);
  permissionState.accessibility = ok;
  renderPermissionSummary();
}

function scheduleAccessibilityRecheck() {
  if (!pendingAccessibilityRecheck) {
    return;
  }

  if (accessibilityRecheckTimer) {
    window.clearTimeout(accessibilityRecheckTimer);
  }

  accessibilityRecheckTimer = window.setTimeout(() => {
    accessibilityRecheckTimer = null;
    pendingAccessibilityRecheck = false;
    void recheckAccessibilityPermission();
  }, 400);
}

async function requestAccessibilityPermission() {
  if (!ipc) {
    return null;
  }

  const statusElement = document.getElementById("accessibilityStatus");
  if (!statusElement) {
    return null;
  }

  try {
    statusElement.textContent = translate("settings.accessibility.rechecking");
    statusElement.className = "permission-status";

    const result = await ipc.invoke("request-accessibility-permission");
    renderAccessibilityStatus(result);
    return result;
  } catch (error) {
    console.error("Failed to request accessibility permission:", error);
    renderAccessibilityStatus(null);
    return null;
  }
}

async function handleAccessibilityPermission() {
  const result = await requestAccessibilityPermission();
  if (!result || result.granted || result.status === "not_required") {
    return;
  }

  try {
    pendingAccessibilityRecheck = true;
    await ipc.invoke("show-permission-dialog");
  } catch (error) {
    pendingAccessibilityRecheck = false;
    console.error("Failed to open accessibility settings:", error);
  }

  // Same as the Home guide: the drag cloud appears with the deep-link, not
  // later, because a missing row in the list is exactly when it is needed. A dev
  // bare binary has no .app bundle, so the backend declines and returns false.
  ipc.invoke("show-ax-cloud").catch((error) => {
    console.error("Failed to show the drag cloud:", error);
  });
}

function setupShortcutSync() {
  if (shortcutSyncBound || !ipc) {
    return;
  }

  shortcutSyncBound = true;
  ipc.on("shortcut-updated", (_event, payload) => {
    if (!payload || !payload.recordShortcut) {
      return;
    }

    currentSettings.shortcut = payload.recordShortcut;
    renderRecordShortcut();
  });
}

function renderRecordShortcut() {
  const host = document.getElementById("shortcutPicker");
  if (currentSettings?.os === "linux" && window.TypeAloudLinuxInput?.isWayland()) {
    if (!host) return;
    if (!renderRecordShortcut.linuxPanel) {
      shortcutPicker = null;
      renderRecordShortcut.linuxPanel = window.TypeAloudLinuxInput.createPanel({
        ipc,
        translate,
        parts: ["hotkey"],
      });
      host.replaceChildren(renderRecordShortcut.linuxPanel.element);
    }
    renderRecordShortcut.linuxPanel.render();
    return;
  }
  if (currentSettings?.os === "linux" && renderRecordShortcut.linuxPanel) {
    renderRecordShortcut.linuxPanel = null;
    host?.replaceChildren();
  }
  const shortcuts = window.TypeAloudShortcuts;
  if (!host || !shortcuts || !currentSettings.shortcut) return;
  if (!shortcutPicker) {
    shortcutPicker = shortcuts.createPicker({
      os: currentSettings.os,
      translate,
      showTester: false,
      onSelect: saveRecordShortcut,
    });
    host.replaceChildren(shortcutPicker.element);
  }
  shortcutPicker.setValue(currentSettings.shortcut);
}

function renderLinuxTypingSetting() {
  if (currentSettings?.os !== "linux") return;
  const linux = window.TypeAloudLinuxInput;
  const existing = document.getElementById("linuxTypingSettingItem");
  // The shortcut panel already explains an unsupported desktop.
  if (!linux?.isWayland() || linux.isUnsupported()) {
    if (existing) existing.hidden = true;
    return;
  }
  let item = existing;
  if (!item) {
    const axRow = document.getElementById("accessibilityStatus")?.closest(".setting-item");
    if (!axRow) return;
    item = document.createElement("div");
    item.id = "linuxTypingSettingItem";
    item.className = "setting-item setting-item-stacked linux-input-setting-item";
    const info = document.createElement("div");
    info.className = "setting-info";
    const title = document.createElement("div");
    title.className = "setting-title";
    const desc = document.createElement("div");
    desc.className = "setting-description";
    info.append(title, desc);
    linuxTypingPanel = linux.createPanel({
      ipc,
      translate,
      parts: ["typing"],
    });
    item.append(info, linuxTypingPanel.element);
    axRow.after(item);
  }
  item.hidden = false;
  const titleEl = item.querySelector(".setting-title");
  const descEl = item.querySelector(".setting-description");
  if (titleEl) titleEl.textContent = translate("linuxInput.typingTitle");
  if (descEl) descEl.textContent = translate("linuxInput.typingDesc");
  linuxTypingPanel?.render();
}

async function saveRecordShortcut(value) {
  try {
    // Serialize with full-form saves, which still carry the saved shortcut.
    const saved = await queueSettingsOperation(async () => {
      const stored = await ipc.invoke("set-record-shortcut", value);
      currentSettings.shortcut = stored;
      return stored;
    });
    showSaveStatus("ok", translate("settings.saved"));
    return saved;
  } catch (error) {
    showSaveStatus("error", translate("settings.saveError"));
    throw error;
  }
}

function setupThemeSync() {
  if (themeSyncBound || !ipc) {
    return;
  }

  themeSyncBound = true;
  ipc.on("ui-theme-updated", (_event, payload) => {
    if (!payload) {
      return;
    }

    applyTheme(payload.theme);
    setSelectValue(document.getElementById("themeSelect"), normalizeThemePref(payload.theme), "elegant");
  });
}

async function recheckPermissions() {
  const button = document.getElementById("recheckPermissions");
  const feedback = document.getElementById("permissionRecheckFeedback");
  if (!button || !feedback || button.disabled) return;
  button.disabled = true;
  button.textContent = translate("settings.permission.checking");
  feedback.textContent = translate("settings.permission.checking");
  feedback.setAttribute("aria-busy", "true");
  try {
    const [microphone, accessibility] = await Promise.all([
      currentSettings?.os === "windows" || currentSettings?.os === "linux" ? requestMicrophonePermission() : checkMicrophonePermissionStatus(), checkAccessibilityStatus(),
    ]);
    const failed = microphone == null || accessibility == null;
    const granted = microphone && (accessibility?.granted || accessibility?.status === "not_required");
    feedback.textContent = translate(`settings.permissions.${
      failed ? "checkFailed" : granted ? "checked" : "needsAttention"
    }`);
  } catch {
    feedback.textContent = translate("settings.permissions.checkFailed");
  } finally {
    button.disabled = false;
    button.textContent = translate("settings.permissions.recheck");
    feedback.setAttribute("aria-busy", "false");
  }
}

// `quiet` skips the "checking…" placeholder, so a refresh on every focus
// doesn't make the row flicker.
async function checkMicrophonePermissionStatus({ quiet = false } = {}) {
  const version = ++microphoneRefreshVersion;
  if (!ipc) {
    return;
  }

  const statusElement = document.getElementById("permissionStatus");
  if (!statusElement) {
    return;
  }

  const micButton = document.getElementById("checkPermission");
  try {
    if (!quiet) {
      statusElement.textContent = translate("settings.permission.checking");
      statusElement.className = "permission-status";
    }

    const result = await ipc.invoke("check-microphone-permission");
    if (version !== microphoneRefreshVersion) return permissionState.microphone;
    const status = result.status;
    let ok = false;

    if (currentSettings?.os === "windows") {
      const value = ["granted", "denied", "unavailable", "error"].includes(status) ? status : "unknown";
      ok = value === "granted";
      statusElement.textContent = translate(`microphoneAccess.${value}`);
      statusElement.className = `permission-status ${ok ? "granted" : value === "unknown" ? "unknown" : "denied"}`;
      if (micButton) {
        micButton.textContent = translate(microphoneProbeBusy ? "microphoneAccess.checking" : "microphoneAccess.check");
        micButton.disabled = microphoneProbeBusy;
      }
      const settingsButton = document.getElementById("openWindowsMicrophoneSettings");
      if (settingsButton) settingsButton.hidden = value !== "denied";
    } else if (
      currentSettings?.os === "linux" &&
      (linuxMicrophoneOutcome === "no-device" || linuxMicrophoneOutcome === "silent" || linuxMicrophoneOutcome === "error")
    ) {
      // Backend permission is always "granted" on Linux; surface a failed capture probe instead.
      const key = linuxMicrophoneOutcome === "no-device"
        ? "microphoneAccess.unavailable"
        : linuxMicrophoneOutcome === "silent"
          ? "microphoneAccess.silent"
          : "microphoneAccess.error";
      statusElement.textContent = translate(key);
      statusElement.className = "permission-status denied";
    } else if (status === "granted") {
      statusElement.textContent = translate("settings.permission.granted");
      statusElement.className = "permission-status granted";
      ok = true;
    } else if (status === "not-determined") {
      statusElement.textContent = translate("settings.permission.notDetermined");
      statusElement.className = "permission-status";
    } else if (status === "restricted") {
      statusElement.textContent = translate("settings.permission.restricted");
      statusElement.className = "permission-status denied";
    } else {
      statusElement.textContent = translate("settings.permission.denied");
      statusElement.className = "permission-status denied";
    }
    micButton?.classList.toggle("hidden", ok);
    permissionState.microphone = ok;
    renderPermissionSummary();
    return ok;
  } catch (error) {
    if (version !== microphoneRefreshVersion) return permissionState.microphone;
    console.error("Failed to check microphone permission:", error);
    statusElement.textContent = translate("settings.permission.error");
    statusElement.className = "permission-status denied";
    micButton?.classList.remove("hidden");
    permissionState.microphone = false;
    renderPermissionSummary();
    return null;
  }
}

async function requestMicrophonePermission() {
  if (microphoneProbeBusy) return;
  microphoneProbeBusy = true;
  const button = document.getElementById("checkPermission");
  if (button) button.disabled = true;
  try {
    if (currentSettings?.os === "windows") {
      await window.TypeAloudMicrophone.probe(ipc, "windows");
    } else if (currentSettings?.os === "linux") {
      linuxMicrophoneOutcome = await window.TypeAloudMicrophone.probe(ipc, "linux");
    } else {
      const current = await ipc.invoke("check-microphone-permission");
      if (current?.status === "denied" || current?.status === "restricted") {
        await ipc.invoke("open-microphone-settings");
      } else if (
        current?.status !== "granted" &&
        navigator.mediaDevices?.getUserMedia
      ) {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        stream.getTracks().forEach((track) => track.stop());
      }
    }
  } catch (error) {
    console.warn("Microphone permission action failed:", error);
  } finally {
    microphoneProbeBusy = false;
    if (button) button.disabled = false;
  }
  return await checkMicrophonePermissionStatus();
}

async function checkAccessibilityStatus() {
  if (!ipc) {
    return null;
  }

  const statusElement = document.getElementById("accessibilityStatus");
  if (!statusElement) {
    return null;
  }

  try {
    statusElement.textContent = translate("settings.permission.checking");
    statusElement.className = "permission-status";

    const result = await ipc.invoke("check-accessibility-permission");
    renderAccessibilityStatus(result);
    return result;
  } catch (error) {
    console.error("Failed to check accessibility permission:", error);
    renderAccessibilityStatus(null);
    return null;
  }
}

// Same full recheck (backend state sync + hotkey restart on grant), but
// without the "rechecking…" placeholder write — safe to run on every focus /
// broadcast without making the status line flicker. Errors keep whatever is
// currently shown rather than degrading it to the error state.
async function refreshAccessibilityQuietly() {
  if (!ipc) {
    return;
  }
  try {
    renderAccessibilityStatus(await ipc.invoke("recheck-accessibility-permission"));
  } catch (error) {
    console.error("Failed to refresh accessibility permission:", error);
  }
}

async function recheckAccessibilityPermission() {
  if (!ipc) {
    return null;
  }

  const statusElement = document.getElementById("accessibilityStatus");
  if (!statusElement) {
    return null;
  }

  try {
    statusElement.textContent = translate("settings.accessibility.rechecking");
    statusElement.className = "permission-status";

    const result = await ipc.invoke("recheck-accessibility-permission");
    renderAccessibilityStatus(result);
    return result;
  } catch (error) {
    console.error("Failed to recheck accessibility permission:", error);
    renderAccessibilityStatus(null);
    return null;
  }
}

// The About row mirrors the sidebar's build string; dev builds carry the
// counter and provenance, official builds are a bare version.
async function renderBuildLine() {
  const element = document.getElementById("settingsBuildLine");
  if (!element) {
    return;
  }
  try {
    const info = await ipc.invoke("get-build-info");
    if (!info) {
      return;
    }
    const parts = [`TypeAloud ${info.version}`];
    if (info.channel !== "official") {
      parts.push(`dev.${info.buildNumber}`);
      parts.push(`${info.gitHash}${info.gitDirty ? " (dirty)" : ""}`);
    }
    element.textContent = parts.join(" · ");
  } catch (error) {
    console.error("Failed to read build info:", error);
  }
}

async function loadSettings() {
  await initializeDependencies();

  try {
    inspectedLocalModel = null;
    currentSettings = await ipc.invoke("get-settings");
    // Raw API keys come from a dedicated command — get_settings never ships
    // them to general readers. The main window fetches them only because it now
    // owns the Settings editor; input-prompt and other windows stay blocked.
    const apiKeys = await ipc.invoke("get-api-keys");
    verifiedKeys = { ...apiKeys.verifiedKeys };
    initI18n(currentSettings.uiLanguage);
    applyTheme(currentSettings.uiTheme);

    const provider = currentSettings.provider || "openrouter";
    const providerChoice = providerForSettings(currentSettings);
    const providerSelect = document.getElementById("providerSelect");
    const uiLanguageSelect = document.getElementById("uiLanguageSelect");
    const themeSelect = document.getElementById("themeSelect");
    const languageSelect = document.getElementById("languageSelect");
    const modelSelect = document.getElementById("modelSelect");
    const nemotronLatencySelect = document.getElementById("nemotronLatencySelect");
    const autoLaunchCheck = document.getElementById("autoLaunchCheck");
    const startMinimizedCheck = document.getElementById("startMinimizedCheck");
    const mergeSpelledLettersCheck = document.getElementById("mergeSpelledLettersCheck");
    const removeFillerWordsCheck = document.getElementById("removeFillerWordsCheck");
    const apiKeyOpenRouter = document.getElementById("apiKeyOpenRouter");
    const apiKeyOpenAI = document.getElementById("apiKeyOpenAI");

    // Captured out of the payload: saveSettings replaces currentSettings with
    // the form values, which carry no backend-reported capability flags.
    gpuRuntimeSupported = !!currentSettings.gpuRuntimeSupported;
    setSelectValue(
      document.getElementById("localComputeSelect"),
      currentSettings.localCompute || "auto",
      "auto"
    );
    applyNemotronAvailability();
    inspectedLocalModel = null;
    engineCloudDrafts.clear();
    setSelectValue(providerSelect, providerChoice, "openrouter");
    expandedEngineProvider = providerSelect?.value || providerChoice;
    if (provider !== "local") {
      updateModelOptions(provider);
    }
    // Read back from the select: a stored choice this build can't offer (e.g. a
    // Nemotron config carried to an unsupported build) landed on the
    // fallback, and the dependent fields must follow what is on screen.
    toggleProviderFields(providerSelect?.value || providerChoice);

    if (apiKeyOpenRouter) {
      // Never the legacy `apiKey` mirror: it can still hold a removed provider's
      // key (Groq), which must never be sent to OpenRouter.
      apiKeyOpenRouter.value = apiKeys.apiKeyOpenRouter || "";
    }
    if (apiKeyOpenAI) {
      apiKeyOpenAI.value = apiKeys.apiKeyOpenAI || "";
    }
    resetKeyEditorStatuses();

    if (currentSettings?.os === "linux" && !linuxInputSyncBound) {
      linuxInputSyncBound = true;
      ipc.on("ui-language-updated", () => {
        renderRecordShortcut();
        renderLinuxTypingSetting();
      });
      void window.TypeAloudLinuxInput?.start(ipc, currentSettings.os, () => {
        renderRecordShortcut();
        renderLinuxTypingSetting();
      });
    }

    renderRecordShortcut();
    if (currentSettings?.os === "linux") renderLinuxTypingSetting();
    setSelectValue(uiLanguageSelect, currentSettings.uiLanguage || "auto", "auto");
    setSelectValue(themeSelect, normalizeThemePref(currentSettings.uiTheme), "elegant");
    setSelectValue(languageSelect, currentSettings.language || "auto", "auto");
    setSelectValue(document.getElementById("chineseScriptSelect"), currentSettings.chineseScript || "auto", "auto");
    setSelectValue(
      nemotronLatencySelect,
      String(currentSettings.nemotronLatencyMs || 560),
      "560"
    );
    if (provider !== "local") {
      setSelectValue(modelSelect, currentSettings.model, modelSelect?.options[0]?.value || "");
    }

    if (autoLaunchCheck) {
      autoLaunchCheck.checked = !!currentSettings.autoLaunch;
    }
    if (startMinimizedCheck) {
      startMinimizedCheck.checked = !!currentSettings.startMinimized;
    }
    if (mergeSpelledLettersCheck) {
      mergeSpelledLettersCheck.checked = currentSettings.mergeSpelledLetters !== false;
    }
    if (removeFillerWordsCheck) {
      removeFillerWordsCheck.checked = currentSettings.removeFillerWords !== false;
    }
    renderPolishFields();
    void renderPolishStats();
    const usageStatsCheck = document.getElementById("usageStatsCheck");
    if (usageStatsCheck) {
      usageStatsCheck.checked = currentSettings.usageStats !== false;
    }

    renderSettingChoices();
    await refreshLocalModelStatus();
    await refreshGpuRuntimeStatus();
    await Promise.all([
      checkMicrophonePermissionStatus(),
      checkAccessibilityStatus(),
    ]);

  } catch (error) {
    console.error("Failed to load settings:", error);
    initI18n("auto");
    applyTheme("elegant");
  }
}

let engineSwitchPending = false;

function inspectedEngineTarget() {
  const choice = document.getElementById("providerSelect")?.value || providerForSettings(currentSettings);
  const localModel = localModelForProvider(choice);
  return {
    provider: localModel ? "local" : choice,
    model: localModel || document.getElementById("modelSelect")?.value || "",
  };
}

function engineTargetLabel(target) {
  if (target.provider !== "local") {
    const labels = {
      "qwen/qwen3-asr-1.7b": "settings.engine.qwenCloud",
      "microsoft/mai-transcribe-2": "settings.engine.maiTranscribe",
      "gpt-transcribe": "settings.engine.gptTranscribe",
    };
    return labels[target.model] ? translate(labels[target.model]) : target.model;
  }
  const key = providerForSettings(target).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  return translate(`settings.engine.${key}.name`);
}

async function activateEngine(target) {
  if (engineSwitchPending) return false;
  engineSwitchPending = true;
  try {
    return await queueSettingsSave({ provider: target.provider, model: target.model });
  } finally {
    engineSwitchPending = false;
    renderEngineCards();
  }
}

function updatePolish(patch) {
  return queueSettingsOperation(async () => {
    const saved = await persistSettings(null, patch);
    if (saved && "polishEnabled" in patch) void renderPolishStats();
    return saved;
  });
}

async function saveSettings() {
  return queueSettingsSave(null);
}

function queueSettingsSave(intent) {
  // Ordinary saves read the latest active engine only when their turn runs.
  // Explicit activation carries an immutable intent rather than reading the UI later.
  return queueSettingsOperation(() => persistSettings(intent));
}

function queueSettingsOperation(operation) {
  const pending = (saveSettings.pending || Promise.resolve()).then(operation);
  // A failed external mutation must reject its caller without poisoning the queue.
  saveSettings.pending = pending.catch(() => {});
  return pending;
}

async function refreshSettingsSnapshot() {
  const snapshot = await ipc.invoke("get-settings");
  if (!snapshot || typeof snapshot.provider !== "string" || typeof snapshot.model !== "string") {
    throw new Error("Could not refresh active engine settings");
  }
  currentSettings = { ...currentSettings, ...snapshot };
  saveSettings.snapshotNeedsRefresh = false;
}

async function refreshPolishPause() {
  // Reread after queued writes: a late event must not undo a repair.
  try {
    await queueSettingsOperation(refreshSettingsSnapshot);
    renderEngineCards();
    if (connection?.kind === "polish") renderConnection();
  } catch (error) {
    console.warn("Failed to refresh polish status:", error);
  }
}

function runEngineChange(change) {
  // Enqueue the debounced edit before the external mutation, never after it.
  let flushed = null;
  if (commitTimer !== null) {
    window.clearTimeout(commitTimer);
    commitTimer = null;
    if (settingsInitialized) flushed = queueSettingsSave(null);
  }
  return queueSettingsOperation(async () => {
    if (flushed && await flushed === false) throw new Error("Could not save pending settings");
    await initializeDependencies();
    await refreshSettingsSnapshot();
    // If the mutation succeeds but its refresh fails, a later save must retry
    // the read instead of restoring the engine from a stale Settings snapshot.
    saveSettings.snapshotNeedsRefresh = true;
    try {
      return await change({ ...currentSettings });
    } finally {
      await refreshSettingsSnapshot();
      if (settingsInitialized) renderEngineCards();
    }
  });
}

async function persistSettings(intent = null, polish = {}) {
  try {
    await initializeDependencies();
    if (saveSettings.snapshotNeedsRefresh) await refreshSettingsSnapshot();
    const previous = { provider: currentSettings.provider, model: currentSettings.model };
    const target = intent || previous;
    if (intent) {
      // Selection records intent; model availability is checked before dictation.
      if (target.provider !== "local") {
        const options = modelOptions[target.provider];
        if (!options?.some((option) => option.value === target.model)) throw new Error(translate("settings.engine.invalidModel"));
        const keyId = target.provider === "openai" ? "apiKeyOpenAI" : "apiKeyOpenRouter";
        if (!document.getElementById(keyId)?.value.trim()) throw new Error(translate("settings.engine.keyRequired"));
      }
    }
    const themeSelect = document.getElementById("themeSelect");
    const settings = {
      shortcut: currentSettings.shortcut || "Ctrl+Shift",
      language: document.getElementById("languageSelect")?.value || "auto",
      uiLanguage: document.getElementById("uiLanguageSelect")?.value || "auto",
      chineseScript: document.getElementById("chineseScriptSelect")?.value || currentSettings.chineseScript || "auto",
      uiTheme: normalizeThemePref(themeSelect ? themeSelect.value : "elegant"),
      model: target.model,
      microphone: currentSettings.microphone,
      autoLaunch: !!document.getElementById("autoLaunchCheck")?.checked,
      startMinimized: !!document.getElementById("startMinimizedCheck")?.checked,
      mergeSpelledLetters: document.getElementById("mergeSpelledLettersCheck")?.checked
        ?? currentSettings.mergeSpelledLetters !== false,
      removeFillerWords: document.getElementById("removeFillerWordsCheck")?.checked
        ?? currentSettings.removeFillerWords !== false,
      polishEnabled: polish.polishEnabled ?? currentSettings.polishEnabled === true,
      polishMode: polish.polishMode ?? currentSettings.polishMode ?? "typealoud",
      polishStyle: polish.polishStyle ?? currentSettings.polishStyle ?? "standard",
      polishModel: currentSettings.polishModel ?? "luna",
      usageStats: document.getElementById("usageStatsCheck")?.checked
        ?? currentSettings.usageStats !== false,
      provider: target.provider,
      localCompute: document.getElementById("localComputeSelect")?.value || "auto",
      nemotronLatencyMs: Number(
        document.getElementById("nemotronLatencySelect")?.value || 560
      ),
    };

    const saved = await ipc.invoke("save-settings", settings);
    if (saved === false) throw new Error(translate("settings.saveError"));
    currentSettings = { ...currentSettings, ...settings };
    if (!settings.polishEnabled || polish.polishMode) currentSettings.polishPaused = false;
    if (intent && target.provider === "local" && isQwenChoice(providerForSettings(target))) {
      currentSettings.qwenModel = target.model;
    }
    toggleProviderFields(document.getElementById("providerSelect")?.value || providerForSettings(currentSettings));
    showSaveStatus("ok", translate("settings.saved"));
    renderEngineCards();
    return true;
  } catch (error) {
    console.error("Failed to save settings:", error);
    showSaveStatus("error", translate("settings.saveError"));
    renderEngineCards();
    return false;
  }
}

async function initializeSettingsPage() {
  if (settingsInitialized) {
    return;
  }

  await initializeDependencies();
  bindEventHandlers();
  setupShortcutSync();
  setupThemeSync();
  setupLocalModelSync();
  setupGpuRuntimeSync();
  setupDiagnosticLogPanel();
  setupUsagePreviewPanel();
  void setupUpdatesPanel();
  await loadSettings();
  activateSettingsTab(activeSettingsTab);
  settingsInitialized = true;
  document.documentElement.setAttribute("data-settings-bootstrap-complete", "1");
}

// Tray commands can arrive while a modal is open or a prior load is still
// reading the settings. Never reload its backing selects under a live draft.
function showSettings(target = null) {
  const pending = (showSettings.pending || Promise.resolve()).then(() => presentSettings(target));
  showSettings.pending = pending;
  return pending;
}

async function presentSettings(target) {
  const wasInitialized = settingsInitialized;
  try {
    if (connection) {
      if (!target) return;
      if (connection.kind === "transcription" && !connection.busy && !byId("connectionInput").value &&
          target.startsWith("engine:")) {
        pendingSettingsTarget = null;
        selectService(target.slice("engine:".length));
      } else {
        // Keep typed credentials and in-flight verifications intact. Only
        // the latest navigation request matters when this dialog closes.
        pendingSettingsTarget = target;
      }
      return;
    }
    await initializeSettingsPage();
    if (wasInitialized) {
      await saveSettings.pending;
      await loadSettings();
    }

    if (typeof target === "string" && target.startsWith("engine:")) {
      activateSettingsTab("dictation");
      const choice = target.slice("engine:".length);
      openConnection("transcription", choice);
      return;
    }

    if (target === "engines-more" || target === "engines") {
      activateSettingsTab("dictation");
      openConnection("transcription");
      return;
    }

    if (typeof target === "string" && target.startsWith("local-model")) {
      activateSettingsTab("dictation");
      const model = target.split(":", 2)[1] || QWEN_LOCAL_MODEL;
      revealLocalModelPanel(model);
      return;
    }

    const resolvedTarget = target === "system" ? "app" : target === "engines" ? "dictation" : target;
    activateSettingsTab(SETTINGS_TABS.includes(resolvedTarget) ? resolvedTarget : activeSettingsTab);
  } catch (error) {
    console.error("Failed to initialize settings page:", error);
    document.documentElement.setAttribute(
      "data-settings-bootstrap-error",
      String(error?.message || error)
    );
  }
}

window.TypeAloudSettings = {
  show: showSettings,
  runEngineChange,
  verifyHomeKey,
  hasUsableKey: (provider, keys) => !keyProblem(provider, String(keys?.[KEY_INPUT_IDS[provider]] || "").trim()),
  save: saveSettings,
  refreshPolish: (enabled) => {
    if (typeof enabled === "boolean") currentSettings.polishEnabled = enabled;
    renderPolishFields();
    void renderPolishStats();
  },
};

document.documentElement.setAttribute("data-settings-handlers-exposed", "1");
})();
