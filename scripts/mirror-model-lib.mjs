// The default local model's two files, as local_asr.rs pins them, and where
// TypeAloud's download mirror keeps its copies (the last-resort source after
// Hugging Face and ModelScope). scripts/mirror-model.test.mjs keeps this list
// equal to the Rust constants.

import { MIRROR_BASE } from "./mirror-release-lib.mjs";

export const MODEL_DIR = "models/qwen3-asr-0.6b-q8_0";

const HF = "https://huggingface.co/ggml-org/Qwen3-ASR-0.6B-GGUF/resolve/b98bf4381df3b400b929dcaff0dc83b6dafe221b";

export const MODEL_FILES = [
  {
    name: "Qwen3-ASR-0.6B-Q8_0.gguf",
    source: `${HF}/Qwen3-ASR-0.6B-Q8_0.gguf`,
    size: 804_749_536,
    sha256: "05c9e10cecb37f6fc0cac0e786195dba82f12c15021f0b8a09473dbf3b6f090d",
  },
  {
    name: "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf",
    source: `${HF}/mmproj-Qwen3-ASR-0.6B-Q8_0.gguf`,
    size: 214_392_544,
    sha256: "3b5e371a03e7d14bc1b5a66f38ff3c5eec3a99b3f96deb72b3814da9adafb16d",
  },
];

export function modelPath(name) {
  return `${MODEL_DIR}/${name}`;
}

export function mirrorUrl(name) {
  return `${MIRROR_BASE}/${modelPath(name)}`;
}

// Apache-2.0 section 4: a redistributed copy carries the license and says
// where it came from.
export const NOTICE = `These files are unmodified copies of the GGUF conversion of Qwen3-ASR-0.6B
published by ggml-org at https://huggingface.co/ggml-org/Qwen3-ASR-0.6B-GGUF
(revision b98bf4381df3b400b929dcaff0dc83b6dafe221b), of the original model
Qwen/Qwen3-ASR-0.6B (https://huggingface.co/Qwen/Qwen3-ASR-0.6B) by the Qwen team,
Alibaba Cloud. They are distributed under the Apache License 2.0, in LICENSE
next to this file. TypeAloud keeps them here only as a download mirror.
`;
