import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
const source = readFileSync(new URL('../src/views/settings.js', import.meta.url), 'utf8');
for (const [mic, accessibility, expected] of [
  [true, {granted:true}, 'checked'],
  [false, {granted:true}, 'needsAttention'],
  [true, {status:'not_required'}, 'checked'],
  [null, {granted:true}, 'checkFailed'],
  [true, null, 'checkFailed'],
]) {
  test(`permission recheck reports ${expected} for ${JSON.stringify([mic,accessibility])}`, async () => {
    const match = source.match(/async function recheckPermissions\(\) \{[\s\S]*?\n\}/);
    assert.ok(match, 'explicit recheck handler exists');
    const button = {disabled:false, textContent:''};
    const feedback = {textContent:'', setAttribute(){}};
    let finish;
    let calls = 0;
    const pending = new Promise(resolve => {finish = resolve;});
    const context = vm.createContext({
      document:{getElementById:id=>id === 'recheckPermissions' ? button : feedback},
      translate:key=>key,
      currentSettings:{os:"macos"},
      checkMicrophonePermissionStatus:()=>{calls++; return pending.then(()=>mic);},
      checkAccessibilityStatus:()=>pending.then(()=>accessibility),
    });
    vm.runInContext(match[0],context);
    const result = vm.runInContext('recheckPermissions()',context);
    assert.equal(button.disabled,true);
    assert.equal(button.textContent,'settings.permission.checking');
    await vm.runInContext('recheckPermissions()',context);
    assert.equal(calls,1);
    finish();
    await result;
    assert.equal(button.disabled,false);
    assert.equal(feedback.textContent,`settings.permissions.${expected}`);
  });
}

test('returning to the app refreshes the microphone row without a placeholder', async () => {
  const focus = source.match(/window\.addEventListener\("focus", \(\) => \{([\s\S]*?)\n  \}\);/);
  assert.ok(focus, 'focus handler exists');
  const check = source.match(/async function checkMicrophonePermissionStatus\([\s\S]*?\n\}/);
  assert.ok(check, 'microphone check exists');
  const texts = [];
  const row = {className:'', get textContent() {return texts.at(-1);}, set textContent(value) {texts.push(value);}};
  const context = vm.createContext({
    console,
    document:{getElementById:id=>id === 'permissionStatus' ? row : null},
    translate:key=>key,
    currentSettings:{os:'macos'},
    ipc:{invoke:async()=>({status:'granted'})},
    microphoneRefreshVersion:0,
    permissionState:{microphone:false},
    renderPermissionSummary(){},
    refreshAccessibilityQuietly(){},
    scheduleAccessibilityRecheck(){},
  });
  vm.runInContext(check[0],context);
  vm.runInContext(focus[1],context);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(texts,['settings.permission.granted']);
  assert.equal(context.permissionState.microphone,true);
});

test('the saved microphone state is restored before Tauri opens the windows', () => {
  const lib = readFileSync(new URL('../src-tauri/src/lib.rs', import.meta.url), 'utf8');
  const restored = lib.indexOf('CaptureMicrophoneState::from_last_capture');
  assert.ok(restored > 0 && restored < lib.indexOf('tauri::Builder::default()'));
});
