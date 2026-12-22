#!/opt/homebrew/bin/python3.13
"""Transcribe audio files with faster-whisper, offline only.

Meant to be run by an interpreter that has `faster_whisper` installed (on this
machine /opt/homebrew/bin/python3.13). Models load with local_files_only=True,
so this never downloads anything.

  stt_faster_whisper.py [--model small] FILE...     print each transcript
  stt_faster_whisper.py --serve [--model small]     read paths on stdin, answer JSON lines
  stt_faster_whisper.py --bench [--model ..] FILE...  JSON timings: load, then each file

Timings go to stderr (or JSON with --bench / --serve)."""

import argparse
import json
import sys
import time


def load(model: str, compute_type: str, device: str = "auto"):
    t0 = time.monotonic()
    from faster_whisper import WhisperModel
    m = None
    if device in ("auto", "mps"):
        try:
            # Apple's graphics chip, where the installed ctranslate2 has it (4.9 does, 4.7 does not): `small`
            # took 316 ms there against 856 ms on the same laptop's CPU, with the same words.
            m = WhisperModel(model, device="mps", compute_type="float16", local_files_only=True)
            transcribe(m, None, "en")
        except Exception as e:
            sys.stderr.write("no graphics chip for speech: %s\n" % str(e)[:120])
            m = None
    if m is None:
        m = WhisperModel(model, device="cpu", compute_type=compute_type, local_files_only=True)
    return m, (time.monotonic() - t0) * 1000


def transcribe(m, path, language: str):
    t0 = time.monotonic()
    if path is None:        # half a second of quiet: makes a fresh model ready, and shows that it runs
        import numpy
        path = numpy.zeros(8000, dtype="float32")
    segs, info = m.transcribe(path, language=language or None, beam_size=1, vad_filter=False,
                              condition_on_previous_text=False, without_timestamps=True)
    text = " ".join(s.text.strip() for s in segs).strip()
    return text, (time.monotonic() - t0) * 1000


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("files", nargs="*")
    ap.add_argument("--model", default="small")
    ap.add_argument("--compute-type", default="int8")
    ap.add_argument("--device", default="auto", choices=("auto", "mps", "cpu"))
    ap.add_argument("--language", default="en")
    ap.add_argument("--serve", action="store_true")
    ap.add_argument("--bench", action="store_true")
    a = ap.parse_args(argv)
    t_proc = time.monotonic()
    m, load_ms = load(a.model, a.compute_type, a.device)
    if a.serve:
        sys.stderr.write("load_ms=%.0f\n" % load_ms)
        for line in sys.stdin:
            path = line.strip()
            if not path:
                continue
            try:
                text, ms = transcribe(m, path, a.language)
                out = {"text": text, "ms": round(ms, 1)}
            except Exception as e:  # keep serving
                out = {"error": str(e)}
            sys.stdout.write(json.dumps(out) + "\n")
            sys.stdout.flush()
        return 0
    results = []
    for i, f in enumerate(a.files):
        text, ms = transcribe(m, f, a.language)
        results.append({"file": f, "text": text, "ms": round(ms, 1), "n": i})
        if not a.bench:
            print(text)
    if a.bench:
        print(json.dumps({"model": a.model, "load_ms": round(load_ms, 1),
                          "process_to_loaded_ms": round((time.monotonic() - t_proc) * 1000 -
                                                        sum(r["ms"] for r in results), 1),
                          "results": results}))
    else:
        sys.stderr.write("load_ms=%.0f %s\n" % (load_ms, " ".join("%.0f" % r["ms"] for r in results)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
