#!/usr/bin/env python3
"""Render every spoken line of the suite to audio files with `say` and `ffmpeg`.

  python3 bench/make_audio.py [--voice NAME] [--force]

For each task: <id>.aiff (normal rate, for playing aloud) and <id>.wav (16 kHz
mono PCM, for deskd `listen.inject` and speech-in tests). Follow-ups and review
replies get <id>.<kind>.aiff / .wav. Writes audio/manifest.json with text,
duration and paths. `say -o` writes a file and plays nothing.
"""
import argparse
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
AUDIO = HERE / "audio"


def lines():
    for name in ("real", "invariants"):
        for t in json.loads((HERE / "tasks" / f"{name}.json").read_text())["tasks"]:
            yield t["id"], "instruction", t["instruction"]
            for i, fu in enumerate(t.get("followups", [])):
                yield f"{t['id']}.{fu['kind']}{i or ''}", fu["kind"], fu["text"]
            if t.get("review", {}).get("reply"):
                yield f"{t['id']}.reply", "reply", t["review"]["reply"]


def duration(path):
    r = subprocess.run(["/usr/bin/afinfo", str(path)], capture_output=True, text=True)
    for line in r.stdout.splitlines():
        if "estimated duration" in line:
            return round(float(line.split(":")[1].split()[0]), 3)
    return None


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--voice")
    ap.add_argument("--force", action="store_true")
    a = ap.parse_args(argv)
    AUDIO.mkdir(exist_ok=True)
    ffmpeg = next((p for p in ("/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg") if Path(p).exists()), "ffmpeg")
    manifest = {}
    for key, kind, text in lines():
        aiff, wav = AUDIO / f"{key}.aiff", AUDIO / f"{key}.wav"
        if a.force or not aiff.exists():
            subprocess.run(["/usr/bin/say", "-o", str(aiff)] + (["-v", a.voice] if a.voice else []) + [text], check=True)
        if a.force or not wav.exists():
            subprocess.run([ffmpeg, "-y", "-loglevel", "error", "-i", str(aiff), "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", str(wav)], check=True)
        manifest[key] = {"kind": kind, "text": text, "aiff": aiff.name, "wav": wav.name, "seconds": duration(aiff)}
    (AUDIO / "manifest.json").write_text(json.dumps(manifest, indent=1, ensure_ascii=False))
    print(f"{len(manifest)} lines rendered into {AUDIO}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
