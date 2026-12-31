# Third-party notices

TypeAloud itself is licensed under GPL-3.0 (see `LICENSE`). The components
below keep their own licenses.

## Shipped inside the app

| Component | Version | License | Files |
|---|---|---|---|
| [ONNX Runtime Web](https://github.com/microsoft/onnxruntime) | 1.27.0 | MIT | `src/views/vendor/vad/ort.wasm.min.js`, `ort-wasm-simd-threaded.mjs`, `ort-wasm-simd-threaded.wasm` |
| [@ricky0123/vad-web](https://github.com/ricky0123/vad) | 0.0.30 | ISC | `src/views/vendor/vad/bundle.min.js` |
| [Silero VAD](https://github.com/snakers4/silero-vad) legacy model, as packaged by vad-web | — | MIT | `src/views/vendor/vad/silero_vad_legacy.onnx` |
| Webster's Second International word list (`web2`), lowercase entries, as distributed with FreeBSD and macOS in `/usr/share/dict` | 1934 | Public domain (copyright lapsed) | `src-tauri/src/data/english-words.txt` |
| [Material Icons](https://github.com/google/material-design-icons) font | — | Apache-2.0 | `src/views/fonts/MaterialIcons-Regular.woff2` |
| [sysinfo](https://github.com/GuillaumeGomez/sysinfo) | 0.33.1 | MIT | Native hardware detection; `system` feature only, pinned in `src-tauri/Cargo.lock` |
| [Symphonia](https://github.com/pdeljanov/Symphonia) | 0.5.5 | MPL-2.0 | Decodes audio and video files on the Files page; unmodified, pinned in `src-tauri/Cargo.lock`, source on crates.io |
| [rubato](https://github.com/HEnquist/rubato) | 0.16.2 | MIT | Resamples decoded files to 16 kHz |
| [ferrous-opencc](https://github.com/apoint123/ferrous-opencc), with dictionaries from [OpenCC](https://github.com/BYVoid/OpenCC) | 0.4.0 | Apache-2.0 | Simplified and Traditional Chinese tables, built into the executable |
| [tauri-plugin-dialog](https://github.com/tauri-apps/plugins-workspace) / [rfd](https://github.com/PolyMeilex/rfd) | 2.8.4 / 0.17.2 | MIT OR Apache-2.0 / MIT | Native open and save dialogs for the Files page |
| [arboard](https://github.com/1Password/arboard) | 3.6.1 | MIT OR Apache-2.0 | Windows-only, explicit Unicode clipboard copy; default/image features disabled |
| [clipboard-win](https://github.com/DoumanAsh/clipboard-win) / [error-code](https://github.com/DoumanAsh/error-code) | 5.4.1 / 3.4.0 | BSL-1.0 | Windows clipboard backend and error handling used by arboard |
| Microsoft Visual C++ Runtime (Windows only) | 14.52 or later, from the build machine's Visual Studio | [Microsoft Visual Studio license terms, distributable code](https://learn.microsoft.com/en-us/visualstudio/releases/2022/redistribution) | `vc-runtime/msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`; unmodified, used by the llama.cpp engine |
| [llama.cpp](https://github.com/ggml-org/llama.cpp/releases/tag/b12651) CPU release archive for the app's platform (with Metal on macOS) | b12651 | MIT | Upstream's unmodified archive, embedded in the executable and unpacked into the app data folder with `vendor/llama.cpp/LICENSE`. The Windows archives also carry LLVM's `libomp.dll` (Apache-2.0 with LLVM exceptions) and its license |

`src/views/vendor/vad/PROVENANCE.md` records how the VAD files were obtained and how to update them.

The executable is built from the Rust crates pinned in `src-tauri/Cargo.lock`. Nearly all of them
are MIT and/or Apache-2.0. As of 1.15.1 the exceptions are the ICU4X crates (`icu_*`, `zerovec`
and related; Unicode-3.0), `rustls-webpki` and `untrusted` (ISC), `subtle`, `alloc-stdlib` and
`alloc-no-stdlib` (BSD-3-Clause), `zlib-rs` (Zlib), and
`cssparser`, `cssparser-macros`, `selectors`, `dtoa-short` and `option-ext` (MPL-2.0). MPL-2.0
applies file by file; TypeAloud uses those crates unmodified, and their source is on crates.io.
The Windows clipboard dependencies `clipboard-win` and `error-code` use the Boost Software
License 1.0 (BSL-1.0). To
list every crate with its license:

```bash
cargo metadata --format-version 1 --manifest-path src-tauri/Cargo.toml \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{for(const p of JSON.parse(s).packages)console.log(p.license,p.name,p.version)})' \
  | sort
```

## Downloaded on demand

Nothing in this section is in the installer. TypeAloud downloads it from the upstream publisher when
the user sets up the engine that needs it.

### Qwen3-ASR (default local engine)

- On x64 Windows, choosing GPU downloads upstream's Vulkan archive of the same **llama.cpp** release
  the app carries, under the MIT License.
- **Qwen3-ASR 0.6B and 1.7B**, as the [0.6B GGUF conversion](https://huggingface.co/ggml-org/Qwen3-ASR-0.6B-GGUF/tree/b98bf4381df3b400b929dcaff0dc83b6dafe221b)
  and [1.7B GGUF conversion](https://huggingface.co/ggml-org/Qwen3-ASR-1.7B-GGUF/tree/3b2c29585c2180452ccb14d3b6b58127f352400d). The original models,
  [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) and
  [Qwen/Qwen3-ASR-1.7B](https://huggingface.co/Qwen/Qwen3-ASR-1.7B), are Apache-2.0.
  TypeAloud's download mirror (`typealoud.app/download/models/qwen3-asr-0.6b-q8_0/`) keeps
  unmodified, byte-identical copies of the two 0.6B files as a last-resort source, next to a copy of
  the Apache License 2.0 and this notice.

### Nemotron

TypeAloud does not ship the Nemotron runtime. When the user enables the engine it
downloads NVIDIA's own **NeMo-Speech.cpp v0.1.0** release archive (macOS arm64
Metal, or Windows x86_64 CPU, also used on ARM64 Windows), from GitHub or a byte-identical copy on
ModelScope or TypeAloud's mirror, and verifies it against a pinned sha256. Those
archives carry the licenses of everything inside them under
`share/licenses/nemo-speech/`.

- **NeMo-Speech.cpp** v0.1.0 (commit `4f9676226f667d14608487df744f375db87127f8`)
  is distributed under Apache License 2.0.
  See <https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v0.1.0>.
- **SentencePiece**, **ggml**, **llama.cpp**, **cpp-httplib**, **miniaudio**,
  and (on Windows) **abseil**, **protobuf**, and **utf8-range** are linked into
  that release. Their licenses ship inside the archive.
- The Windows archive also carries Microsoft's redistributable MSVC and OpenMP
  runtimes (`msvcp140*.dll`, `vcruntime140*.dll`, `concrt140.dll`,
  `vcomp140.dll`), as redistributed by NVIDIA in that release.
- **Nemotron 3.5 ASR Streaming 0.6B** is downloaded on demand from NVIDIA's
  pinned Hugging Face revision, or a byte-identical copy on ModelScope or
  TypeAloud's mirror, and is licensed under OpenMDW-1.1. See
  <https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b>.

TypeAloud previously built its own macOS runtime from the same commit. That is
gone: the pinned commit *is* upstream's v0.1.0 tag, and upstream's archives are
already self-contained and relocatable, so the private build only re-derived
packaging work that upstream had done — the same conclusion recorded in
`vendor/llama.cpp/README.md` for the other local engine.
