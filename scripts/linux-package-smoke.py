#!/usr/bin/env python3
"""End-to-end check of a built Linux package on an X11 desktop without a screen.

Starts the installed app, holds the record shortcut, plays a speech clip into a
virtual microphone and expects the words both in History and in the focused
window. Runs as root in the throwaway container of
.github/workflows/linux-package-smoke.yml; it writes app data under $HOME.

  linux-package-smoke.py assets <dir>                          download the engine and model
  linux-package-smoke.py run <assets> <clip.wav> <out> <cmd>…  start <cmd> and dictate
"""
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
MODEL_ID = "qwen3-asr-0.6b-q8_0"
RUNTIMES = {"x86_64": "llama-linux-x64.tar.gz", "aarch64": "llama-linux-arm64.tar.gz"}
MODELS = ["models/Qwen3-ASR-0.6B-Q8_0.gguf", "models/mmproj-Qwen3-ASR-0.6B-Q8_0.gguf"]
# The end of the clip: a dictation cut short or a dropped chunk fails here too.
EXPECTED = "ask what you can do for your country"


def pinned_assets():
    """The files the app itself downloads, read from its source so the pins cannot drift."""
    source = (ROOT / "src-tauri/src/local_asr.rs").read_text()
    build = re.search(r'LLAMA_BUILD: &str = "([^"]+)"', source).group(1)
    assets = {}
    for name in [RUNTIMES[os.uname().machine], *MODELS]:
        entry = re.search(
            r'rel_path: "%s",\s*urls: &\[\s*"([^"]+)".*?sha256: "([0-9a-f]{64})"' % re.escape(name),
            source, re.S)
        if not entry:
            sys.exit(f"{name} has no entry in local_asr.rs")
        assets[name] = entry.groups()
    return build, assets


def sha256(path):
    with open(path, "rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def fetch_assets(folder):
    for name, (url, digest) in pinned_assets()[1].items():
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
    """What the app's own downloader leaves behind, plus a finished setup."""
    build, pins = pinned_assets()
    base = data / "local-asr"
    (base / "models").mkdir(parents=True)
    for name in MODELS:
        (base / name).symlink_to((assets / name).resolve())
    bin_dir = base / "bin" / build
    bin_dir.mkdir(parents=True)
    runtime = RUNTIMES[os.uname().machine]
    with tarfile.open(assets / runtime) as archive:
        for member in archive:
            out = bin_dir / pathlib.PurePath(member.name).name
            if member.issym():
                out.symlink_to(pathlib.PurePath(member.linkname).name)
            elif member.isfile():
                with open(out, "wb") as file:
                    shutil.copyfileobj(archive.extractfile(member), file)
                out.chmod(0o755)
    (bin_dir / ".typealoud-runtime-sha256").write_text(pins[runtime][1])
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
    return " ".join(re.findall(r"[a-z']+", text.lower()))


def run(assets, clip, out, command):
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
        editor = subprocess.Popen(
            ["xterm", "-T", "smoke-editor", "-e", "sh", "-c", f"stty -icanon -echo; cat > '{typed}'"])
        window = wait_for("the editor window",
                          lambda: output("xdotool", "search", "--onlyvisible", "--name", "^smoke-editor$"), 20)
        subprocess.run(["xdotool", "windowactivate", "--sync", window.split()[0]], check=True)

        subprocess.run(["xdotool", "keydown", "ctrl", "keydown", "shift"], check=True)
        try:
            time.sleep(3)
            subprocess.run(["import", "-window", "root", str(out / "recording.png")])
            subprocess.run(["paplay", "--device=mic", str(clip)], check=True)
            time.sleep(1)
        finally:
            subprocess.run(["xdotool", "keyup", "shift", "keyup", "ctrl"], check=True)

        def history():
            try:
                return json.loads((data / "transcription-history.json").read_text())["activities"]
            except (FileNotFoundError, ValueError):
                return []

        entry = wait_for("a History entry", history, 240, app)[0]
        print(f"History: {json.dumps(entry, ensure_ascii=False)}")
        if not entry.get("success") or EXPECTED not in words(entry.get("text") or ""):
            sys.exit(f"the transcript should contain: {EXPECTED}")
        wait_for("the whole text in the focused window",
                 lambda: typed.exists() and typed.read_text().strip() == entry["text"].strip(), 30, app)
        print("PASS")
    finally:
        subprocess.run(["import", "-window", "root", str(out / "end.png")])
        if typed.exists():
            print(f"typed: {typed.read_text()!r}")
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
    if len(sys.argv) == 3 and sys.argv[1] == "assets":
        fetch_assets(pathlib.Path(sys.argv[2]))
    elif len(sys.argv) > 5 and sys.argv[1] == "run":
        run(pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3]), pathlib.Path(sys.argv[4]), sys.argv[5:])
    else:
        sys.exit(__doc__)
