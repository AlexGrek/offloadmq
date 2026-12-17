"""Build and qualify pinned s2.cpp and install verified Fish Audio models on Windows."""
from __future__ import annotations

from collections.abc import Callable, Mapping
import hashlib
import io
import json
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory
import time
from typing import Any
import wave

from offloadmq_agent.exec import fishaudios2_runtime as rt
from offloadmq_agent.exec.fishaudios2 import synthesize

from .install_job import LogFn
from . import fishaudios2_tools as tools

FishAudioInstallError = tools.FishAudioInstallError


def _tick(cancelled: Callable[[], bool]) -> None:
    if cancelled():
        raise FishAudioInstallError("Fish Audio operation cancelled")


def check_supported() -> None:
    if not rt.supported():
        raise FishAudioInstallError("Fish Audio S2 requires Windows x64")


def require_install(settings: Mapping[str, Any]) -> rt.Config:
    check_supported()
    if settings.get("fishaudios2_license_accepted") is not True:
        raise FishAudioInstallError("Accept the Fish Audio Research License before installing")
    return rt.Config.from_settings(settings)


def _checksum(path: Path, tick: Callable[[], None]) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as data:
        while chunk := data.read(4 * 1024 * 1024):
            tick()
            digest.update(chunk)
    return digest.hexdigest()


def _verified(asset: rt.Asset, path: Path, tick: Callable[[], None]) -> bool:
    try:
        return asset.present(path) and _checksum(path, tick) == asset.sha256
    except OSError:
        return False


def _download(asset: rt.Asset, destination: Path, log: LogFn, tick: Callable[[], None]) -> None:
    tools.Download(f"{rt.ASSET_URL}/{asset.name}", asset.sha256, asset.size).fetch(destination, log, tick)


def _build(config: rt.Config, work: Path, log: LogFn, tick: Callable[[], None]) -> Path:
    git, cmake, backend_args, env = tools.prepare(config, work, log, tick)
    source = work / "source"
    build = work / "build"

    def run(command: list[str], label: str) -> None:
        tools.run(command, work, env, log, tick, label)

    run([git, "init", str(source)], "Preparing native source checkout")
    run([git, "-C", str(source), "fetch", "--depth", "1", rt.SOURCE_URL, rt.SOURCE_REV],
        "Fetching pinned s2.cpp")
    run([git, "-C", str(source), "checkout", "--detach", "FETCH_HEAD"], "Checking out s2.cpp")
    run([git, "-C", str(source), "submodule", "update", "--init", "--recursive", "--depth", "1"],
        "Fetching pinned GGML submodule")
    run([
        cmake, "-S", str(source), "-B", str(build),
        "-DBUILD_SHARED_LIBS=OFF", "-DGGML_NATIVE=OFF",
        "-DCMAKE_POLICY_DEFAULT_CMP0091=NEW", "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded",
        *backend_args,
    ], f"Configuring the {config.backend.upper()} build")
    run([cmake, "--build", str(build), "--target", "s2", "--parallel", "4"], "Compiling s2.exe")
    exe = build / "s2.exe"
    if not exe.is_file() or not exe.stat().st_size:
        raise FishAudioInstallError("CMake completed without producing s2.exe")
    return exe


def _smoke(
    config: rt.Config, executable: Path, paths: list[Path], work: Path, tick: Callable[[], None],
) -> None:
    deadline = time.monotonic() + 300

    def smoke_tick() -> None:
        tick()
        if time.monotonic() >= deadline:
            raise FishAudioInstallError("Fish Audio smoke synthesis exceeded 300 seconds")

    audio = synthesize(config, executable, paths[0], paths[1], work,
                       "This is the Fish Audio installation test.", ["--max-tokens", "96"], smoke_tick)
    with wave.open(io.BytesIO(audio)) as wav:
        if not any(wav.readframes(wav.getnframes())):
            raise FishAudioInstallError("Fish Audio produced only silence during the smoke test")


def install(
    settings: Mapping[str, Any], log: LogFn = print, force: bool = False,
    cancelled: Callable[[], bool] = lambda: False,
) -> None:
    config = require_install(settings)

    def tick() -> None:
        _tick(cancelled)

    with rt.runtime_lock(tick), TemporaryDirectory(
        prefix="install-", dir=rt.runtime_root(), ignore_cleanup_errors=True,
    ) as temp:
        work = Path(temp)
        exe = config.executable
        already_built = rt.built(config)
        config.executable.parent.mkdir(parents=True, exist_ok=True)
        build_stamp = work / "build.json"
        if force or not already_built:
            exe = _build(config, work, log, tick)
            build_stamp.write_text(json.dumps(rt.build_metadata(config, exe)), encoding="utf-8")
            if not already_built:
                # Keep a usable build for a retry even if synthesis cannot use the GPU yet.
                exe.replace(config.executable)
                build_stamp.replace(config.build_stamp)
                exe = config.executable
        paths = []
        for asset in config.assets:
            path = rt.asset_path(asset)
            if _verified(asset, path, tick):
                log(f"Verified {asset.name}")
            else:
                prepared = work / asset.name
                _download(asset, prepared, log, tick)
                path.parent.mkdir(parents=True, exist_ok=True)
                prepared.replace(path)
            paths.append(path)
        log("Running a short synthesis on the configured device")
        _smoke(config, exe, paths, work, tick)
        tick()

        if exe != config.executable:
            # Replace a working runtime only after the candidate passes synthesis.
            exe.replace(config.executable)
            build_stamp.replace(config.build_stamp)
        stamp = work / "ready.json"
        stamp.write_text(json.dumps({
            "config": config.qualification(), "executable": rt.executable_identity(config.executable),
        }), encoding="utf-8")
        stamp.replace(config.stamp)
        (rt.runtime_root() / "voices").mkdir(exist_ok=True)
        log(f"{rt.CAPABILITY} is ready")


def doctor(settings: Mapping[str, Any], cancelled: Callable[[], bool] = lambda: False) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []

    def check(name: str, ok: bool, detail: str) -> None:
        checks.append({"name": name, "ok": ok, "detail": detail})

    try:
        config = require_install(settings)
    except (FishAudioInstallError, ValueError) as exc:
        check("Configuration", False, str(exc))
        return {"ok": False, "checks": checks, "action": "configure"}

    def tick() -> None:
        _tick(cancelled)

    ready = rt.qualified(config)
    check("Runtime", ready, str(config.executable) if ready else "Install or verify the selected runtime")
    paths = [rt.asset_path(asset) for asset in config.assets]
    for asset, path in zip(config.assets, paths):
        ok = _verified(asset, path, tick)
        check(asset.name, ok, "SHA-256 matches" if ok else "Missing or checksum mismatch")
    if all(item["ok"] for item in checks):
        try:
            # The probe writes only to temporary storage and serializes GPU use.
            with rt.runtime_lock(tick), TemporaryDirectory(prefix="doctor-", dir=rt.runtime_root()) as temp:
                _smoke(config, config.executable, paths, Path(temp), tick)
            check("Synthesis", True, "Generated a 44.1 kHz WAV")
        except (OSError, RuntimeError, ValueError) as exc:
            check("Synthesis", False, str(exc))
    ok = all(item["ok"] for item in checks)
    return {"ok": ok, "checks": checks, "action": None if ok else "repair"}


def repair(
    settings: Mapping[str, Any], log: LogFn = print, cancelled: Callable[[], bool] = lambda: False,
) -> None:
    config = require_install(settings)
    report = doctor(settings, cancelled)
    if report["ok"]:
        log("Fish Audio is healthy")
        return
    synthesis_failed = any(item["name"] == "Synthesis" and not item["ok"] for item in report["checks"])
    install(settings, log, force=not rt.built(config) or synthesis_failed, cancelled=cancelled)


def uninstall(log: LogFn = print, cancelled: Callable[[], bool] = lambda: False) -> None:
    check_supported()
    if not rt.runtime_root().is_dir():
        return
    with rt.runtime_lock(lambda: _tick(cancelled)):
        _tick(cancelled)
        for name in ("bin", "models", "tools"):
            directory = rt.runtime_root() / name
            if directory.exists():
                shutil.rmtree(directory)
                log(f"Removed {directory}")
