import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import test from "node:test";
import vm from "node:vm";
const source = readFileSync(new URL("./main.js", import.meta.url), "utf8");
const html = readFileSync(new URL("./main.html", import.meta.url), "utf8");
const policy = await import("./onboarding-layout.mjs");
const css = readFileSync(new URL("./main.css", import.meta.url), "utf8");
function extract(name) {
  const start = source.search(new RegExp(`(?:async )?function ${name}\\(`));
  assert.notEqual(start,-1,`${name} must exist`);
  const next = source.slice(start+1).search(/\n(?:async )?function /);
  return next === -1 ? source.slice(start) : source.slice(start,start+1+next);
}

test("named onboarding DOM follows approved page order and has scroll-safe content", () => {
  assert.deepEqual([...html.matchAll(/data-ob-step="([^"]+)"/g)].map(match=>match[1]),["welcome","privacy","engine","polish","microphone","accessibility","shortcut","practice"]);
  assert.match(css,/\[hidden\]\s*\{\s*display:\s*none\s*!important/);
  assert.match(css,/\.onboard-page\s*\{[^}]*overflow-y:\s*auto/s);
  assert.match(css,/\.onboard-page-content\s*\{[^}]*margin-block:\s*auto/s);
});

test("onboarding stores local intent before starting download, and completion never reselects provider", async () => {
  const calls=[];
  const context=vm.createContext({
    obLocalErrors:{},obLocalStatuses:{},obLocalVersions:{},
    obSelectLocal:async model=>{calls.push(["select",model]);return true;},
    renderObLocal(){},renderObFooter(){},renderObFinal(){},
    obScheduleAdvance:step=>calls.push(["advance",step]),
    obRefreshLocalStatus(){},
    ipc:{invoke:async(...args)=>calls.push(args)},
  });
  vm.runInContext(extract("obStartLocalDownload"),context);
  await context.obStartLocalDownload("qwen");
  assert.deepEqual(calls.slice(0,2),[["select","qwen"],["download-local-model","qwen"]]);
  assert.ok(calls.some(call=>call[0]==="advance"&&call[1]==="engine"));
  const progress=source.slice(source.indexOf('ipc.on("local-model-download-progress"'),source.indexOf('ipc.on("activity-updated"'));
  assert.doesNotMatch(progress,/obSelectLocal|set-local-model|set-provider/);
});

test("opening Settings pauses the wizard and resume preserves its named step", async () => {
  assert.match(extract("showPage"),/pauseOnboarding/);
  const overlay={hidden:false};
  const context=vm.createContext({
    document:{getElementById:()=>overlay,querySelectorAll:()=>[]},
    window:{clearTimeout(){}},obCurrent:"microphone",obAdvanceTimer:123,obPaused:false,
    onboardingVisible:()=>!overlay.hidden,renderObResume(){},renderOnboarding(){},obRefreshMicState(){},obRefreshLocalStatus(){},refreshReadiness(){},
    syncHotkeyProbe(){},
  });
  vm.runInContext(extract("pauseOnboarding")+"\n"+extract("resumeOnboarding"),context);
  context.pauseOnboarding();
  assert.equal(overlay.hidden,true);
  assert.equal(context.obPaused,true);
  context.resumeOnboarding();
  assert.equal(overlay.hidden,false);
  assert.equal(context.obCurrent,"microphone");
  assert.equal(context.obPaused,false);
});

function microphoneHarness() {
  const nodes = { obMicActions: testNode(), obNextBtn: {}, obStepSkipBtn: {} };
  let finishProbe;
  let probeCalls = 0;
  const context = vm.createContext({
    document: { getElementById: id => nodes[id] }, onboardingVisible: () => true,
    obCurrent: "microphone", obMicState: "unknown", obMicTest: { busy: false, outcome: null },
    obMicRefreshVersion: 0, obAdvanceTimer: null, cachedSettings: { os: "windows" },
    ipc: { invoke: async () => ({ status: "granted" }) },
    window: { TypeAloudMicrophone: { probe: () => new Promise(resolve => { probeCalls++; finishProbe = resolve; }) } },
    obSteps: () => ["microphone", "shortcut", "practice"], t: key => key,
    renderObDownloadFooter() {}, renderObFinal() {}, obMaybeAutoDownload() {},
    renderOnboarding() { context.renderObFooter(); },
    obActionHint: label => ({ label }), obActionButton: (label, click) => ({ label, click }), obStatusPill: label => ({ label }),
    obScheduleAdvance() { assert.fail("the microphone step must not auto-advance"); },
  });
  vm.runInContext([
    "obStepSatisfied", "obMove", "renderObFooter", "renderObMic", "obRefreshMicState", "obEnableMic",
  ].map(extract).join("\n"), context);
  context.renderObFooter();
  return { context, nodes, completeProbe: outcome => finishProbe(outcome), probeCalls: () => probeCalls };
}

test("only a successful microphone test unlocks Next, even with permission already granted", async () => {
  const { context, nodes, completeProbe, probeCalls } = microphoneHarness();
  assert.equal(nodes.obNextBtn.disabled, true);
  await context.obRefreshMicState();
  assert.equal(context.obMicState, "granted");
  assert.equal(nodes.obNextBtn.disabled, true);
  assert.equal(nodes.obStepSkipBtn.textContent, "onboarding.skipStep");
  assert.ok(nodes.obMicActions.children.some(node => node.label === "microphoneAccess.check"));

  for (const [outcome, hint] of [["denied", "denied"], ["no-device", "unavailable"], ["error", "error"], ["ok", null]]) {
    const check = context.obEnableMic();
    await context.obEnableMic(); // Repeated clicks must not start another test.
    assert.equal(nodes.obNextBtn.disabled, true);
    assert.equal(nodes.obStepSkipBtn.hidden, false);
    assert.equal(nodes.obMicActions.children[0].label, "microphoneAccess.checking");
    assert.equal(nodes.obMicActions.children.at(-1).disabled, true);
    context.obMove(1);
    assert.equal(context.obCurrent, "microphone");
    completeProbe(outcome);
    await check;
    assert.equal(context.obCurrent, "microphone", "the user must click Next after passing");
    assert.equal(nodes.obNextBtn.disabled, outcome !== "ok");
    assert.equal(nodes.obStepSkipBtn.hidden, outcome === "ok");
    assert.equal(nodes.obMicActions.children[0].label, hint ? `microphoneAccess.${hint}` : "onboarding.mic.granted");
  }
  assert.equal(probeCalls(), 4);
  context.obMove(1);
  assert.equal(context.obCurrent, "shortcut");
});

test("explicit skip advances without passing the microphone test", () => {
  const { context, nodes } = microphoneHarness();
  context.obMove(1);
  assert.equal(context.obCurrent, "microphone");
  assert.equal(nodes.obStepSkipBtn.hidden, false);
  context.obMove(1, { skip: true });
  assert.equal(context.obCurrent, "shortcut");
  assert.equal(context.obStepSatisfied("microphone"), false);
});

test("practice gives feedback and a History fallback", () => {
  assert.match(html,/id="obTryFeedback"[^>]*aria-live="polite"/);
  assert.match(html,/onboarding.try.historyHint/);
  assert.match(source,/obTryInput"\)\?\.addEventListener\("input", noteObPracticeEdit\)/);
  assert.match(source,/ipc\.on\("dictation-insertion", \(_event, payload\) => noteObPracticeInsertion\(payload\)\)/);
  assert.match(source,/ipc\.on\("activity-updated", \(\) => void loadActivities\(\)\)/);
  assert.doesNotMatch(html, /id="obTryTip"/);
  assert.doesNotMatch(extract("renderObKeycaps"), /translateShortcut|onboarding.try.tip/);
  assert.match(extract("renderObFinal"),/obDownloadLabel/);
});

test("required settings and Qwen 1.7B copy is translated, with bounded local privacy", () => {
  const context=vm.createContext({window:{},document:{documentElement:{setAttribute(){}}},navigator:{language:"en"}});
  vm.runInContext(readFileSync(new URL("./i18n.js",import.meta.url),"utf8"),context);
  const {setLanguage,t}=context.window.TypeAloudI18n;
  for(const key of ["settings.pageSubtitle","settings.engine.active","settings.engine.activeModel","settings.engine.details","settings.engine.notReadyKey","settings.engine.notReadyDownload","settings.engine.switchFailed","settings.engine.invalidModel","settings.engine.keyRequired","settings.engine.cloudNotice","settings.engine.qwen.description","settings.engine.more","settings.engine.qwenSize.suggest","settings.engine.qwenSize.slow","home.engineMore","home.engineCaptionLocalQwenLarge","settings.apiProvider.localQwenLarge"]) {
    setLanguage("en");const en=t(key);setLanguage("zh");assert.notEqual(t(key),en,key);assert.match(t(key),/[\u4e00-\u9fff]/,key);
  }
  assert.match(t("onboarding.privacy.title"),/本地听写/);
  assert.doesNotMatch(t("onboarding.key.openrouterDesc"),/大多数|免费随便/);
});

test("engine advance is scheduled before a long model download resolves", async () => {
  let finishDownload;
  const advances=[];
  const context=vm.createContext({
    obLocalErrors:{},obLocalStatuses:{},obLocalVersions:{},
    obSelectLocal:async()=>true,
    renderObLocal(){},renderObFooter(){},renderObFinal(){},obRefreshLocalStatus(){},
    obScheduleAdvance:step=>advances.push(step),
    ipc:{invoke:()=>new Promise(resolve=>{finishDownload=resolve;})},
  });
  vm.runInContext(extract("obStartLocalDownload"),context);
  let finished=false;
  const task=context.obStartLocalDownload("qwen").then(()=>{finished=true;});
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(advances,["engine"]);
  assert.equal(finished,false);
  assert.equal(context.obLocalStatuses.qwen.state,"downloading");
  finishDownload(true);await task;
});

test("the download event handler preserves a OpenRouter choice made while local download runs", () => {
  const handlers={}, mutations=[];
  const context=vm.createContext({
    cachedSettings:{provider:"openrouter",engineReady:true},obLocalVersions:{},obLocalStatuses:{},obLocalErrors:{},
    normalizeLocalModel:model=>model,applyEngineDownloadProgress(){},renderHomeLocalReadiness(){},renderObLocal(){},renderObFooter(){},renderObFinal(){},refreshReadiness(){},obRefreshLocalStatus(){},
    obSelectLocal:model=>{mutations.push(model);context.cachedSettings.provider="local";},
    ipc:{on:(event,handler)=>{handlers[event]=handler;}},
  });
  const progress=source.slice(source.indexOf('ipc.on("local-model-download-progress"'),source.indexOf('ipc.on("activity-updated"'));
  vm.runInContext(progress,context);
  handlers["local-model-download-progress"](null,{model:"qwen",state:"ready",downloadedBytes:100,totalBytes:100});
  assert.equal(context.cachedSettings.provider,"openrouter");
  assert.equal(context.obLocalStatuses.qwen.state,"ready");
  assert.deepEqual(mutations,[]);
});

test("resuming after a Settings provider switch uses the current provider's key form", () => {
  const input={value:"previous-provider-secret"};
  const context=vm.createContext({
    onboardingVisible:()=>true,
    cachedSettings:{provider:"openrouter",engineReady:true},obKeyProvider:"openai",obSelectionPending:false,obKeyStatus:"idle",obKeyError:"",
    document:{querySelectorAll:()=>[],getElementById:id=>id==="obKeyInput"?input:null},t:key=>key,
  });
  vm.runInContext(extract("renderObKey"),context);
  context.renderObKey();
  assert.equal(context.obKeyProvider,"openrouter");
  assert.equal(input.value,"");
});

test("Home local-model readiness stays actionable when ready and reacts to download progress", () => {
  const makeNode=tag=>({tag,children:[],listeners:{},appendChild(node){this.children.push(node);},addEventListener(event,handler){this.listeners[event]=handler;}});
  const label={textContent:""};
  const context=vm.createContext({
    document:{createElement:makeNode,getElementById:()=>label},makeIcon:()=>makeNode("icon"),
    cachedSettings:{provider:"local",model:"qwen"},engineAvailability:new Map([["local-qwen",{state:"downloading"}]]),
    selectedEngineValue:()=>"local-qwen",obDownloadLabel:()=>"35%",t:()=>"Local model",
  });
  vm.runInContext(extract("buildPill"),context);
  const onFix=()=>{};
  const pill=context.buildPill({label:"Ready",ok:true,onFix,alwaysAction:true,labelId:"homeLocalModelStatus"});
  assert.equal(pill.tag,"button");
  assert.equal(pill.listeners.click,onFix);
  assert.equal(pill.children[1].id,"homeLocalModelStatus");
  vm.runInContext(extract("renderHomeLocalReadiness"),context);
  context.renderHomeLocalReadiness();
  assert.equal(label.textContent,"Local model · 35%");
});

test("onboarding card includes padding inside viewport-limited dimensions", () => {
  assert.match(css, /\.onboard-card\s*\{[^}]*box-sizing:\s*border-box/s);
});

function testNode(tag = "div") {
  return {
    tag, children: [], hidden: false, textContent: "", attrs: {}, listeners: {},
    classList: { toggle() {} },
    appendChild(node) { this.children.push(node); return node; },
    replaceChildren(...nodes) { this.children = nodes; },
    setAttribute(name, value) { this.attrs[name] = value; },
    addEventListener(name, handler) { this.listeners[name] = handler; },
    focus(options) { this.focusOptions = options; },
  };
}

test("privacy explains local dictation without a cloud routing diagram or translation", () => {
  const privacy = html.slice(html.indexOf('data-ob-step="privacy"'), html.indexOf('<!-- Engine -->'));
  assert.doesNotMatch(privacy, /ob-flow-arrow|nodeCloud|privacy\.arrow|privacy\.line1/);
  const context = vm.createContext({window:{},document:{documentElement:{setAttribute(){}}},navigator:{language:"en"}});
  vm.runInContext(readFileSync(new URL("./i18n.js",import.meta.url),"utf8"),context);
  for (const language of ["en", "zh"]) {
    context.window.TypeAloudI18n.setLanguage(language);
    const copy = [...privacy.matchAll(/data-i18n="([^"]+)"/g)].map(match => context.window.TypeAloudI18n.t(match[1])).join(" ");
    assert.doesNotMatch(copy, /OpenRouter|OpenAI|API|\bkey\b|translat|云端|翻译|账户/i);
    assert.match(copy, language === "zh" ? /本地/ : /local/i);
  }
});

test("local and cloud engine cards have explicit icons and local benefit badges", () => {
  const context = vm.createContext({
    ENGINE_OPTIONS:[{value:"local-qwen",model:"qwen"},{value:"openai",label:"OpenAI"}],
    document:{createElement:testNode},makeIcon:name=>({...testNode("span"),textContent:name}),t:key=>key,
  });
  vm.runInContext(extract("obEngineCard"),context);
  const flatten = node => [node, ...node.children.flatMap(flatten)];
  const local = flatten(context.obEngineCard({value:"local-qwen",recommended:true}));
  const cloud = flatten(context.obEngineCard({value:"openai"}));
  assert.ok(local.some(node => node.textContent === "computer"));
  assert.ok(cloud.some(node => node.textContent === "cloud"));
  assert.ok(local.some(node => node.textContent === "onboarding.key.localRecommendedTag"));
  assert.ok(local.some(node => node.textContent === "onboarding.key.localKind"));
  assert.ok(cloud.some(node => node.textContent === "onboarding.key.cloudKind"));
});

test("ready practice hides the checklist and focuses without scrolling away the title", () => {
  const nodes = Object.fromEntries(["obTryTitle","obTryLead","obFinalIcon","obTryBox","obTryInput","obChecklist","obHistoryHint"].map(id=>[id,testNode()]));
  const page = {...testNode(),scrollTop:180};
  const context = vm.createContext({
    onboardingVisible:()=>true,obCurrent:"practice",obTryFocused:false,obPracticeAttempt:null,
    obEngineState:()=>({ready:true}),obSteps:()=>["engine","microphone","accessibility","practice"],obAxGranted:true,
    cachedSettings:{provider:"local",model:"qwen"},obMicState:"unknown",obMicTest:{outcome:null},engineAvailability:new Map(),
    t:key=>key,
    document:{getElementById:id=>nodes[id]||null,querySelector:()=>page,createElement:testNode},
    makeIcon:name=>({...testNode(),textContent:name}),obDownloadLabel:()=>"Ready",renderObPracticeFeedback(){},
  });
  vm.runInContext(["renderObReadySummary","obSetupItems","renderObFinal"].map(extract).join("\n"),context);
  context.renderObFinal();
  assert.equal(nodes.obChecklist.hidden,true);
  assert.equal(nodes.obChecklist.children.length,0);
  assert.equal(nodes.obTryBox.hidden,false);
  assert.equal(nodes.obTryInput.focusOptions?.preventScroll,true);
  assert.equal(page.scrollTop,0);
  page.scrollTop=20;
  context.renderObFinal();
  assert.equal(page.scrollTop,20,"background refresh must not move the user's scroll position");
  context.obMicState="denied";
  context.renderObFinal();
  assert.equal(nodes.obTryBox.hidden,true,"a known permission denial is still a practice blocker");
});

test("Accessibility action remains connected to the native permission flow", () => {
  let opens=0;
  const container=testNode();
  const context=vm.createContext({
    document:{getElementById:()=>container},onboardingVisible:()=>true,obAxGranted:false,axGuideWaiting:false,axGuideTimedOut:false,t:key=>key,
    obActionButton:(label,click)=>({label,click}),obActionHint:label=>({label}),startAccessibilityFlow:()=>{opens++;},
  });
  vm.runInContext(extract("renderObAx"),context);
  context.renderObAx();
  assert.equal(container.children[0].label,"readiness.axGuide.open");
  container.children[0].click();
  assert.equal(opens,1);
});

test("Accessibility heading names TypeAloud as the actor", () => {
  const context=vm.createContext({window:{},document:{documentElement:{setAttribute(){}}},navigator:{language:"zh"}});
  vm.runInContext(readFileSync(new URL("./i18n.js",import.meta.url),"utf8"),context);
  context.window.TypeAloudI18n.setLanguage("zh");
  assert.equal(context.window.TypeAloudI18n.t("onboarding.ax.title"),"让 TypeAloud 为你输入文字");
});

test("compact practice summary reflects verified state and applicable platform steps", () => {
  const summary=testNode();
  const context=vm.createContext({
    document:{getElementById:()=>summary,createElement:testNode},
    makeIcon:name=>({...testNode(),textContent:name}),t:key=>key,obMicState:"granted",
  });
  vm.runInContext(extract("renderObReadySummary"),context);
  const steps=[{step:"engine",label:"Engine",ok:true},{step:"microphone",label:"Microphone",ok:true},{step:"accessibility",label:"Accessibility",ok:true}];
  context.renderObReadySummary(steps,true);
  assert.equal(summary.hidden,false);
  assert.equal(summary.children.length,3);
  assert.ok(summary.children.every(row=>row.children[0].textContent==="check"));
  context.obMicState="unknown";
  context.renderObReadySummary(steps.slice(0,2),true);
  assert.equal(summary.children.length,2);
  assert.equal(summary.children[1].children[0].textContent,"help_outline");
  assert.equal(summary.children[1].children[1].textContent,"onboarding.try.micUnchecked");
  context.renderObReadySummary(steps,false);
  assert.equal(summary.hidden,true);
  assert.equal(summary.children.length,0);
});

test("the shortcut step allows Next without a detected press and uses a selection-only picker", () => {
  const nodes={obNextBtn:{},obStepSkipBtn:{}};
  const context=vm.createContext({
    document:{getElementById:id=>nodes[id]},obCurrent:"shortcut",onboardingVisible:()=>true,
    renderObDownloadFooter(){},t:key=>key,
  });
  vm.runInContext(extract("obStepSatisfied")+"\n"+extract("renderObFooter"),context);
  context.renderObFooter();
  assert.equal(nodes.obNextBtn.disabled,false);
  assert.equal(nodes.obStepSkipBtn.hidden,true);
  assert.match(extract("renderObShortcut"),/showTester: false/);
});

function practiceHarness() {
  const input = { value: "" };
  const nodes = {
    obTryBox:{hidden:false},obTryInput:input,obTryFeedback:testNode(),obNextBtn:{},obStepSkipBtn:{},
  };
  let finishes = 0;
  const document={getElementById:id=>nodes[id],activeElement:input,hasFocus:()=>true};
  const context=vm.createContext({
    document,obCurrent:"practice",onboardingVisible:()=>true,obAdvanceTimer:null,
    obPracticeAttempt:null,obPracticePassed:false,renderObDownloadFooter(){},
    finishOnboarding:()=>finishes++,t:key=>key,
  });
  vm.runInContext([
    "obStepSatisfied","renderObFooter","obMove","focusedObPracticeInput","liveObPracticeAttempts","beginObPractice",
    "noteObPracticeAction","noteObPracticeEdit","noteObPracticeInsertion","updateObPracticeResult","renderObPracticeFeedback",
  ].map(extract).join("\n"),context);
  context.renderObFooter();
  context.renderObPracticeFeedback();
  return { context, document, input, nodes, finishes:()=>finishes };
}

test("only a trusted modifier in the focused Windows practice field notifies the native backup", () => {
  const { context, document, input, nodes } = practiceHarness();
  const invoked = [];
  context.ipc = { invoke: async (...args) => invoked.push(args) };
  context.cachedSettings = { os: "windows" };
  vm.runInContext(extract("noteObPracticeKeyDown"), context);
  const key = { code: "MetaLeft", isTrusted: true, repeat: false };
  context.noteObPracticeKeyDown({ ...key, isTrusted: false });
  context.noteObPracticeKeyDown({ ...key, repeat: true });
  context.noteObPracticeKeyDown({ ...key, code: "KeyA" });
  document.activeElement = {};
  context.noteObPracticeKeyDown(key);
  document.activeElement = input;
  nodes.obTryBox.hidden = true;
  context.noteObPracticeKeyDown(key);
  nodes.obTryBox.hidden = false;
  context.cachedSettings.os = "macos";
  context.noteObPracticeKeyDown(key);
  assert.deepEqual(invoked, []);
  context.cachedSettings.os = "windows";
  context.noteObPracticeKeyDown(key);
  assert.deepEqual(invoked, [["practice-key-down"]]);
  assert.equal(nodes.obNextBtn.disabled, true);
});

test("practice requires a real insertion and a trusted edit, regardless of event order", () => {
  for (const insertionFirst of [false,true]) {
    const {context,input,nodes,finishes}=practiceHarness();
    assert.equal(nodes.obNextBtn.disabled,true);
    assert.equal(nodes.obStepSkipBtn.hidden,false);
    assert.equal(nodes.obStepSkipBtn.textContent,"onboarding.try.skip");
    context.obMove(1);
    assert.equal(finishes(),0,"ordinary Next cannot bypass practice");

    input.value="manually typed";
    context.noteObPracticeEdit({isTrusted:true});
    context.noteObPracticeInsertion({dispatchedAtUnixMs:1,inserted:true});
    assert.equal(nodes.obNextBtn.disabled,true);
    context.beginObPractice({dispatchedAtUnixMs:2});
    const insert=()=>context.noteObPracticeInsertion({dispatchedAtUnixMs:2,inserted:true});
    const edit=()=>{
      input.value+=" real dictation";
      context.noteObPracticeEdit({isTrusted:true});
    };
    (insertionFirst ? insert : edit)();
    assert.equal(nodes.obNextBtn.disabled,true,"one signal on its own does not pass");
    (insertionFirst ? edit : insert)();
    assert.equal(nodes.obNextBtn.disabled,false);
    assert.equal(nodes.obStepSkipBtn.hidden,true);
    assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.success");
    context.obMove(1);
    assert.equal(finishes(),1);
  }
});

test("stale, unfocused and failed insertions do not pass; explicit skip still works when blocked", () => {
  const {context,document,input,nodes,finishes}=practiceHarness();
  document.hasFocus=()=>false;
  context.beginObPractice({dispatchedAtUnixMs:1});
  assert.equal(context.obPracticeAttempt,null,"dictation in another app is not practice");
  document.hasFocus=()=>true;
  context.beginObPractice({dispatchedAtUnixMs:2});
  input.value="synthetic input";
  context.noteObPracticeEdit({isTrusted:false});
  assert.equal(context.obPracticeAttempt.edited,false);
  context.noteObPracticeEdit({isTrusted:true});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:1,inserted:true});
  assert.equal(nodes.obNextBtn.disabled,true);
  context.noteObPracticeInsertion({dispatchedAtUnixMs:2,inserted:false});
  assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.historyFallback");
  assert.equal(nodes.obNextBtn.disabled,true);
  nodes.obTryBox.hidden=true;
  context.beginObPractice({dispatchedAtUnixMs:3});
  assert.equal(context.obPracticeAttempt.start,2,"a blocked practice box cannot start an attempt");
  context.obMove(1,{skip:true});
  assert.equal(finishes(),1);
});

test("practice shows that the real shortcut arrived without treating a tap as success", () => {
  const {context,input,nodes}=practiceHarness();
  assert.equal(nodes.obTryFeedback.hidden,true);
  context.beginObPractice({dispatchedAtUnixMs:5});
  assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.holding");
  context.noteObPracticeAction("tap");
  assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.tap");
  input.value="unrelated input";
  context.noteObPracticeEdit({isTrusted:true});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:5,inserted:true});
  assert.equal(nodes.obNextBtn.disabled,true);
  context.beginObPractice({dispatchedAtUnixMs:6});
  context.noteObPracticeAction("locked");
  assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.locked");
  context.noteObPracticeAction(null);
  assert.equal(nodes.obTryFeedback.hidden,true);
  assert.equal(nodes.obNextBtn.disabled,true);
});

test("successful Windows practice still accepts another hold without relocking Finish", () => {
  const {context,input,nodes}=practiceHarness();
  const invoked=[];
  context.cachedSettings={os:"windows"};
  context.ipc={invoke:async (...args)=>invoked.push(args)};
  vm.runInContext(extract("noteObPracticeKeyDown"),context);
  const key={code:"MetaLeft",isTrusted:true,repeat:false};

  for (const [attempt, text] of [[7,"First sentence."],[8," Second sentence."]]) {
    context.noteObPracticeKeyDown(key);
    context.beginObPractice({dispatchedAtUnixMs:attempt});
    assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.holding");
    assert.equal(nodes.obNextBtn.disabled,attempt===7);
    input.value+=text;
    context.noteObPracticeEdit({isTrusted:true});
    context.noteObPracticeInsertion({dispatchedAtUnixMs:attempt,inserted:true});
    assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.success");
    assert.equal(nodes.obNextBtn.disabled,false);
  }
  assert.equal(input.value,"First sentence. Second sentence.");
  assert.deepEqual(invoked,[["practice-key-down"],["practice-key-down"]]);

  context.beginObPractice({dispatchedAtUnixMs:9});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:9,inserted:false});
  assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.historyFallback");
  assert.equal(nodes.obNextBtn.disabled,false,"a later failure does not undo a completed practice");
});

test("a sentence still transcribing when the next hold starts still passes practice", () => {
  for (const second of ["tap","cancelled","holding"]) {
    for (const insertionFirst of [false,true]) {
      const {context,input,nodes}=practiceHarness();
      context.beginObPractice({dispatchedAtUnixMs:10});
      context.noteObPracticeAction(null);
      // The first sentence is still being transcribed when the second hold starts.
      context.beginObPractice({dispatchedAtUnixMs:11});
      if (second !== "holding") context.noteObPracticeAction(second);
      const insert=()=>context.noteObPracticeInsertion({dispatchedAtUnixMs:10,inserted:true});
      const edit=()=>{
        input.value+="First sentence.";
        context.noteObPracticeEdit({isTrusted:true});
      };
      (insertionFirst ? insert : edit)();
      assert.equal(nodes.obNextBtn.disabled,true,"one signal on its own does not pass");
      (insertionFirst ? edit : insert)();
      assert.equal(nodes.obNextBtn.disabled,false,`first sentence passes (second: ${second})`);
      assert.equal(nodes.obStepSkipBtn.hidden,true);
      if (second === "holding") {
        assert.equal(context.obPracticeAttempt.start,11,"the second hold keeps its own feedback");
        assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.holding");
      } else {
        assert.equal(context.obPracticeAttempt,null);
        assert.equal(nodes.obTryFeedback.textContent,"onboarding.try.success");
      }
    }
  }
});

test("a later hold's failure does not let an unrelated insertion pass, and the chain stays short", () => {
  const {context,input,nodes}=practiceHarness();
  context.beginObPractice({dispatchedAtUnixMs:20});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:20,inserted:false});
  context.beginObPractice({dispatchedAtUnixMs:21});
  assert.equal(context.obPracticeAttempt.previous,null,"a failed attempt is not kept waiting");
  context.noteObPracticeAction("tap");
  input.value="typed by hand";
  context.noteObPracticeEdit({isTrusted:true});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:20,inserted:true});
  context.noteObPracticeInsertion({dispatchedAtUnixMs:21,inserted:true});
  assert.equal(nodes.obNextBtn.disabled,true);
  assert.equal(context.liveObPracticeAttempts().length,0);
});

test("only the one-time shortcut prompt uses a tester; Settings and onboarding leave real dictation alone", () => {
  const invoked=[];
  const pages={"settings-page":{classList:{contains:()=>false}}};
  const context=vm.createContext({
    document:{getElementById:id=>pages[id]},hotkeyProbeOn:false,obCurrent:"shortcut",visible:true,
    onboardingVisible:()=>context.visible,ipc:{invoke:async(...args)=>invoked.push(args)},console,Promise,
    intro:false,shortcutIntroVisible:()=>context.intro,
  });
  vm.runInContext(extract("syncHotkeyProbe").replace("let hotkeyProbeOn = false;",""),context);
  context.syncHotkeyProbe();
  context.obCurrent="practice";
  context.syncHotkeyProbe();
  assert.deepEqual(invoked,[]);
  context.visible=false;
  pages["settings-page"].classList.contains=()=>true;
  context.syncHotkeyProbe();
  assert.deepEqual(invoked,[],"opening Settings must not switch to probe mode");
  pages["settings-page"].classList.contains=()=>false;
  context.syncHotkeyProbe();
  context.intro=true;
  context.syncHotkeyProbe();
  context.visible=true;
  context.syncHotkeyProbe();
  assert.deepEqual(invoked,[
    ["set-hotkey-probe",true],["set-hotkey-probe",false],
  ]);
});

function setupHarness({ progress = {}, settings = {}, status = "absent", step = "privacy", activities = [] } = {}) {
  const stored = new Map([["typealoud.onboardingProgress", JSON.stringify(progress)]]);
  const calls = [];
  const overlay = { hidden: false };
  const context = vm.createContext({
    OB_PROGRESS_KEY: "typealoud.onboardingProgress",
    cachedSettings: { onboardingCompleted: false, localCapable: true, provider: "local", model: "qwen-small", engineReady: false, os: "windows", ...settings },
    cachedActivities: activities, onboardingPolicy: policy, console,
    window: { localStorage: { getItem: key => stored.get(key) ?? null, setItem: (key, value) => stored.set(key, value) }, clearTimeout() {},
      TypeAloudSettings: { runEngineChange: run => run() } },
    document: { getElementById: id => id === "onboarding" ? overlay : null },
    navigator: { platform: "Win32" }, t: key => key,
    obCurrent: step, obPaused: false, obAdvanceTimer: null, obPracticeAttempt: null, obAxGranted: true, obMicState: "granted",
    obKeyProvider: "openrouter", obKeyStatus: "idle", obKeyError: "",
    obLocalStatuses: { "qwen-small": { state: status } }, obLocalErrors: {}, obLocalVersions: {}, obLocalDownloadFailed: new Set(),
    obAutoDownloadModel: "", obSelectionPending: false, NEMOTRON_LOCAL_MODEL: "nemotron",
    renderObResume() {}, renderObLocal() {}, renderObFooter() {}, renderObFinal() {}, renderObKey() {}, renderOnboarding() {},
    syncHotkeyProbe() {}, refreshReadiness: async () => {}, obRefreshLocalStatus() {}, obRefreshMicState() {},
    obStepSatisfied: () => true, obSelectLocal: async () => { calls.push(["select"]); return true; },
    obScheduleAdvance: from => calls.push(["advance", from]),
    showOnboarding: at => calls.push(["show", at]),
    ipc: { invoke: async (...args) => { calls.push(args); return true; } },
  });
  vm.runInContext([
    "obSteps", "onboardingVisible", "obProgress", "saveObProgress", "openUnfinishedOnboarding", "pauseOnboarding", "finishOnboarding",
    "obMove", "obMaybeAutoDownload", "obStopDownload", "obStartLocalDownload", "obChooseCloud", "obEngineState", "obSetupItems",
  ].map(extract).join("\n"), context);
  return { context, calls, overlay, progress: () => JSON.parse(stored.get("typealoud.onboardingProgress")) };
}
const settle = () => new Promise(resolve => setImmediate(resolve));

test("passing the privacy page starts the model download and stays on the engine page", async () => {
  const { context, calls } = setupHarness();
  context.obMaybeAutoDownload();
  assert.deepEqual(calls, [], "nothing downloads before the privacy page is passed");
  context.obMove(1);
  await settle();
  assert.equal(context.obCurrent, "engine");
  assert.deepEqual(calls, [["download-local-model", "qwen-small", false, true]]);
  context.obLocalStatuses["qwen-small"] = { state: "partial" };
  context.obMaybeAutoDownload();
  assert.equal(calls.length, 1, "it starts by itself at most once per run");
});

test("choosing a cloud engine stops a download setup started, and leaves one the user started", async () => {
  for (const automatic of [true, false]) {
    const { context, calls } = setupHarness({ step: "engine", status: "downloading" });
    if (automatic) context.obAutoDownloadModel = "qwen-small";
    await context.obChooseCloud("openrouter");
    assert.equal(calls.some(([name]) => name === "cancel-local-model-download"), automatic);
  }
});

test("skipping before dictation can work postpones the guide once, and the second skip completes it", async () => {
  const { context, calls, overlay, progress } = setupHarness({ step: "practice", status: "downloading" });
  await context.finishOnboarding();
  assert.equal(overlay.hidden, true);
  assert.equal(context.obPaused, true, "Home offers to continue");
  assert.equal(progress().deferred, true);
  assert.deepEqual(calls, []);
  overlay.hidden = false;
  await context.finishOnboarding();
  assert.deepEqual(calls, [["set-onboarding-completed"]]);
  assert.equal(context.obPaused, false);

  const done = setupHarness({ step: "practice", status: "ready", settings: { engineReady: true } });
  await done.context.finishOnboarding();
  assert.deepEqual(done.calls, [["set-onboarding-completed"]], "a working setup completes at once");
});

test("the next launch reopens an unfinished guide, unless a postponed one is already dictating", async () => {
  const first = setupHarness();
  first.context.openUnfinishedOnboarding();
  assert.deepEqual(first.calls, [["show", "welcome"]]);

  const interrupted = setupHarness({ progress: { step: "microphone" }, status: "partial" });
  interrupted.context.openUnfinishedOnboarding();
  assert.deepEqual(interrupted.calls, [["show", "microphone"]]);

  const stopped = setupHarness({ progress: { step: "practice", declined: true }, status: "partial" });
  stopped.context.openUnfinishedOnboarding();
  assert.deepEqual(stopped.calls, [["show", "engine"]]);

  const working = setupHarness({ progress: { step: "practice", deferred: true }, settings: { engineReady: true }, activities: [{ text: "hi" }] });
  working.overlay.hidden = true;
  working.context.openUnfinishedOnboarding();
  await settle();
  assert.deepEqual(working.calls, [["set-onboarding-completed"]]);
});
