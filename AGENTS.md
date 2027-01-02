# AGENTS.md

Guidance for coding agents working in this repository. Codex reads this file directly; Claude Code
reads it through `CLAUDE.md`, which only imports it. Keep shared rules here so both tools follow
the same instructions.

> **Note:** TypeAloud is a **Tauri 2 + Rust** desktop app (migrated from Electron, which has been fully removed). Don't reintroduce Electron dependencies.

This file holds the rules and invariants to respect when changing code. The reasons, measurements
and history behind them live in the documents below; read the relevant one before re-deriving or
overturning a rule.

## Where things are documented

| Topic | Document |
|---|---|
| Product direction, current priorities, what not to build | `docs/PRODUCT_PATHWAY.md` |
| Real-device acceptance cases, offline log report | `docs/RELIABILITY_ACCEPTANCE.md` |
| Releasing, signing, notarization, updater e2e, distribution, Microsoft Store | `RELEASING.md` |
| Local engines: Qwen/Nemotron, llama.cpp worker, chunking, GPU | `docs/local-asr.md` |
| Audio capture per platform, WebKit findings, no NS/AGC | `docs/audio-capture.md` |
| Failure, retry and recovery rules | `docs/dictation-recovery.md` |
| Cloud models, punctuation research | `docs/cloud-transcription.md` |
| Third-party components and their licenses | `THIRD_PARTY_NOTICES.md` |
| Network connections, anonymous usage statistics (public) | `PRIVACY.md` |
| Upstream llama.cpp worker-reuse bug | `vendor/llama.cpp/README.md` |
| Past feature designs (each starts with a status line) | `docs/superpowers/specs/` |
| Parked ideas (local file, gitignored — never commit) | `TODO.md` |
| Promotion, launch plans, post drafts, trial recruiting (local folder, untracked — never commit; the repo holds only the product) | `promo/` |

## Development Commands

```bash
npm install            # Install JS tooling (only @tauri-apps/cli)
npm run dev            # Run the app in dev mode (tauri dev)
npm start              # Alias for tauri dev
npm test               # All src/views/*.test.mjs and scripts/*.test.mjs (CI uses the same entry)
cargo test --manifest-path src-tauri/Cargo.toml   # Rust unit tests

npm run build          # Build for the current host (on macOS also archives the dmg to dist/)
npm run build:mac      # Build for macOS (aarch64-apple-darwin) → archives dmg to dist/
npm run build:mac:install  # Same as build:mac, then install the app into /Applications
npm run build:win      # Build for Windows (x86_64-pc-windows-msvc)
npm run build:linux    # Build for Linux (x86_64-unknown-linux-gnu)
```

Building requires a **Rust toolchain** (`rustup`) in addition to Node + `@tauri-apps/cli`.
`npm run version:tauri:patch` bumps the patch version, or pass an explicit version —
`node scripts/bump-tauri-version.js 1.2.0` — across `package.json`, `src-tauri/tauri.conf.json`,
`src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`. Run it **manually** when cutting a release;
builds never auto-bump.

`build`, `build:mac` and `build:mac:install` set `CI=true` (tauri's Finder-prettifying AppleScript
fails in non-interactive shells) and run `scripts/collect-artifacts.js`, which **always copies the
built `.dmg` into `dist/`**, the kept archive of every version's installer, so don't skip it.
`build:mac:install` also mounts that dmg, copies `TypeAloud.app` over the one in `/Applications` and
relaunches it.

**Dev vs official build identity:** `src-tauri/build.rs` embeds a channel at compile time. CI's
release workflow sets `TYPEALOUD_OFFICIAL_BUILD=1` → channel `official` → the UI shows `v1.6.1`. Any
local build (dev mode or packaged) defaults to `dev` (fail-safe) and shows `v1.6.1 · dev.42` in the
main-window sidebar and the settings updates panel, with git hash/dirty/build time in the tooltip.
The counter lives in `.dev-build-number` (repo root, gitignored) and is bumped by
`scripts/bump-dev-build.js` before every packaged `build*` script; `tauri dev` doesn't bump it. The
semver is never suffixed, so updater version comparison is unaffected. Wire: `get_build_info` →
`BuildInfo` (camelCase).

**Local code signing:** `build:mac` and `build:mac:install` source an untracked `scripts/sign.env`
(copy from `scripts/sign.env.example`) exporting `APPLE_SIGNING_IDENTITY`. A stable identity keeps
macOS's Accessibility/Microphone grants across rebuilds. Ad-hoc signing (the default without the
file) changes the cdhash every build, which silently drops the Accessibility grant and with it the
global hotkey. Local builds are not notarized.

## Releasing

Push a `vX.Y.Z` tag, or press **Actions → Release → Run workflow** on `main`, which tags the
version already on main (and refuses one whose tag exists). `.github/workflows/release.yml` builds macOS (universal; signed and notarized
when the Apple secrets are set, otherwise it warns and builds unsigned), Windows and Linux (x86-64 and ARM64), emits
minisign-signed updater artifacts plus `latest.json` into a draft, and **publishes it automatically
once every leg has uploaded** (the `publish` job, which first checks that `latest.json` covers every
platform). Publishing is the auto-update rollout:
installed clients poll `releases/latest/download/latest.json`, so a draft keeps them from seeing a
`latest.json` that lacks their platform. A failed leg leaves the draft unpublished until its jobs are
re-run. The workflow builds the version in the tagged commit, so bump and commit first:

```bash
npm run version:tauri:patch
git commit -am "chore(release): bump version to X.Y.Z"
git tag vX.Y.Z && git push origin main --tags
```

Secrets, AI release notes, verification, rollback and the localhost updater e2e harness are in
`RELEASING.md`.

## Architecture Overview

TypeAloud is a Tauri 2 voice-input app: a **Rust backend** (`src-tauri/src/`) hosting a **web
frontend** (`src/views/`). It runs in the system tray with a global hold-to-record hotkey,
transcribes locally by default (Qwen3-ASR through llama.cpp, or Nemotron) or through an optional
cloud provider (OpenRouter/OpenAI), and inserts the text into the focused app.

### Rust backend (`src-tauri/src/`)

- `main.rs` — thin entry, calls `typealoud_lib::run()`.
- `lib.rs` — builds the app: manages `AppState`; on `setup` creates the tray, reads config, checks
  Accessibility and starts the hotkey listener; hides `main` on close instead of quitting;
  **injects each window's entry script** (`main.js` / `input-prompt.js` / `ax-cloud.js`, guarded by
  a marker attribute so it doesn't run twice) on page load; registers all `#[tauri::command]`
  handlers; configures logging.
- `commands.rs` — all Tauri commands: settings, window control, `transcribe_audio` (routes to local
  or cloud), `cancel_transcription`, `type_text`, permissions, history, dictionary and recovery.
  - `type_text` delegates to `platform::insert_text`. **There is no clipboard fallback, by
    design,** and macOS and Windows never touch the clipboard when inserting. On Linux, text that is not plain ASCII is
    pasted through the clipboard, which is restored right after, and there is still no fallback that
    leaves text on the clipboard. A failed insert points the user to History, where every
    transcription is already saved, and the prompt offers a manual Copy (`copy_to_clipboard`).
  - **Recovery invariants** (reasons and the complete rules: `docs/dictation-recovery.md`):
    - A failed transcription writes **one** History row carrying both reason and clip
      (`record_failed_transcription`, `pending: true`), in release builds too. Three cases belong to
      the frontend instead, and the backend must not write them: chunked dictation, a local
      `capture_incomplete` session, and a hang or timeout in a local-origin session
      (`frontend_owns_hang_recovery`).
    - Automatic retries of one recording share a `failure-id`; a later success converts that row in
      place. Never create a second row or clip for the same recording.
    - `retranscribe_pending` uses the engine configured **now**, not the one that failed. Updates
      read the row under the History lock and only touch rows that are still pending.
    - Only a confirmed `NotFound` clears a row's audio fields; any other read error keeps retry
      available. Filesystem paths stay in logs, never in History or toasts.
    - `RETRY_*` codes (`retry_error.rs`) are persisted in users' History: keep old translations when
      retiring a code, and migrate stored rows before renaming or reusing one.
- `local_asr.rs` — local Qwen3-ASR (0.6B default, 1.7B optional) through upstream llama.cpp
  `b12651`'s `llama-mtmd-cli`: assets and downloader, resident worker, stdout parser. **Invariants**
  (reasons and measurements: `docs/local-asr.md`):
  - Always pass an explicit `-c` sized by `ctx_size_for_wav` (otherwise ~7 GiB of KV cache) and
    `-p "a"` (an empty prompt hangs). Input is 16 kHz mono PCM16 WAV only.
  - A worker's lease is one hotkey hold (`session_id`); never hand it to another dictation.
    `repeats_previous` must keep rejecting a verbatim repeat (upstream reuse bug).
  - Chunks stay ≤ 75 s so every chunk maps to ctx 2048 and one worker serves the whole session.
  - Drain stdout and stderr concurrently. Partial text is visible progress, not streaming ASR.
  - Trust an extracted runtime only when its `.typealoud-runtime-sha256` stamp matches.
  - Every engine process is created by `local_asr_command`. On Windows it first copies the bundled
    Visual C++ runtime files missing from the engine's folder, since upstream's archives lack them; don't
    start the CLI any other way. An engine that cannot start (`engine_start.rs`) is reported as model
    state `broken`, blocker `local-engine-broken` and `RETRY_LOCAL_ENGINE`, never as ready.
  - The app carries the CPU engine: `src-tauri/engine_archive.rs` pins it and embeds the archive at build
    time, `local_asr/bundled_engine.rs` unpacks it once a Qwen model of either size is on disk. It is
    never downloaded by the app, and download sizes and progress don't count it. Models are never
    bundled. The GPU pack in `local_asr.rs` must be the same llama.cpp release.
  - Every download goes through `download_asset`, whose `ordered_download_sources` picks the order by
    time zone. Models: ModelScope then Hugging Face in mainland China, the reverse elsewhere, then
    Cloudflare R2 (`models.typealoud.app`). Nemotron's runtime and the GPU pack: GitHub before R2, but
    after it in mainland China; ModelScope also has the runtime. `typealoud.app/download` is always
    last and redirects to R2 under the same object key.
    Only a final R2 or Vercel source gets up to two more tries
    after a transient failure (network, stall, 5xx, damaged file), never after a 4xx.
    When a download keeps failing, Settings and onboarding offer "Install from files"
    (`install_model_files`), which accepts Qwen files only if their size and SHA-256 match.
  - Qwen gets neither the language setting nor the dictionary prompt (term matching and replacement
    rules still
    apply to its final text).
  - The ARM64 Windows engine lives in `bin/<LLAMA_BUILD>-arm64/`. The folder without the suffix can hold
    the x64 engine of the x64 app the Store replaced; it stays usable until the ARM64 one is
    installed, and must never receive ARM64 DLLs.
  - GPU (Windows x64) is a separate Vulkan pack and `auto` resolves to CPU. A failing GPU worker
    disables GPU for the process and the same recording retries on CPU. With several GPUs a
    process is pinned to one, through both `--device` and `MTMD_BACKEND_DEVICE` (the audio encoder
    ignores `--device`): the one picked in Settings, else the recommended one, which is the first
    device Windows ranks for high performance (DXGI), or by name when DXGI names none.
- `nemotron_asr.rs` — Nemotron 3.5 streaming engine (NVIDIA `nemo-speech` sidecar), available only
  on macOS arm64 and Windows (`supported()`; on ARM the x64 sidecar runs emulated). Its batch and live requests carry the saved
  `language` (empty means `auto`). Settings enables the language picker for Nemotron and cloud
  engines, and disables it only for Qwen. The dictionary prompt doesn't reach Nemotron.
- `native_capture.rs` — native capture through cpal (CoreAudio on macOS, ALSA on Linux) that
  streams 16 kHz PCM16 to the frontend over a binary Channel; see `docs/audio-capture.md`.
- `updater.rs` — auto-update: background check of `latest.json` at startup and every 24 h by
  the wall clock (time asleep counts), retried 15 min, 1 h and 4 h after failures in a row (skipped
  in debug builds; GitHub first, the `typealoud.app/download` mirror first in mainland China
  time zones, see `RELEASING.md` "Distribution"). `check_and_download` reads one manifest at a time
  itself, because the plugin never leaves the first manifest that answers: a failed check, download
  or signature moves on to the other source, with a 15 s connect and a 30 s no-data timeout. Results
  go out as the `app_update` statistics event (all-clear checks are not sent). Silent download (persisted under `updates/` in
  app data so a quit-and-relaunch installs on the next launch, up to two startup attempts), a
  single `update-status` event channel
  (idle | checking | downloading | ready | upToDate | error | storeManaged); in-session install +
  restart on user action (tray entry / settings button). The Microsoft Store (MSIX) install is the same exe:
  it detects its package identity at run time (`platform::is_store_install`), reports
  `storeManaged` and never self-updates. Updates are minisign-verified against the pubkey in
  `tauri.conf.json`. `createUpdaterArtifacts` lives only in `tauri.release.conf.json` (CI) and
  `tauri.updater-e2e.conf.json` (localhost harness), so local builds never need the key. Design:
  `docs/superpowers/specs/2026-07-13-auto-update-design.md`.
- `hotkey.rs` — global hold-to-record: a CGEventTap on macOS (only when Accessibility is trusted),
  a keyboard-only Win32 hook on Windows, and on Linux `rdev::listen` on X11 or the
  GlobalShortcuts portal on Wayland in `hotkey/linux_listener.rs` (needs one ordinary key such as
  `CTRL+SHIFT+space`; portal key repeats are dropped; no global Escape cancel from other apps). The Windows hook forwards
  key edges without translating keystrokes or attaching to the focused app's input queue (which
  can also be TypeAloud's own WebView2). Parses the modifier-only record shortcut: two or more modifiers
  (`Ctrl+Meta`) or one right-hand Ctrl/Alt/Meta (`RightAlt`); left and right keys are told apart
  (macOS through the device-dependent flag bits). New installs get `RightMeta` on macOS (not `RightAlt`: the Claude
  desktop app takes a double tap of Option for its quick entry), `Ctrl+Meta`
  on Windows and `Ctrl+Shift` on Linux (`settings::new_install_shortcut`); saved configs keep theirs.
  On macOS and Windows an install still on one of the two original shortcuts (`Ctrl+Shift`,
  `Ctrl+Alt`) is shown the picker once in the main window (`settings::shortcut_prompt_due`);
  picking a key or closing it sets `shortcut_prompt_seen`.
  It emits start/stop/cancel events. Only the one-time shortcut prompt opens a tester
  (`set_hotkey_probe`): while the main window has focus, gestures go to the `hotkey-probe`
  event instead of recording. Settings only saves the selection. Onboarding's practice
  field uses real dictation. A trusted modifier keydown in the focused Windows practice field
  can ask the same state machine to verify the physical shortcut in the foreground main window
  and recover a missed start; this is not a general extra listener or a pass for the exercise.
  `STOP_DEBOUNCE` (250 ms) absorbs an accidental
  release; keep it. A press under `CANCEL_THRESHOLD` (500 ms) is a tap: with no second press within
  `DOUBLE_TAP_WINDOW` (350 ms) it emits `tap-recording` (the prompt re-inserts a visible failure
  card's text at the caret, otherwise it cancels); a second press emits `lock-recording` and the
  recording runs hands-free until the next press, Escape or `LOCKED_MAX` (12 min). That press stops
  it when it comes up, not when it goes down, and not at all if another key is pressed meanwhile:
  Right Option+Left Arrow (word jump) must not end a hands-free dictation. A lock the
  frontend ended itself is released through `release_recording_lock`.
  On Windows a low-level hook can miss a key-up (Ctrl+Shift switching input methods, focus moving
  to an elevated window), which left the shortcut "held" so neither letting go nor pressing it
  again stopped the recording (issue #21). While any modifier is believed down, the state thread
  checks the real key state with `GetAsyncKeyState` every 100 ms and releases a key the keyboard
  reports up (`resync_released`, logged as `hotkey missed_key_up`). It only ever releases, never
  presses: a press not yet seen is still on its way. The hook hands a key over before Windows
  updates that key state, so the check waits 300 ms after any key event and needs two checks in a
  row to agree; without that a just-pressed key reads as up and every hold becomes a tap.
- `settings.rs` — JSON config in the app data dir, shortcut normalization, auto-launch, model
  defaults and API keys. Keys change only through `set_api_key` (Settings' key editors, which
  check the key with the provider first) and `save_onboarding_api_key`; `save_settings` keeps the
  stored keys, so a form saved before its keys loaded cannot wipe them.
- `history.rs` — the History store (`{ "activities": [...] }`, 200-entry `HISTORY_CAP`, atomic
  writes), including pending audio.
- `retry_error.rs` — typed registry of the persisted `RETRY_*` codes.
- `download_diag.rs` — classifies model and runtime download failures where they happen (asset,
  stage, error kind, HTTP status or OS error code, source) for the local log and the anonymous
  `model_download` event. The event carries only these fixed labels and numbers, never error text,
  URLs or paths. A 403 adds `denied` (signature_expired / signature_mismatch / access_denied /
  unknown), read from at most 4 KB of the error body, which is then dropped. Local error text keeps
  only the host of a failing URL, never its path or signed query. Each attempt records exactly one result, and a mirror that succeeds after a failed
  source is still `ok`. The same event carries `source_attempts` (every source tried per file, the
  cache included: who answered after redirects as origin/cdn/other/unknown, Range asked and honoured,
  outcome), `duration_ms` and `trigger` (`automatic` when setup started
  it, `user_retry` only when an earlier attempt is provable, otherwise `unknown`). A mirror switch inside one attempt is never a new attempt.
- `http.rs` — the only place HTTP clients are built (`client_builder`, `client`; a test fails on
  any other `reqwest::Client::builder()`/`new()`). reqwest 0.13, the one version in the app and the
  updater's too, verifies certificates through the operating system, so an antivirus or company
  proxy that re-signs HTTPS with a root only the system knows doesn't break downloads, cloud
  transcription or polish. It is built without a bundled crypto provider (aws-lc-rs needs a C
  toolchain), and a client built before one is installed panics, which is why this module installs
  rustls's ring provider first.
- `file_transcription.rs` — the Files page, **hidden in packaged builds for now** (`PAGE_ENABLED`
  is on only under `tauri dev`: otherwise no sidebar entry and window drops are ignored) until its
  interface is polished and tested. Turning it on also means
  restoring its line in `PRIVACY.md` (file audio goes to the cloud engine in ≤ 40 s segments). It
  decodes a dropped or picked audio/video file
  (Symphonia, resampled to 16 kHz mono with rubato), cuts it into segments and sends each one to the
  engine in use when the file was added (`FileEngine` in `commands.rs`). **Invariants:**
  - Segments end at every pause of 1 s or more and never run past 40 s. Qwen keeps one language per
    decode: Chinese, a 2 s pause, then English came back with the English dropped or translated
    (measured 2026-11-10), so don't merge across long pauses to save decodes.
  - Each segment is one decode and takes the single local inference slot on its own, so a dictation
    waits for one segment at most. File jobs lease workers from `FILE_SESSION_BASE` up, never
    sharing an id with a recording session.
  - Results live in `file-transcripts.json` (100 entries), not History. Only the file name is stored,
    never its path, and the audio is not kept. Each segment gets `prepare_final_transcription`, since
    segments are the output units (paragraphs, subtitle cues).
- `recording_archive.rs` — development-only copy of every clip sent to `transcribe_audio`, kept 7
  days in `debug-dictations/` for offline chunking and decoding tests. It needs the hand-set
  config.json key `"debugSaveAudio": true` and is ignored in official builds.
- `usage.rs` — anonymous usage statistics: per-day counts in `usage-stats.json`, sent to PostHog
  (EU) as one `daily_usage` row per finished day (sent once the app runs on a later day), one
  `app_active` event on each day the app runs (sent that day, so active days don't depend on a later
  launch), a few one-off onboarding events, and `app_update` from `updater.rs`. One loop does every upload,
  a minute after launch and then hourly; the setup results in `SEND_NOW_EVENTS` wake it early. Never
  upload from anywhere else. `PRIVACY.md`
  is the public promise, so a change to what is recorded or sent must update it in the same commit.
  Only counts, fixed labels and the time zone name, never text, audio, paths, device names or keys.
  Sends only from
  official builds with `TYPEALOUD_POSTHOG_KEY` compiled in, and only after the onboarding privacy page
  was passed or onboarding completed. Turning `usage_stats` off deletes the file, ID included.
  Setup funnel (queries in `docs/setup-funnel.md`): `setup_baseline` once per install and version
  on its first launch, judged from a snapshot taken before setup writes anything. `fresh` needs no
  settings, History, usage file or model files on disk; settings without the `last-run-version`
  record count as an update from an unknown version; anything else is `unknown`. A version that
  already ran (statistics turned on late, a restart) gets no baseline, never an invented one.
  `model_download_started` pairs with the terminal `model_download`; `first_success` is once per
  install and version, since `first_dictation` stays the very first try whatever its result.
- `scrub.rs` — strips known ASR boilerplate and prompt leaks and always corrects a short built-in
  list of misheard names ("cloud code" → "Claude Code"). `finalize_transcription` then removes
  hesitation fillers (`filler.rs`, when `remove_filler_words` is enabled) and merges space-separated
  single letters (when `merge_spelled_letters` is enabled); both default on. Run it only on
  complete results before History/insertion, never on individual chunks or live partials.
- `polish.rs` — optional AI polish (`polish_enabled`, off by default; onboarding asks once): each
  finished transcript is sent as text to OpenAI's `gpt-6-luna` (default, reasoning off) or —
  for own-key users who choose it — `gpt-6.1-terra` (`reasoning_effort: "low"`, `polish_model`),
  with three intensity tiers (`polish_style`: `light` / `standard` default / `deep`), by default through
  TypeAloud's free relay (below; no key, a random `polish_install_id` for its daily allowance). The
  user can pick their own key instead: `polish_mode` "openai" goes straight to OpenAI, "openrouter"
  goes through OpenRouter pinned to OpenAI (`provider.only`) (`polish::route`). A chosen key that is
  missing means no polish; it never falls back to the relay or to the other key. **The relay is
  offered only in `tauri dev` builds until it is live** (`settings::POLISH_RELAY_ENABLED`, like the
  Files page): packaged builds hide the "TypeAloud (free)" choice and the onboarding polish page,
  and a config on the relay polishes on the saved own key, OpenAI first
  (`effective_polish_mode`). Turning it on means restoring the relay rows in `PRIVACY.md`. It runs after `prepare_final_transcription` and before History. The dictionary's terms go
  with the text, so the model can fix sound-alikes `terms.rs` leaves alone on purpose ("Cloud App"
  for "Claude App"), and the dictionary's rules and terms run again on the answer. "TypeAloud" always
  rides along (`polish::ALWAYS_TERMS`); the built-in term list does not: sent whole, its 150 names
  made the model miss terms it caught from a short list (History replays, 2026-12-04). **Invariants:** polish never fails a dictation (skip, error,
  timeout or a rejected answer all keep the unpolished text, silently); `accept` enforces per-style
  thresholds (`light`: 12%/40%, `standard`: 25%/40%, `deep`: 55%/25% novelty/retention, 20% growth
  cap) while exempting up to two substitutions of each newly introduced dictionary term, and rejects
  refusals; History keeps the replaced text as `original`; logs carry counts and labels, never text.
  The global multilingual prompt (`data/polish-prompt.txt` + `polish-prompt-{light,standard,deep}.txt`)
  handles all non-Chinese languages, while Chinese/CJK-English (`looks_chinese`) uses the dedicated
  `data/polish-prompt-zh.txt` + `polish-prompt-zh-{light,standard,deep}.txt`; keep the website
  relay's `relay/prompt.js` synced when shipping relay changes.
- `polish_stats.rs` — local per-day tally of polish (sent, changed, skipped, failed, timed out) and
  of each answer's cost (OpenRouter's `usage.cost`, the amount charged; for OpenAI direct, token
  counts at list price; nothing for the relay), in
  `polish-stats.json` (90 days, numbers only, never sent anywhere). `get_polish_stats` feeds the
  last-7-days line in Settings and the Home polish card.
- `dictionary.rs` — parses the user dictionary (one stored string, same separators as the
  Dictionary page). Plain entries and the wanted side of `heard => wanted` rules form the cloud
  prompt; the rules rewrite every engine's final text after `finalize_transcription`. Users never
  type that syntax: the page edits rules in a two-field "Automatic replacements" form.
- `terms.rs` — corrects every engine's final text against known spellings: the built-in list in
  `data/builtin-terms.txt` plus the dictionary's plain entries and rule targets (the user's win). It
  runs last, after the replacement rules. A heard form is rewritten when it equals a term apart from
  case and spacing, or is one letter off (two for terms of 8+ letters). **Keep it conservative:** a
  miss can be fixed later, a wrong rewrite cannot. Anything that reads as ordinary English stays
  ("Cloud", "cursor", "linked in"), judged by the embedded `data/english-words.txt`; identifiers,
  paths and URLs are skipped. A sound-alike made of real words ("parrot kit") belongs in
  `scrub.rs`'s `correct_known_terms` or a user rule, not here.
- `chinese_script.rs` — writes Chinese transcripts in the user's characters (`chinese_script`:
  `auto` | `simplified` | `taiwan` | `hongkong`), since Qwen always answers in Simplified. `auto`
  follows an explicit Chinese interface language, then the first Chinese entry in the system's
  language list, then the Chinese keyboards when they agree (macOS input sources, read on the main
  thread at launch and on window focus; Windows keyboard layouts), then a TW/HK/MO region;
  Simplified leaves the engine's text alone. It converts characters, **never
  vocabulary** (OpenCC's Taiwan-phrase profile turns 通過 into 透過 and 文件 into 檔案, which changes
  what was said). It runs after `finalize_transcription` and before the dictionary, on a polished
  answer before `polish::accept`, and on each chunk of a long dictation for display only: the final
  text is assembled from the engine's own chunks (`TranscriptionReply`) and converted once. Text that
  is already Traditional or Japanese is skipped; keep that, because converting twice corrupts it
  (干擾 → 幹擾).
- `filler.rs` — removes 嗯/呃 (and a standalone 额) together with their pause punctuation, keeping
  the strongest mark. A filler inside quotation marks (quoted speech is verbatim) or one that is
  listed, named or used as a word stays; when unsure, keep it. 啊/呀/哦 are never removed. Rules and the real transcripts behind them are in its header.
- `ax_cloud.rs` — window lifecycle for the Accessibility drag cloud.
- `glass.rs` — macOS Liquid Glass backdrops: `NSGlassEffectView`s placed below the WKWebView,
  showing wherever the page leaves its background transparent (`html.native-glass`, set by
  `native-glass.js` after `get_native_glass`). `main` gets one view filling the window (sidebar
  vibrancy before macOS 26) under an Overlay title bar; `input-prompt` gets one view per surface
  (box and transcription bubble) that follows the rect and opacity the page reports through
  `set_glass_regions`, so those surfaces animate by fading and resizing, never by transform.
  Set the glass appearance on the views, never on the window: a window appearance also pins the
  webview's `prefers-color-scheme` and breaks the "auto" theme.
- `tray.rs`, `state.rs` — system tray and shared app state.
- `platform/` — the platform abstraction (`mod.rs` contract + `macos.rs` / `fallback.rs` /
  `linux.rs`, plus the
  macOS-only `activation.rs`, `drag_cloud.rs` and `macos_insert_guard.rs`, the pure policy that decides
  whether the focused element can take text; add an app that draws its own text there only after
  testing it on a real machine). It owns text insertion, permission checks,
  clipboard write and autostart. Non-macOS (`fallback.rs`, shared by Windows/Linux): insertion via
  `enigo`, Accessibility requires no separate grant. Windows 11's Notepad (text box class
  `RichEditD2DPT`) reads typed characters late and repeats the latest one, so it gets the text in one
  `EM_REPLACESEL` message instead; add another class there only after seeing the same garbling. Windows delegates
  explicit clipboard copy, microphone Settings and autostart (the Store package's `StartupTask`,
  otherwise the per-user `Run` key) to `windows.rs`, which also checks for the WebView2 runtime
  before any window opens; microphone status is the
  last capture observation (`microphone.rs`); only a success is saved (`microphone_capture_ok`), so
  a restart or update starts `granted` after a working capture and `unknown` otherwise. Linux
  (`linux.rs`, `linux/paste.rs`, `linux/portal.rs`) handles GTK clipboard copy, XDG autostart,
  Wayland portal integration (one shared tokio runtime for `ashpd`, single-use RemoteDesktop
  restore token persisted in `linux-portal.json`), non-ASCII clipboard paste+restore,
  `GDK_BACKEND=x11` on Wayland (so the floating prompt does not steal focus and clipboard access
  works; stripped from `xdg-open` for external browsers), and writing an AppImage desktop file
  named after the app id (`com.tao.typealoud.desktop`) for portal registration; Linux microphone
  status remains a stub (`granted`). Other
  platform-specific code keeps its own `#[cfg]` gates beside the feature: the hotkey event sources
  (`hotkey.rs`), native capture (`native_capture.rs`), runtime archives and GPU (`local_asr.rs`),
  Nemotron runtimes (`nemotron_asr.rs`) and the drag-cloud window (`ax_cloud.rs`). See
  `docs/superpowers/specs/2026-07-01-cross-platform-support-design.md`.

### Frontend (`src/views/`)

- Plain HTML/CSS/JS, no bundler and no JS runtime dependency. Three windows are declared in
  `src-tauri/tauri.conf.json` (served from `frontendDist: ../src/views`): `main` (home, Files,
  History, and the Settings page, which `main.html` loads as `settings.js`), `input-prompt` (the floating
  recording window) and `ax-cloud` (the Accessibility drag cloud).
- `input-prompt.js` — the recording session state machine: capture, Qwen chunking
  (`chunk-decision.mjs`), Nemotron live audio, the VAD gate (`vad-gate.js`), retries, recovery and
  the insertion FIFO.
- `files.js` — the Files page (loaded by `main.html`): lists file transcripts, shows progress,
  copy and TXT/SRT export. Drops arrive as the main window's native `files-dropped` event (the
  webview itself never sees a file drop).
- `ipc-bridge.js` — the IPC abstraction. Exposes `window.__TYPEALOUD_IPC__` with
  `invoke(channel, ...args)` and `on(channel, handler)`, mapping renderer channel names
  (e.g. `transcribe-audio`) to Tauri commands (`transcribe_audio`) and event listeners.
- `i18n.js` — all UI strings (add new copy here), including the `RETRY_*` renderer. Three packs:
  `en`, `zh` and `zh-Hant` (Traditional, in Taiwan's wording, also shown in Hong Kong and Macau).
  New copy goes into all three; `i18n.test.mjs` fails when the Chinese packs differ in keys.
- `linux-input.js` — Linux Wayland portal status, shortcut labels, and permission UI panels (`os === "linux"` only).

### Polish relay (in the website repository)

`POST https://typealoud.app/v1/polish` (`{ text, terms, installId, appVersion }` → `{ text }`)
forwards dictated text to the polish model (OpenAI through Vercel AI Gateway; what OpenAI keeps is
under its API terms, the promise is that the relay keeps nothing) and returns the cleaned text. It is the default polish route
(`polish_mode` "typealoud"). Its code, prompt, limits and eval cases live in the public
`hellotaotao/typealoud-web` repository (`api/polish.js`, `relay/`, `scripts/polish-eval/`), which
is the Vercel project behind typealoud.app. Design and measurements:
`docs/superpowers/specs/2026-10-13-cloud-polish-design.md`. The relay never stores or logs text,
and its prompt and model parameters are fixed on the server; keep both true when changing it.

### Engine selection and onboarding invariants

- Dictation requests use the recording-start `session-provider` (`local`, `openrouter`, or `openai`),
  including chunks and automatic retries. Missing or unknown providers are rejected; never infer
  a cloud destination from the latest settings. Explicit History retranscription still uses the
  current configuration.
- Local engines may be selected before assets are ready. `engineReady` / `engineBlocker` describe
  readiness independently from provider/model intent. Download completion does not switch engines,
  with one exception: a download requested with `switchWhenReady` (Settings' "Download 1.7B" while
  Qwen is in use) switches to that model only if the engine is still the one in use at the request.
- Setup starts the chosen Qwen model's download by itself once the privacy page is passed
  (`onboardingAutoDownload`), and resumes an interrupted one on the next launch. It never does so
  while a cloud provider is selected (weak machines), after the user stopped a download, or once
  setup is complete. Picking a cloud engine stops a download that setup started. Skipping the guide
  before dictation can work postpones it once: the next launch reopens it at the step it was left on,
  and a second skip completes it. The progress lives in the main window's `localStorage`.
- Qwen is one engine with two sizes. Home and Settings show Qwen and OpenRouter; OpenAI and Nemotron
  sit behind "More" unless one is in use. `qwenModel` (config `qwen_model`) remembers the last Qwen size,
  so returning to Qwen restores it. The 1.7B suggestion comes from this machine's measured 0.6B
  decode speed (`local_speed.rs`, `get_local_speed`), never from the chip name.
- OpenRouter (`openrouter`) replaced Groq on 2026-11-23. It offers `qwen/qwen3-asr-1.7b` (default)
  and `microsoft/mai-transcribe-2` (`settings::OPENROUTER_MODELS`), chosen in the comparison in
  `docs/cloud-transcription.md`. Requests are JSON with base64 WAV (MAI rejects m4a and webm, so the
  recording window sends WAV). Dictionary handling is per model, not per provider: MAI gets the
  dictionary's terms as `keyterms` (it ignores `prompt`); Qwen gets none (it ignores `prompt` and
  rejects `keyterms`). MAI always gets `provider.options.azure.profanityFilterMode: "None"`, since
  masking changes what the user said. A newly added model needs its own check of both.
  The legacy `api_key` mirror is never sent to OpenRouter. A saved `groq` config is moved to
  OpenRouter on read with its Groq key dropped (`migrate_removed_providers`). Whisper is no longer
  offered anywhere: OpenAI sends only `gpt-transcribe` (`settings::OPENAI_MODEL`), and a saved
  `whisper-1` or gpt-4o model is moved to it on read.
- New-install defaults come from `settings::fresh_config_for` and cached hardware tiers, only when
  the config file is absent. Weak machines (`CloudDefault`) start on OpenRouter. Do not change `AppConfig::default` or serde defaults to implement this
  policy; existing installations must retain their selected engine.

### IPC contract

Renderer → Rust: `bridge.invoke("type-text", text)` → Tauri `invoke("type_text", { text })`.
Rust → Renderer: `app.emit("shortcut-updated", …)` and similar, received via `bridge.on(...)`.

**When adding a new IPC command, update three places:** the `#[tauri::command]` in `commands.rs`,
its registration in the `generate_handler!` list in `lib.rs`, and the `tauriCommands` map in
`ipc-bridge.js` (plus `tauriArgs` or `tauriRawBody` when it takes arguments).
`scripts/ipc-contract.test.mjs` fails CI when one is missed.

Raw audio bytes travel as an octet-stream request body with headers (`tauriRawBody`), not as JSON
arrays; the input-prompt CSP allows `connect-src 'self' ipc: http://ipc.localhost` for this.

The frontend registers every listener with target `{ kind: "Any" }`, and **an `Any` listener
receives targeted events too**: Tauri's `match_any_or_filter` short-circuits on `EventTarget::Any`
before comparing labels (checked against the locked tauri source: 2.10.3 on 2026-08-31, 2.12.2
on 2026-10-19). So `emit`
and `emit_to` both work here. An earlier version of these instructions claimed `emit_to` was
silently dropped; that was wrong, so don't "fix" a working `emit_to` on its authority. `emit` is
still the natural default for events more than one window may want.

## Platform-Specific Considerations

- **macOS** requires Microphone and Accessibility permissions; entitlements are at
  `build/entitlements.mac.plist` (referenced by `tauri.conf.json`). It is the main platform and gets
  the most real-machine testing.
- **Windows**: global hotkey, capture and insertion (`enigo`) work end to end, checked by hand on one
  old, slow Windows machine (reported 2026-11-02); expect slow local transcription on weak CPUs.
  The Store gets an x64 and an ARM64 package (`msix.yml`); the direct installers cover both from the version after 1.31.0.
- **Linux**: recording uses native capture (ALSA through cpal), because WebKitGTK's
  `MediaRecorder` supports no format. GNOME 48+ Wayland (GlobalShortcuts + RemoteDesktop portals)
  and X11 input, capture and insertion have been verified only on virtual desktops, not on a real
  Linux machine. Manual testing uses VirtualBox on the maintainer's Mac: `TypeAloud-Ubuntu` and
  `TypeAloud-Win11`. Both guests are ARM64; the Ubuntu guest installs the ARM64 packages from CI's
  `typealoud-Linux-ARM64` artifact or a release. The deb and AppImage of both architectures are tested by
  `linux-package-smoke.yml` after every successful CI run on main: it installs them on a clean
  Ubuntu of the same architecture, starts the engine with only the package's dependencies, dictates an
  English and a Chinese recording with Qwen 0.6B on an X11 desktop and checks History and the inserted
  text (`gh workflow run linux-package-smoke.yml` repeats it on the latest packages). Wayland, the
  rpm and the in-app model download are outside it.
- **macOS-only native APIs must be `#[cfg(target_os = "macos")]`-gated**, or the Windows/Linux CI and
  release legs fail to compile. Release builds are universal, so macOS-gated code must also cover
  `x86_64`; `cargo check --target x86_64-apple-darwin` reproduces that leg locally.
- **Audio capture:** every platform opens the microphone per dictation and closes it on release:
  macOS and Linux through a native stream (cpal), Windows through webview `getUserMedia` with
  `echoCancellation`/`noiseSuppression`/`autoGainControl` all pinned `false`. Don't keep a stream open
  between dictations (it keeps the OS microphone indicator lit and holds Bluetooth headsets in call
  mode), don't add noise suppression, AGC or pre-denoising, and don't re-enable echo cancellation. The
  measurements behind this are in `docs/audio-capture.md`.
- Reset macOS permissions when re-testing:
  ```
  tccutil reset Accessibility com.tao.typealoud
  tccutil reset Microphone com.tao.typealoud
  ```

## Coding Style

- Match the surrounding code: 2-space indentation in Rust and JS, semicolons in JS, descriptive
  names. The Rust is formatted by hand and the repo has no `rustfmt.toml`, so `cargo fmt` would
  rewrite whole files; leave it out.
- UI strings go in `src/views/i18n.js`. Window scripts reach the backend only through
  `ipc-bridge.js` (`window.__TYPEALOUD_IPC__`), never through Tauri APIs directly.

## Commits and Pull Requests

Use short imperative messages with conventional prefixes (`feat:`, `fix(settings):`, `docs:`).
Include testing notes, and screenshots for UI changes. Call out macOS Accessibility/Microphone
permission changes and platform-specific behavior explicitly.

## Security and Configuration

- API keys are entered in the app and stored in its JSON config via `settings.rs`. Never commit
  secrets; the signing credentials live in the gitignored `scripts/sign.env`.
- If you change permissions or entitlements, update `build/entitlements.mac.plist` and document new
  OS prompts in `README.md`.
- When you vendor a file, add a downloaded runtime or model, or pull in a crate under an unusual
  license, update `THIRD_PARTY_NOTICES.md`.

## Development Notes

- Hold the record shortcut to record (this dev machine's saved config may still be `Ctrl+Shift`), or
  double-tap it to record hands-free until the next press; Escape cancels. There is no translate mode; the Shift+Alt
  translation was removed on 2026-09-25 as unused.
- Rust unit tests sit beside the code. A few tests that need real model assets are `#[ignore]` and
  run manually.
- Lifecycle logs (the `typealoud_lifecycle` target) never contain transcript text;
  `node scripts/dictation-report.mjs <log>` summarizes them offline.
- When judging capture health, measure the signal level over time, not how quickly a call returns.
