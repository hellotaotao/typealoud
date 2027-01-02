# Dictation reliability acceptance

Current priority and scope: [Product pathway](PRODUCT_PATHWAY.md).

## Evidence rules

- Record the commit/build, OS, hardware, microphone, engine/runtime, target app, test ID and result for every manual run.
- Use non-sensitive scripted speech containing distinct opening, middle and ending markers. Compare audio, transcript and actual target text separately. Model recognition mistakes are not automatically capture/queue defects.
- A successful API call, equal sample counts or a History entry does not prove complete recognition or target delivery.
- Mark each case PASS, FAIL, BLOCKED or NOT RUN. No inferred passes from another platform. Failure records include recovery behavior and whether the next dictation worked.
- Keep consented audio/text fixtures local and out of Git. Share only reviewed diagnostic summaries by default.

## Repeatable cases

| ID | Exercise | Acceptance |
| --- | --- | --- |
| R01 | Cold start, press and immediately speak a short marked sentence; repeat warm | Opening and ending audible in captured audio; compare recognition and actual insertion |
| R02 | Three rapid dictations while earlier decoding is pending | Each valid result handled once and in the intended order; no stale UI/state affecting the next run |
| R03 | Qwen speech beyond the current 55 s target and 75 s hard chunk boundary, with distinct tail markers; release mid-decode | All captured samples accounted for; tail markers compared against audio, History and target; no silent partial insertion on detected coverage error |
| R04 | Cancel during startup, recording and decoding separately | Cancel affects the intended active/latest task; earlier valid work is preserved; next dictation works |
| R05 | Idle for an hour, then dictate; sleep/wake and repeat | Usable first recording, no stuck capture/worker; correct final result |
| R06 | Change microphone; disconnect selected microphone during capture | Clear outcome; captured content recoverable where available; next valid device works |
| R07 | Repeat in daily browser editor, native editor and IDE; switch focus while decoding | Without a focus change, final text lands exactly once in the intended field. Current behavior targets the focused field at insertion time, not the recording-start field. Set that expectation before the focus-switch test; if a different product contract is desired, mark that subcase BLOCKED pending a decision. Confirm actual target text, not merely posted events |
| R07-Win | Leave the caret between two words in a Windows editor (e.g. ChatGPT or Notepad). Dictate twice without clicking back into the field | The recording overlay appears and hides each time; the original field retains focus and both results arrive at the caret |
| R08 | Induce an engine failure in an isolated test environment | Bounded failure; explicit incomplete state, retained recoverable content, working retry, no duplicate History result |
| R09 | Test recovery save failure using automated injection; retry after restoring storage | No false saved acknowledgement or silent discard; stable recovery identity |
| R10 | Fresh settings, model not ready, denied permissions, then resolve | User can identify and resolve each blocker without developer instructions |
| R10-Mic | On the onboarding microphone page, try Next before checking, then run a failed check and retry with a usable microphone. In a separate run, use the small skip link | Next stays disabled until the check opens a stream successfully, even if permission was already granted. Success enables Next without automatically moving pages; the skip link advances without marking the check as passed |
| R10-Practice | Choose a shortcut in onboarding and continue to practice. Type or paste a word, switch to another app and dictate there, then return and dictate into the practice field | Typing, pasting, and dictating elsewhere do not unlock Finish. A real transcript in the practice field unlocks Finish. With blockers or without a successful practice, the separate skip link remains usable |
| R10-Practice-Win | With the caret in the actual Windows practice field, hold the configured Ctrl+Win or Right Ctrl shortcut while speaking, then release. Dictate a second sentence in the same field without clicking it again, then try the shortcut in a separate editor | One recording starts and stops per hold, the overlay leaves the caret in place, and the text lands in the expected field. The first practice insertion unlocks Finish; the second remains possible and leaves Finish enabled. Recording feedback does not create a scrollbar at the default window size |
| R10-Shortcut-Settings | Pick a different keycap combination in Settings, revisit the page, and dictate into a separate editor | The choice is saved without a test or automatic rollback. The old shortcut no longer starts a recording; the new shortcut inserts text in the editor |
| R11 | Local dictation with no cloud credentials | Local remains usable; no silent cloud fallback |

Run relevant cases on both engines and supported target hardware; Qwen chunk accounting is not a Nemotron requirement. Do not disrupt the maintainer's active recording or permissions to automate these cases. Fault injection belongs in tests or a separate test instance.

## Website install check on the Ubuntu VM

Walks a new Linux user's path from typealoud.app to a first dictation. Run it after a release. Nothing
else covers the website, the in-app model download and Wayland together: `linux-package-smoke.yml`
tests the packages on X11 with a model it supplies.

1. Shut `TypeAloud-Ubuntu` down, keep its current disk with `VBoxManage snapshot ... take`, then
   restore `clean-ubuntu`. Snapshot only while it is off: on 2027-01-03 VirtualBox crashed during a live one.
2. Turn the real microphone off (`VBoxManage controlvm TypeAloud-Ubuntu audioin off`). Recording from
   VirtualBox's emulated sound card locks up the guest's kernel, even with plain `arecord`.
3. Drive the guest with `scripts/vm-input.py`. In Firefox, open typealoud.app and check that the main
   button downloads the x64 deb (Firefox reports x64 even on this ARM64 guest) and that its menu offers
   the other deb and rpm packages. Then follow the menu's last link to `/download#linux`, download every
   Linux package there and compare SHA-256 with the release's asset digests.
4. Run the AppImage with the page's own commands. In setup, untick usage statistics, pick Qwen, allow
   the shortcut and typing.
5. Create a virtual microphone, and check that a recording of it is not silent before blaming the app:
   ```bash
   pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=vmic media.class=Audio/Source/Virtual object.linger=true audio.position=[MONO] }'
   pw-metadata 0 default.configured.audio.source '{ "name": "vmic" }'   # wpctl set-default refuses it
   pw-play -P '{ node.autoconnect=false node.name=spk }' speech.wav &
   sleep 0.3; for p in $(pw-link -o | grep ^spk:); do pw-link $p vmic:input_MONO; done
   ```
6. Dictate English in the practice field and Chinese in the text editor, holding Ctrl+Shift+Space.
   Then install the deb through App Center, which asks for the guest's password.
   Turn the screen lock off first (`gsettings set org.gnome.desktop.session idle-delay 0`): locking
   cancels the password dialog and App Center then shows "Installing" forever.

Firefox on ARM64 Linux reports `Linux x86_64`, so the website cannot tell those computers apart.

## Report template

```text
Date / tester:
Commit / installed build:
OS / hardware / microphone:
Engine / runtime / target application:
Test ID / steps:
Result: PASS | FAIL | BLOCKED | NOT RUN
Captured audio evidence:
Recognized text evidence:
Actual target delivery evidence:
Recovery / next dictation:
Diagnostic report reference (local):
Remaining uncertainty:
```

## Automated baseline

From the repository root, run `npm test`. For runtime Rust changes also run `cargo test --manifest-path src-tauri/Cargo.toml`. Relevant existing suites include `src/views/input-prompt.test.mjs`, `scripts/retry-recovery.test.mjs`, and `scripts/native-capture-contract.test.mjs`.

The Windows desktop smoke test `practice_webview_receives_global_hotkey` sends synthetic Ctrl+Win scan codes to the real practice WebView2. By default it records a generated tone with `MediaRecorder`, converts it to WAV, and sends one non-silent clip to a local IPC fixture. For an offline run with the real Qwen 0.6B model already installed, set `TYPEALOUD_NATIVE_PRACTICE_WAV` to a short generated WAV containing “The practice window is ready.” That mode uses the real local capture worklet and Qwen decoder. Both modes check release, stream cleanup, native insertion, and that Finish unlocks without losing focus. Neither opens a microphone or writes History. Run it only on a disposable interactive runner or through `scripts/windows-practice-acceptance.rs`, which creates a temporary input desktop only when the regular console has been idle for two minutes and restores the original desktop afterward.

These do not replace the manual cases above. No manual case is marked passed by creating this checklist.

## Offline diagnostic report

Run from the repository root:

```sh
node scripts/dictation-report.mjs --help
node scripts/dictation-report.mjs "$HOME/Library/Logs/com.tao.typealoud/TypeAloud.log" > /private/tmp/typealoud-dictation-report.json
```

For Windows/Linux, pass the actual local log-file path. The macOS command above is only a path example, not a cross-platform location guarantee.

The tool reads at most 16 MiB and 50,000 recognized events, performs no network requests, and emits only allowlisted lifecycle/chunk enums, numeric counters and booleans. It omits raw lines, free-form errors, transcript text, device names and file paths. Review the resulting JSON before sharing; operational counters are still usage metadata.

For the Windows dev-build practice exercise, `windowsStartupEvents` lists the hotkey route and the startup, microphone-open, and audio-context-resume observations, if logged. These entries are deliberately not assigned to a recording session. An absent entry is not proof of a failed step, and a successful startup does not prove that the text reached the field.

`evidenceGaps` names observations or missing evidence, not a confirmed defect count. Duplicate capture starts can happen inside one recording. Session IDs reset on app/window runs, so combined logs may be ambiguous; the tool does not invent run boundaries. Empty model output is not automatically classified as a failure.

No gaps means only that the recognized records passed these checks. Logs may be rotated, truncated or from an older build. The report does not establish audio quality, word completeness, or actual delivery into the target application. It is an offline maintainer tool, not a new in-app export button or telemetry service.
