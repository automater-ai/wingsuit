# SPDX-License-Identifier: MPL-2.0
"""A stand-in for `automater-voice --serve` in Mini's tests.

Same line protocol: one JSON request per line on stdin, one JSON reply per
line on stdout echoing the request id. Standard library only; run it with
`python3 -I`.

Switches in a request:
  {"action": "sleep", "ms": 300, "tag": "a"}  answers {"slept": 300, "tag": "a"} after 300 ms
  {"action": "crash"}                          exits without answering
  {"action": "crash-once", "marker": PATH}     exits (creating PATH) unless PATH exists
  {"action": "pid"}                            answers {"pid": <this process id>}
  {"action": "tts", "text": "..."}             answers a 24 kHz PCM16 WAV of 100
                                               silent samples a character (the
                                               stripped text); text with "[fail]"
                                               in it is refused
Switches in the environment:
  FAKE_VOICE_CRASH_ON=<action>                 exits on every request with that action
  FAKE_VOICE_TRANSCRIPT=<text>                 the text `transcribe` answers
  FAKE_VOICE_DECODE_MS=<ms>[/<audio ms>],...   the decodeMs (and audioMs, else the real
                                               length) of each `transcribe` in turn,
                                               the last one repeating
  FAKE_VOICE_TTS_MS=<ms>                       how long `tts` takes
  FAKE_VOICE_WARM_MS=<ms>                      how long `warm` takes
  FAKE_VOICE_STOP_TEXT=<text>                  the text `stream-stop` answers
  FAKE_VOICE_ROUTED=<provider>                 the provider an `auto` warm scores fastest
                                               (cpu): 40 ms against cpu's 100
  FAKE_VOICE_ENGINES=<json object>             an `auto` warm's scores instead, e.g.
                                               {"cpu": 141, "directml": 131}
  FAKE_VOICE_REFUSE_PROVIDER=<provider>        refuses warm and transcribe asking for it
  FAKE_VOICE_LOW_MEMORY=<action>[:<n>],...     refuses those actions (only the first
                                               n of each, when given) with the real
                                               worker's insufficient-memory message
  FAKE_VOICE_LOG=<path>                        appends one JSON line per request:
                                               action, seq, samples, modelDir,
                                               provider, voice, and whether another
                                               request was already waiting
"""

import base64
import json
import os
import select
import struct
import sys
import time

WORDS = "hello from the fake voice worker".split()
LOW_MEMORY = ("voice-engine: insufficient-memory: 1060 MiB available; 1535 MiB needed "
              "to load this model. Close other apps and try again.")


def reply(request_id, result=None, error=None):
    if error is None:
        line = {"id": request_id, "ok": True, "result": result}
    else:
        line = {"id": request_id, "ok": False, "error": error}
    sys.stdout.write(json.dumps(line) + "\n")
    sys.stdout.flush()


def pcm16_wav(samples, rate):
    data = b"\0\0" * samples
    header = b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVEfmt "
    header += struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16)
    return header + b"data" + struct.pack("<I", len(data)) + data


def samples_in(request):
    try:
        return len(base64.b64decode(request.get("pcm16", ""))) // 2
    except ValueError:
        return 0


def lines():
    """Lines from fd 0, plus whether more input was already waiting."""
    buffer = b""
    while True:
        while b"\n" not in buffer:
            chunk = os.read(0, 65536)
            if not chunk:
                return
            buffer += chunk
        line, buffer = buffer.split(b"\n", 1)
        waiting = bool(buffer)
        if not waiting and os.name == "posix":
            waiting = bool(select.select([0], [], [], 0)[0])
        yield line.decode("utf-8"), waiting


def low_memory_budget():
    """Action -> how many more requests to refuse (None: every one)."""
    budget = {}
    for entry in filter(None, os.environ.get("FAKE_VOICE_LOW_MEMORY", "").split(",")):
        action, _, count = entry.partition(":")
        budget[action] = int(count) if count else None
    return budget


def main():
    crash_on = os.environ.get("FAKE_VOICE_CRASH_ON", "")
    low_memory = low_memory_budget()
    transcript = os.environ.get("FAKE_VOICE_TRANSCRIPT", "hello from the fake voice worker")
    log = os.environ.get("FAKE_VOICE_LOG")
    decodes = [entry.split("/") for entry in filter(None, os.environ.get("FAKE_VOICE_DECODE_MS", "").split(","))]
    transcribes = 0
    session = None
    chunks = 0
    for line, waiting in lines():
        try:
            request = json.loads(line)
        except ValueError as error:
            reply(None, error=f"Invalid JSON: {error}")
            continue
        request_id = request.get("id")
        action = request.get("action", "")
        if log:
            entry = {
                "action": action,
                "seq": request.get("seq"),
                "samples": samples_in(request),
                "modelDir": request.get("modelDir"),
                "provider": request.get("provider"),
                "voice": request.get("voice"),
                "waiting": waiting,
            }
            try:
                with open(log, "a", encoding="utf-8") as handle:
                    handle.write(json.dumps(entry) + "\n")
            except OSError:
                pass  # The test is over and its scratch dir is gone.
        if action == "crash" or (crash_on and action == crash_on):
            sys.exit(3)
        if action in low_memory and low_memory[action] != 0:
            if low_memory[action] is not None:
                low_memory[action] -= 1
            reply(request_id, error=LOW_MEMORY)
            continue
        refused_provider = os.environ.get("FAKE_VOICE_REFUSE_PROVIDER")
        if action in ("warm", "transcribe") and refused_provider and request.get("provider") == refused_provider:
            reply(request_id, error=f"Could not start the {refused_provider} provider")
            continue
        if action == "crash-once":
            marker = request["marker"]
            if not os.path.exists(marker):
                open(marker, "w", encoding="utf-8").close()
                sys.exit(3)
            reply(request_id, {"restarted": True})
        elif action == "sleep":
            time.sleep(request.get("ms", 0) / 1000)
            reply(request_id, {"slept": request.get("ms", 0), "tag": request.get("tag")})
        elif action == "pid":
            reply(request_id, {"pid": os.getpid()})
        elif action == "runtime-check":
            checked = "checked" if request.get("modelDir") else "not-checked"
            model = request.get("modelId", "parakeet-tdt-0.6b-v3")
            reply(request_id, {"ok": True, "provider": "automater-voice", "model": model, "modelFiles": checked})
        elif action == "warm":
            time.sleep(int(os.environ.get("FAKE_VOICE_WARM_MS", "0")) / 1000)
            provider = request.get("provider", "cpu")
            if provider == "auto":
                routed = os.environ.get("FAKE_VOICE_ROUTED", "cpu")
                engines = json.loads(os.environ.get("FAKE_VOICE_ENGINES", "null")) or {"cpu": 100, routed: 40}
                # The real worker routes to the lowest score, whatever the margin.
                routed = min(engines, key=engines.get)
                reply(request_id, {"warmed": True, "provider": "automater-voice", "ortProvider": "auto",
                                   "routedProvider": routed, "engines": engines, "warmMs": 1})
            else:
                reply(request_id, {"warmed": True, "provider": "automater-voice", "ortProvider": provider, "warmMs": 1})
        elif action == "transcribe":
            rate = request.get("sampleRate", 16000) or 16000
            decode_ms, audio_ms = 1, samples_in(request) * 1000 // rate
            if decodes:
                chosen = decodes[min(transcribes, len(decodes) - 1)]
                decode_ms = int(chosen[0])
                audio_ms = int(chosen[1]) if len(chosen) > 1 else audio_ms
            transcribes += 1
            provider = request.get("provider", "cpu")
            reply(request_id, {
                "text": transcript,
                "provider": "automater-voice",
                "model": request.get("modelId", "parakeet-tdt-0.6b-v3"),
                "decodeMs": decode_ms,
                "audioMs": audio_ms,
                "ortProvider": "cpu" if provider == "auto" else provider,
            })
        elif action == "tts":
            text = (request.get("text") or "").strip()
            time.sleep(int(os.environ.get("FAKE_VOICE_TTS_MS", "0")) / 1000)
            if not request.get("modelDir") or not text:
                reply(request_id, error="Missing --model-dir for --tts.")
            elif "[fail]" in text:
                reply(request_id, error="Kokoro generation failed")
            else:
                wav = pcm16_wav(100 * len(text), 24000)
                reply(request_id, {
                    "ok": True,
                    "provider": "sherpa-onnx-kokoro",
                    "voice": request.get("voice"),
                    "sid": 3,
                    "sampleRate": 24000,
                    "samples": 100 * len(text),
                    "wavBase64": base64.b64encode(wav).decode("ascii"),
                })
        elif action == "stream-start":
            session = f"fake-{os.getpid()}-{time.monotonic_ns()}"
            chunks = 0
            reply(request_id, {"supported": True, "sessionId": session})
        elif action == "stream-audio":
            if request.get("sessionId") != session:
                result = {"stale": True}
            else:
                chunks += 1
                result = {"text": " ".join(WORDS[:chunks]), "endpoint": False}
            if "seq" in request:
                result["seq"] = request["seq"]
            reply(request_id, result)
        elif action == "stream-stop":
            if request.get("sessionId") != session:
                reply(request_id, {"stale": True})
            else:
                session = None
                text = os.environ.get("FAKE_VOICE_STOP_TEXT", " ".join(WORDS[:chunks]))
                reply(request_id, {"text": text})
        else:
            reply(request_id, error=f"Unsupported action: {action}")


if __name__ == "__main__":
    main()
