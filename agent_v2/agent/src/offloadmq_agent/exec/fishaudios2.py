"""Run native Fish Audio S2 synthesis through the staged task pipeline."""
from __future__ import annotations

from array import array
import base64
from collections.abc import Callable
import io
import math
import os
from pathlib import Path
import shutil
import struct
import sys
from tempfile import TemporaryDirectory
import time
from typing import Any
import wave

from offloadmq_agent.settings_util import load_agent_settings
from offloadmq_agent.transport_exec import AgentTransport
from offloadmq_agent.wire import TaskId

from . import fishaudios2_runtime as rt
from .llm_runtime import local_path, run_process
from .reporting import (
    TaskCancelled, make_failure_report, make_success_report, report_cancelled,
    report_progress, report_result,
)

SAMPLE_RATE = 44100
MAX_REFERENCE_BYTES = 16 * 1024 * 1024
MAX_WAV_BYTES = 12 * 1024 * 1024


# (field, kind, low, high, default, description). `high=None` means "up to max_tokens".
# Shared by generation_args (validation) and capability details (advertised defaults).
GENERATION_OPTIONS: tuple[tuple[str, str, float, float | None, Any, str], ...] = (
    ("max_tokens", "int", 1, 1024, 1024, "Cap on generated audio tokens"),
    ("min_tokens_before_end", "int", 0, None, 0, "Suppress the stop token until this many audio tokens"),
    ("top_k", "int", 0, 2**31 - 1, 30, "Limit sampling candidates; 0 disables the limit"),
    ("threads", "int", 0, 256, 0, "CPU threads; 0 selects automatically"),
    ("codec_context_frames", "int", 0, 1024, None, "History included in each codec decode"),
    ("stream_decode_stride", "int", 0, 1024, 0, "Codec decode cadence in frames"),
    ("temperature", "float", 0, 10, 0.8, "Sampling temperature; 0 is greedy"),
    ("top_p", "float", 0, 1, 0.8, "Nucleus sampling threshold"),
    ("trim_silence", "bool", 0, 0, False, "Trim trailing silence"),
    ("normalize", "bool", 0, 0, False, "Peak-normalize the WAV"),
    ("dynamic_normalize", "bool", 0, 0, False, "Apply dynamic loudness normalization"),
    ("stream_file", "bool", 0, 0, False, "Decode incrementally into the WAV"),
)


def generation_args(payload: dict[str, Any]) -> list[str]:
    args: list[str] = []
    max_tokens = payload.get("max_tokens")
    if max_tokens is None:
        max_tokens = 1024
    for field, kind, low, high, _default, _desc in GENERATION_OPTIONS:
        value = max_tokens if field == "max_tokens" else payload.get(field)
        if value is None:
            continue
        flag = "--" + field.replace("_", "-")
        if kind == "bool":
            if type(value) is not bool:
                raise ValueError(f"{field} must be a boolean")
            if value:
                args.append(flag)
            continue
        top = max_tokens if high is None else high
        if kind == "int":
            if type(value) is not int or not low <= value <= top:
                raise ValueError(f"{field} must be an integer between {low} and {top}")
        elif type(value) not in (int, float) or not low <= value <= top:
            raise ValueError(f"{field} must be a number between {low} and {top}")
        args.extend((flag, str(value)))
        if field == "codec_context_frames":
            # The pinned Windows CLI evaluates argv[++i] twice inside the max macro.
            # Repeat the number so it is applied and the next flag stays intact.
            args.append(str(value))

    if payload.get("stream_file") and any(
        payload.get(field) for field in ("trim_silence", "normalize", "dynamic_normalize")
    ):
        raise ValueError("stream_file cannot be combined with trimming or normalization")
    return args


def finalized_wav(path: Path) -> bytes:
    """Convert the pinned CLI's float32 WAV to mono PCM16 for browser playback."""
    if path.stat().st_size > MAX_WAV_BYTES:
        raise ValueError("Fish Audio WAV exceeded the inline output size limit")
    raw = path.read_bytes()
    if len(raw) < 12 or raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError("Fish Audio produced an invalid WAV")
    if struct.unpack_from("<I", raw, 4)[0] + 8 != len(raw):
        raise ValueError("Fish Audio produced a truncated WAV")

    fmt = samples = b""
    offset = 12
    while offset + 8 <= len(raw):
        kind, size = struct.unpack_from("<4sI", raw, offset)
        start = offset + 8
        end = start + size
        if end > len(raw):
            raise ValueError("Fish Audio produced a truncated WAV chunk")
        if kind == b"fmt ":
            fmt = raw[start:end]
        elif kind == b"data":
            samples = raw[start:end]
        offset = end + size % 2
    if len(fmt) < 16 or not samples:
        raise ValueError("Fish Audio produced an empty or invalid WAV")
    encoding, channels, rate, _, alignment, bits = struct.unpack_from("<HHIIHH", fmt)
    if (channels, rate) != (1, SAMPLE_RATE):
        raise ValueError("Fish Audio WAV must be mono at 44.1 kHz")
    if (encoding, alignment, bits) == (1, 2, 16) and len(samples) % 2 == 0:
        return raw
    if (encoding, alignment, bits) != (3, 4, 32) or len(samples) % 4:
        raise ValueError("Fish Audio produced an unsupported WAV sample format")

    floats = array("f", samples)
    if sys.byteorder != "little":
        floats.byteswap()
    pcm = array("h", (
        round(max(-1.0, min(1.0, sample)) * 32767) if math.isfinite(sample) else 0
        for sample in floats
    ))
    if sys.byteorder != "little":
        pcm.byteswap()
    out = io.BytesIO()
    with wave.open(out, "wb") as wav:
        wav.setparams((1, 2, SAMPLE_RATE, 0, "NONE", "not compressed"))
        wav.writeframes(pcm.tobytes())
    return out.getvalue()


def synthesize(
    config: rt.Config, exe: Path, model: Path, tokenizer: Path, work: Path,
    text: str, args: list[str], tick: Callable[[], None],
    voice_args: list[str] | None = None,
) -> bytes:
    command = [
        str(exe), "--model", os.path.relpath(model, work),
        "--tokenizer", os.path.relpath(tokenizer, work),
        *config.args(), "--text", text, "--output", "speech.wav",
        *args, *(voice_args or []),
    ]
    log: dict[str, Any] = {}
    code = run_process(command, work, rt.process_env(config), b"", tick, log, hide_window=True)
    stderr = str(log.get("stderr", ""))
    if "running without reference audio" in stderr.casefold():
        raise ValueError("Fish Audio could not decode or encode the reference audio")
    if code:
        if (code & 0xFFFFFFFF) == 0xC0000135:
            raise RuntimeError("Fish Audio could not load a runtime DLL. Check the configured GPU driver and SDK.")
        if any(marker in stderr.casefold() for marker in ("out of memory", "failed to allocat", "allocation failed")):
            raise RuntimeError("Fish Audio could not allocate runtime memory. Try a smaller quantization or fewer GPU layers.")
        raise RuntimeError(f"Fish Audio exited with code {code}. Run Fish Audio Doctor on the agent.")
    return finalized_wav(work / "speech.wav")


def _text(value: Any, field: str, limit: int) -> str:
    if not isinstance(value, str) or not value.strip() or "\0" in value or len(value) > limit:
        raise ValueError(f"{field} must be non-empty text of at most {limit} characters")
    return value


def _voice_args(payload: dict[str, Any], data: Path, work: Path) -> list[str]:
    voice = payload.get("voice", rt.DEFAULT_VOICE)
    reference = payload.get("reference_audio")
    transcript = payload.get("reference_text")
    if reference is not None or transcript is not None:
        if voice != rt.DEFAULT_VOICE:
            raise ValueError("Choose a saved voice or supply reference audio, using one per task")
        name = _text(reference, "reference_audio", 255)
        text = _text(transcript, "reference_text", 2000)
        source = local_path(data, name)
        if (source == data.resolve() or source.suffix.lower() not in {".wav", ".mp3"}
                or not source.is_file() or not 0 < source.stat().st_size <= MAX_REFERENCE_BYTES):
            raise ValueError("reference_audio must name a staged WAV or MP3 file of at most 16 MiB")
        staged = work / ("reference" + source.suffix.lower())
        shutil.copyfile(source, staged)
        return ["--prompt-audio", staged.name, "--prompt-text", text]
    if not isinstance(voice, str) or voice not in rt.voices():
        raise ValueError("Unknown Fish Audio voice")
    if voice == rt.DEFAULT_VOICE:
        return []
    return ["--voice", voice, "--voice-dir", os.path.relpath(rt.runtime_root() / "voices", work)]


def execute_fishaudios2(
    transport: AgentTransport, task_id: TaskId, capability: str,
    payload: Any, data: Path, job_timeout: int = 600,
) -> bool:
    started = time.monotonic()
    last_progress = started

    def tick() -> None:
        nonlocal last_progress
        if getattr(transport, "is_cancelled", lambda: False)():
            raise TaskCancelled()
        now = time.monotonic()
        if now - started >= job_timeout:
            raise TimeoutError(f"Fish Audio exceeded {job_timeout}s")
        if now - last_progress >= 10:
            report_progress(transport, None, "running", task_id)
            last_progress = now

    try:
        if isinstance(payload, str):
            payload = {"input": payload}
        if not isinstance(payload, dict):
            raise ValueError("Fish Audio payload must be an object or a string")
        text = _text(payload.get("input"), "input", 6000)
        args = generation_args(payload)
        settings = load_agent_settings()
        state = rt.status(settings)
        if not state["ready"]:
            raise RuntimeError(state["summary"])
        report_progress(transport, None, "running", task_id)
        with rt.runtime_lock(tick), TemporaryDirectory(prefix="task-", dir=rt.runtime_root()) as tmp:
            state = rt.status(settings)
            if not state["ready"]:
                raise RuntimeError(state["summary"])
            config = rt.Config.from_settings(settings)
            model, tokenizer = config.assets
            work = Path(tmp)
            audio = synthesize(
                config, config.executable, rt.asset_path(model), rt.asset_path(tokenizer),
                work, text, args, tick, _voice_args(payload, data, work),
            )
            tick()
        report = make_success_report(task_id, capability, {
            "content_type": "audio/wav", "audio_data_base64": base64.b64encode(audio).decode("ascii"),
        })
    except TaskCancelled:
        report_cancelled(transport, task_id, capability)
        return True
    except (ValueError, RuntimeError, OSError) as exc:
        report = make_failure_report(task_id, capability, str(exc))
    return report_result(transport, report)
