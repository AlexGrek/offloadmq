"""Fish Audio management and routed task flow with fake downloads and native process."""
from __future__ import annotations

import asyncio
import base64
from contextlib import contextmanager
import hashlib
import io
from pathlib import Path
import struct
import threading
import wave

from fastapi import FastAPI
from fastapi.testclient import TestClient
import pytest
from typer.testing import CliRunner

from cli_manager import main as cli
from offloadmq_agent import capabilities_sync, executor, settings_util
from offloadmq_agent.context import ExecContext
from offloadmq_agent.exec import fishaudios2 as speech, fishaudios2_runtime as rt
from offloadmq_agent.models import Task, TaskStatus
from offloadmq_core import fishaudios2_install as installer
from offloadmq_core.orchestrator import Orchestrator
from ui_server.routes.fishaudios2 import build_router

SETTINGS = {"fishaudios2_license_accepted": True, "fishaudios2_backend": "cpu"}
ASSET_BYTES = b"verified fixture"


class Download:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        pass

    def raise_for_status(self):
        pass

    def iter_content(self, **kwargs):
        yield ASSET_BYTES


@pytest.fixture
def runtime(tmp_path, monkeypatch):
    root = tmp_path / "Fish Audio install"
    monkeypatch.setattr(rt, "supported", lambda: True)
    monkeypatch.setattr(rt, "runtime_root", lambda: root)

    @contextmanager
    def lock(tick):
        tick()
        root.mkdir(exist_ok=True)
        yield

    monkeypatch.setattr(rt, "runtime_lock", lock)
    sha = hashlib.sha256(ASSET_BYTES).hexdigest()
    monkeypatch.setitem(rt.MODELS, "q8_0", rt.Asset("model.gguf", len(ASSET_BYTES), sha))
    monkeypatch.setattr(rt, "TOKENIZER", rt.Asset("tokenizer.json", len(ASSET_BYTES), sha))

    downloads = []

    def get(url, **kwargs):
        downloads.append(url)
        return Download()

    monkeypatch.setattr(installer.tools.requests, "get", get)

    builds = []

    def build(config, work, log, tick):
        tick()
        builds.append(config.backend)
        exe = work / "s2.exe"
        exe.write_bytes(b"fake exe")
        return exe

    monkeypatch.setattr(installer, "_build", build)
    commands = []

    def process(argv, cwd, env, stdin, tick, log, **kwargs):
        tick()
        commands.append(argv)
        for flag in ("--model", "--tokenizer"):
            assert (cwd / argv[argv.index(flag) + 1]).read_bytes() == ASSET_BYTES
        if "--prompt-audio" in argv:
            assert (cwd / argv[argv.index("--prompt-audio") + 1]).read_bytes() == b"reference"
        samples = struct.pack("<4f", -1.0, 0.0, 0.5, 1.0)
        fmt = struct.pack("<HHIIHH", 3, 1, 44100, 44100 * 4, 4, 32)
        contents = b"WAVEfmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(samples)) + samples
        (cwd / "speech.wav").write_bytes(b"RIFF" + struct.pack("<I", len(contents)) + contents)
        return 0

    monkeypatch.setattr(speech, "run_process", process)
    return root, downloads, builds, commands


def test_install_qualifies_repairs_and_uninstalls(runtime, monkeypatch):
    root, downloads, builds, commands = runtime
    monkeypatch.setattr(settings_util, "load_agent_settings", lambda: SETTINGS)
    assert not capabilities_sync.check_fishaudios2().ok
    with pytest.raises(installer.FishAudioInstallError, match="Accept"):
        installer.install({})
    installer.install(SETTINGS)
    assert rt.status(SETTINGS)["ready"]
    assert builds == ["cpu"] and len(downloads) == 2 and len(commands) == 1
    assert capabilities_sync.check_fishaudios2().caps == ["tts.fishaudios2[default]"]
    assert not rt.status({**SETTINGS, "fishaudios2_license_accepted": False})["ready"]

    config = rt.Config.from_settings(SETTINGS)
    asset = config.assets[0]
    rt.asset_path(asset).write_bytes(b"x" * asset.size)
    assert not installer.doctor(SETTINGS)["ok"]
    installer.repair(SETTINGS)
    assert installer.doctor(SETTINGS)["ok"]
    assert builds == ["cpu"] and len(downloads) == 3

    profile = root / "voices" / "narrator.s2voice"
    profile.write_bytes(b"saved voice data")
    assert capabilities_sync.check_fishaudios2().caps == ["tts.fishaudios2[default;narrator]"]
    installer.uninstall()
    assert not rt.status(SETTINGS)["ready"]
    assert not config.executable.exists() and not rt.asset_path(asset).exists()
    assert profile.is_file()


def test_bad_download_does_not_publish(runtime, monkeypatch):
    config = rt.Config.from_settings(SETTINGS)
    monkeypatch.setitem(rt.MODELS, "q8_0", rt.Asset("model.gguf", len(ASSET_BYTES), "0" * 64))
    with pytest.raises(installer.FishAudioInstallError, match="SHA-256"):
        installer.install(SETTINGS)
    assert config.executable.exists() and not config.stamp.exists()
    assert not list(runtime[0].glob("install-*"))


def test_failed_reinstall_preserves_ready_runtime(runtime, monkeypatch):
    installer.install(SETTINGS)
    original = rt.Config.from_settings(SETTINGS).executable.stat().st_mtime_ns

    def failed_smoke(*args):
        raise RuntimeError("GPU unavailable")

    monkeypatch.setattr(installer, "_smoke", failed_smoke)
    with pytest.raises(RuntimeError, match="GPU unavailable"):
        installer.install(SETTINGS, force=True)
    assert rt.status(SETTINGS)["ready"]
    assert rt.Config.from_settings(SETTINGS).executable.stat().st_mtime_ns == original


def test_task_with_reference_uses_existing_tts_result_contract(runtime, monkeypatch):
    installer.install(SETTINGS)
    monkeypatch.setattr(speech, "load_agent_settings", lambda: SETTINGS)
    staged = []

    def buckets(transport, task_id, capability, file_buckets, data_path, overwrite=False):
        assert file_buckets == ["reference-bucket"]
        (data_path / "Speaker.wav").write_bytes(b"reference")
        staged.append(data_path)
        return True

    monkeypatch.setattr("offloadmq_agent.pipeline._download_buckets", buckets)
    task = Task(
        id="fish-test", capability=rt.CAPABILITY, server_task={
            "data": {
                "file_bucket": ["reference-bucket"],
                "payload": {"input": "[whisper] Чуєш мене?", "voice": "default",
                            "reference_audio": "Speaker.wav", "reference_text": "Speaker's transcript",
                            "max_tokens": 96, "min_tokens_before_end": 8, "top_p": 0.75, "top_k": 0,
                            "temperature": 0, "threads": 4, "codec_context_frames": 48,
                            "stream_decode_stride": 12, "trim_silence": True, "normalize": True,
                            "dynamic_normalize": True},
            },
        },
    )
    dispatch = executor.find(task.capability)
    assert dispatch is not None
    ctx = ExecContext(lambda _entry: None, agent_transport=object())
    result = asyncio.run(dispatch(task, ctx))
    assert result.status == TaskStatus.COMPLETED
    assert result.output["content_type"] == "audio/wav"
    with wave.open(io.BytesIO(base64.b64decode(result.output["audio_data_base64"]))) as wav:
        assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate(), wav.getnframes()) == (1, 2, 44100, 4)
    assert "[whisper] Чуєш мене?" in runtime[3][-1]
    args = runtime[3][-1]
    for flag, value in {
        "--max-tokens": "96", "--min-tokens-before-end": "8", "--temperature": "0",
        "--top-p": "0.75", "--top-k": "0", "--threads": "4", "--codec-context-frames": "48",
        "--stream-decode-stride": "12", "--prompt-audio": "reference.wav",
        "--prompt-text": "Speaker's transcript",
    }.items():
        assert args[args.index(flag) + 1] == value
    assert args[args.index("--codec-context-frames") + 1:][:3] == [
        "48", "48", "--stream-decode-stride",
    ]
    assert {"--trim-silence", "--normalize", "--dynamic-normalize"}.issubset(args)
    assert staged and not staged[0].exists()


@pytest.mark.parametrize("payload, message", [
    ({"max_tokens": 16, "min_tokens_before_end": 20}, "min_tokens_before_end"),
    ({"max_tokens": "invalid", "min_tokens_before_end": 8}, "max_tokens"),
    ({"temperature": True}, "temperature"),
    ({"top_p": float("nan")}, "top_p"),
    ({"stream_file": True, "normalize": True}, "stream_file"),
    ({"trim_silence": "true"}, "trim_silence"),
])
def test_invalid_generation_options_are_rejected_before_launch(payload, message):
    with pytest.raises(ValueError, match=message):
        speech.generation_args(payload)


def test_incremental_decode_uses_native_stream_file_flag():
    assert speech.generation_args({"stream_file": True, "normalize": False}) == [
        "--max-tokens", "1024", "--stream-file",
    ]


def test_windows_gate_prevents_install_and_capability(monkeypatch):
    monkeypatch.setattr(rt, "supported", lambda: False)
    assert not capabilities_sync.check_fishaudios2().ok
    with pytest.raises(installer.FishAudioInstallError, match="Windows x64"):
        installer.install(SETTINGS)


def test_gui_api_runs_background_install_and_rescans(runtime, tmp_path, monkeypatch):
    orch = Orchestrator(settings_path=tmp_path / "settings.json")
    scans = threading.Event()
    monkeypatch.setattr(orch, "request_capability_refresh", scans.set)
    app = FastAPI()
    app.include_router(build_router(orch), prefix="/api")
    with TestClient(app) as client:
        prefix = "/api/fishaudios2"
        assert client.post(prefix + "/install", json={}).status_code == 409
        assert client.post(prefix + "/settings", json=SETTINGS).status_code == 200
        scans.clear()
        assert client.post(prefix + "/install", json={}).status_code == 200
        assert scans.wait(5)
        status = client.get(prefix + "/status").json()
        assert status["job"]["state"] == "succeeded" and status["ready"]
        assert client.post(prefix + "/doctor").json()["ok"]
        scans.clear()
        assert client.post(prefix + "/uninstall").status_code == 200
        assert scans.wait(5)
        assert not client.get(prefix + "/status").json()["ready"]


def test_cli_install_config_and_status(runtime, tmp_path, monkeypatch):
    orchestrator = Orchestrator(settings_path=tmp_path / "settings.json")
    monkeypatch.setattr(cli, "_orch", lambda: orchestrator)
    monkeypatch.setattr(orchestrator, "request_capability_refresh", lambda: None)
    runner = CliRunner()
    assert runner.invoke(cli.app, ["fishaudios2", "status"]).exit_code == 1
    result = runner.invoke(cli.app, ["fishaudios2", "config", "--backend", "cpu"])
    assert result.exit_code == 0, result.output
    result = runner.invoke(cli.app, ["fishaudios2", "install", "--accept-license"])
    assert result.exit_code == 0, result.output
    assert runner.invoke(cli.app, ["fishaudios2", "status"]).exit_code == 0


def test_synthesis_cancellation_reaches_native_process(runtime, monkeypatch):
    installer.install(SETTINGS)
    monkeypatch.setattr(speech, "load_agent_settings", lambda: SETTINGS)
    cancel = threading.Event()

    def process(argv, cwd, env, stdin, tick, log, **kwargs):
        cancel.set()
        tick()
        pytest.fail("Native process continued after the cancellation tick")

    monkeypatch.setattr(speech, "run_process", process)
    task = Task(id="fish-cancel", capability=rt.CAPABILITY, payload={"input": "cancel me"})
    dispatch = executor.find(task.capability)
    assert dispatch is not None
    ctx = ExecContext(lambda _entry: None, cancel, agent_transport=object())
    result = asyncio.run(dispatch(task, ctx))
    assert result.status == TaskStatus.CANCELLED
    assert not list(runtime[0].glob("task-*"))


def test_download_cancellation_does_not_activate_runtime(runtime, monkeypatch):
    cancel = threading.Event()

    class CancelledDownload(Download):
        def iter_content(self, **kwargs):
            cancel.set()
            yield ASSET_BYTES

    monkeypatch.setattr(installer.tools.requests, "get", lambda *args, **kwargs: CancelledDownload())
    with pytest.raises(installer.FishAudioInstallError, match="cancelled"):
        installer.install(SETTINGS, cancelled=cancel.is_set)
    assert not rt.status(SETTINGS)["ready"]
    assert not list(runtime[0].glob("install-*"))


def test_portable_tools_install_verified_archives_and_reuse_them(tmp_path, monkeypatch):
    from zipfile import ZipFile

    data = io.BytesIO()
    with ZipFile(data, "w") as archive:
        archive.writestr("sdk/bin/tool.exe", b"tool")
    content = data.getvalue()
    requests_count = []

    class ToolDownload(Download):
        def iter_content(self, **kwargs):
            yield content

    def get(url, **kwargs):
        requests_count.append(url)
        return ToolDownload()

    tools = installer.tools
    monkeypatch.setattr(tools.requests, "get", get)
    download = tools.Download("https://example.test/sdk.zip", hashlib.sha256(content).hexdigest(), len(content))
    destination = tmp_path / "sdk"
    for _ in range(2):
        path = tools._portable(destination, "bin/tool.exe", (download,), True, print, lambda: None)
        assert Path(path).read_bytes() == b"tool"
    assert requests_count == [download.url]
