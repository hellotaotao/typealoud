#!/usr/bin/env python3
"""End-to-end check of a built Linux package on an X11 desktop without a screen.

Starts the installed app and, for an English and a Chinese speech clip, holds the
record shortcut, plays the clip into a virtual microphone and expects the words
both in History and in the focused window. Runs as root in the throwaway container of
.github/workflows/linux-package-smoke.yml; it writes app data under $HOME.

  linux-package-smoke.py engine                               start the engine the app carries
  linux-package-smoke.py assets <dir>                         download the model
  linux-package-smoke.py run <assets> <clips> <out> <cmd>…    start <cmd> and dictate
"""
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
MODEL_ID = "qwen3-asr-0.6b-q8_0"
MODELS = ["models/Qwen3-ASR-0.6B-Q8_0.gguf", "models/mmproj-Qwen3-ASR-0.6B-Q8_0.gguf"]
# The end of each clip: a dictation cut short or a dropped chunk fails here too.
# English is typed key by key, Chinese is pasted, so both ways in are covered.
CLIPS = {
    "english.wav": "ask what you can do for your country",
    "chinese.wav": "广州市房地产中介协会分析",
}


def pinned_models():
    """The files the app itself downloads, read from its source so the pins cannot drift."""
    source = (ROOT / "src-tauri/src/local_asr.rs").read_text()
    assets = {}
    for name in MODELS:
        entry = re.search(
            r'rel_path: "%s",\s*urls: &\[\s*"([^"]+)".*?sha256: "([0-9a-f]{64})"' % re.escape(name),
            source, re.S)
        if not entry:
            sys.exit(f"{name} has no entry in local_asr.rs")
        assets[name] = entry.groups()
    return assets


def sha256(path):
    with open(path, "rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def start_engine():
    """Run before the test tools are installed: they pull in libraries, such as
    libgomp1, that a package forgot to ask for."""
    source = (ROOT / "src-tauri/engine_archive.rs").read_text()
    build = re.search(r'LLAMA_BUILD: &str = "([^"]+)"', source)[1]
    suffix, digest = re.search(
        r'\("linux", "%s", "([^"]+)", "([0-9a-f]{64})"\)' % platform.machine(), source).groups()
    url = f"https://github.com/ggml-org/llama.cpp/releases/download/{build}/llama-{build}-bin-{suffix}"
    with tempfile.TemporaryDirectory() as folder:
        archive = pathlib.Path(folder) / "engine.tar.gz"
        with urllib.request.urlopen(url, timeout=60) as reply, open(archive, "wb") as file:
            shutil.copyfileobj(reply, file, 1 << 20)
        if sha256(archive) != digest:
            sys.exit(f"SHA-256 mismatch for {url}")
        with tarfile.open(archive) as tar:
            tar.extractall(folder, filter="data")
        engine = next(pathlib.Path(folder).rglob("llama-mtmd-cli"))
        if subprocess.run([engine, "--version"]).returncode:
            sys.exit("the engine does not start with the libraries installed so far")
    print("ok: the engine starts")


def fetch_assets(folder):
    for name, (url, digest) in pinned_models().items():
        path = folder / name
        if path.exists() and sha256(path) == digest:
            print(f"cached {name}")
            continue
        print(f"downloading {url}", flush=True)
        path.parent.mkdir(parents=True, exist_ok=True)
        with urllib.request.urlopen(url, timeout=60) as reply, open(path, "wb") as file:
            shutil.copyfileobj(reply, file, 1 << 20)
        if sha256(path) != digest:
            path.unlink()
            sys.exit(f"SHA-256 mismatch for {name}")


def lay_out(assets, data):
    """The model, as the app's own downloader leaves it, plus a finished setup.

    The engine is left out: the app has to unpack the one it carries."""
    base = data / "local-asr"
    (base / "models").mkdir(parents=True)
    for name in MODELS:
        (base / name).symlink_to((assets / name).resolve())
    (data / "config.json").write_text(json.dumps({
        "shortcut": "Ctrl+Shift",
        "provider": "local",
        "model": MODEL_ID,
        "onboardingCompleted": True,
        "usageStats": False,
    }))


def output(*command):
    return subprocess.run(command, capture_output=True, text=True).stdout.strip()


def wait_for(what, check, seconds, app=None):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if app and app.poll() is not None:
            sys.exit(f"the app exited with code {app.returncode} while waiting for {what}")
        value = check()
        if value:
            print(f"ok: {what}", flush=True)
            return value
        time.sleep(0.5)
    sys.exit(f"timed out after {seconds} s waiting for {what}")


def words(text):
    return " ".join(re.findall(r"[a-z']+|[\u4e00-\u9fff]", text.lower()))


def run(assets, clips, out, command):
    out.mkdir(parents=True, exist_ok=True)
    data = pathlib.Path.home() / ".local/share/com.tao.typealoud"
    if data.exists():
        sys.exit(f"{data} exists; this test needs a fresh machine")
    data.mkdir(parents=True)
    lay_out(assets, data)

    # A null sink's monitor is the microphone; ALSA's default device reaches it
    # through PulseAudio, as on a desktop.
    (pathlib.Path.home() / ".asoundrc").write_text(
        "pcm.!default { type pulse }\nctl.!default { type pulse }\n")
    subprocess.run(["pulseaudio", "--start", "--exit-idle-time=-1"], check=True)
    subprocess.run(["pactl", "load-module", "module-null-sink", "sink_name=mic"], check=True)
    subprocess.run(["pactl", "set-default-source", "mic.monitor"], check=True)
    window_manager = subprocess.Popen(["openbox"])

    typed = out / "typed.txt"
    typed.touch()

    def typed_text():
        return typed.read_text(errors="replace")  # may be read halfway through a character

    app_log = open(out / "app-output.txt", "w")
    app = subprocess.Popen(command, stdout=app_log, stderr=subprocess.STDOUT)
    editor = None
    try:
        wait_for("the main window",
                 lambda: output("xdotool", "search", "--onlyvisible", "--name", "^TypeAloud$"), 60, app)
        # Pages load after their windows exist; the shortcut needs the prompt's script.
        time.sleep(10)
        subprocess.run(["import", "-window", "root", str(out / "main-window.png")])

        # Unbuffered terminal input, so every typed character lands in the file.
        # xterm has no Ctrl+Shift+V of its own; other terminals paste with it.
        editor = subprocess.Popen(
            ["xterm", "-u8", "-T", "smoke-editor",
             "-xrm", "*VT100.translations: #override Ctrl Shift <Key>V: insert-selection(CLIPBOARD)",
             "-e", "sh", "-c", f"stty -icanon -echo; cat > '{typed}'"])
        window = wait_for("the editor window",
                          lambda: output("xdotool", "search", "--onlyvisible", "--name", "^smoke-editor$"), 20)
        subprocess.run(["xdotool", "windowactivate", "--sync", window.split()[0]], check=True)

        def history():
            try:
                return json.loads((data / "transcription-history.json").read_text())["activities"]
            except (FileNotFoundError, ValueError):
                return []

        for name, expected in CLIPS.items():
            known = {entry["id"] for entry in history()}
            before = typed_text()
            subprocess.run(["xdotool", "keydown", "ctrl", "keydown", "shift"], check=True)
            try:
                time.sleep(3)
                subprocess.run(["import", "-window", "root", str(out / f"{pathlib.Path(name).stem}.png")])
                subprocess.run(["paplay", "--device=mic", str(clips / name)], check=True)
                time.sleep(1)
            finally:
                subprocess.run(["xdotool", "keyup", "shift", "keyup", "ctrl"], check=True)

            entry = wait_for(f"a History entry for {name}",
                             lambda: [e for e in history() if e["id"] not in known], 240, app)[0]
            print(f"History: {json.dumps(entry, ensure_ascii=False)}")
            if not entry.get("success") or words(expected) not in words(entry.get("text") or ""):
                sys.exit(f"the transcript of {name} should contain: {expected}")
            wait_for("the whole text in the focused window",
                     lambda: typed_text()[len(before):].strip() == entry["text"].strip(), 30, app)
            time.sleep(3)  # the app gives the clipboard back after a paste
        print("PASS")
    finally:
        subprocess.run(["import", "-window", "root", str(out / "end.png")])
        if typed.exists():
            print(f"typed: {typed_text()!r}")
        for name in ["logs", "transcription-history.json"]:
            source = data / name
            if source.is_dir():
                shutil.copytree(source, out / name, dirs_exist_ok=True)
            elif source.exists():
                shutil.copy(source, out)
        for process in [editor, app, window_manager]:
            if process:
                process.terminate()


if __name__ == "__main__":
    if sys.argv[1:] == ["engine"]:
        start_engine()
    elif len(sys.argv) == 3 and sys.argv[1] == "assets":
        fetch_assets(pathlib.Path(sys.argv[2]))
    elif len(sys.argv) > 5 and sys.argv[1] == "run":
        run(pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3]), pathlib.Path(sys.argv[4]), sys.argv[5:])
    else:
        sys.exit(__doc__)
