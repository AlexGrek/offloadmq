"""Build and qualify pinned s2.cpp and install verified Fish Audio models on Windows."""
from __future__ import annotations

from collections.abc import Callable, Mapping
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
from tempfile import TemporaryDirectory
import time
from typing import Any
import wave

import requests

from offloadmq_agent.exec import fishaudios2_runtime as rt
from offloadmq_agent.exec.fishaudios2 import synthesize
from offloadmq_agent.exec.llm_runtime import run_process

from .install_job import LogFn


class FishAudioInstallError(RuntimeError):
    pass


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
    log(f"Downloading {asset.name} ({asset.size / 2**30:.2f} GiB)")
    size = 0
    last_percent = 0
    digest = hashlib.sha256()
    with requests.get(f"{rt.ASSET_URL}/{asset.name}", stream=True, timeout=(15, 30)) as response:
        response.raise_for_status()
        with destination.open("wb") as file:
            for chunk in response.iter_content(chunk_size=1024 * 1024):
                tick()
                size += len(chunk)
                if size > asset.size:
                    raise FishAudioInstallError(f"{asset.name} exceeds its expected size")
                file.write(chunk)
                digest.update(chunk)
                percent = size * 100 // asset.size
                if percent >= last_percent + 10:
                    log(f"{asset.name} · {percent}%")
                    last_percent = percent
    if size != asset.size or digest.hexdigest() != asset.sha256:
        raise FishAudioInstallError(f"SHA-256 or size mismatch for {asset.name}")


def _tool(name: str, *relative_paths: str) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"):
        if base := os.environ.get(key):
            for path in relative_paths:
                candidate = Path(base) / path
                if candidate.is_file():
                    return str(candidate)
    return None


def _prerequisites(config: rt.Config) -> tuple[str, str, list[str], dict[str, str]]:
    git = _tool("git", "Git/cmd/git.exe", "Programs/Git/cmd/git.exe")
    cmake = _tool("cmake", "CMake/bin/cmake.exe", "Programs/CMake/bin/cmake.exe")
    missing = []
    if git is None:
        missing.append("Git for Windows")
    if cmake is None:
        missing.append("CMake")
    if missing:
        raise FishAudioInstallError("Install " + " and ".join(missing) + ", then retry")
    assert git is not None and cmake is not None

    args: list[str] = []
    env = rt.process_env(config)
    env["GIT_TERMINAL_PROMPT"] = "0"
    path = env.get("PATH", "")
    env["PATH"] = os.pathsep.join((str(Path(git).parent), str(Path(cmake).parent), path))
    if config.backend == "cuda":
        cuda = rt.cuda_toolkit()
        if cuda is None:
            raise FishAudioInstallError("Install the NVIDIA CUDA Toolkit with Visual Studio integration (12.8+ for RTX 50-series), then restart the agent")
        version = re.fullmatch(r"v(\d+\.\d+)", cuda.name)
        toolset = version.group(1) if version else str(cuda)
        args.extend(("-DS2_CUDA=ON", "-DCMAKE_CUDA_ARCHITECTURES=native", "-T", f"cuda={toolset}"))
    elif config.backend == "vulkan":
        sdk = env.get("VULKAN_SDK")
        if not sdk:
            sdk_root = Path(env.get("SystemDrive", "C:") + "/VulkanSDK")
            candidates = sorted(
                (path for path in sdk_root.glob("*") if (path / "Bin" / "glslc.exe").is_file()),
                key=lambda path: tuple(int(part) for part in path.name.split(".") if part.isdecimal()),
            )
            if candidates:
                sdk = str(candidates[-1])
        if not sdk or not (Path(sdk) / "Bin" / "glslc.exe").is_file():
            raise FishAudioInstallError("Install the LunarG Vulkan SDK with glslc, then restart the agent")
        env["VULKAN_SDK"] = sdk
        args.append("-DS2_VULKAN=ON")
    return git, cmake, args, env


def _build(config: rt.Config, work: Path, log: LogFn, tick: Callable[[], None]) -> Path:
    git, cmake, backend_args, env = _prerequisites(config)
    source = work / "source"
    build = work / "build"

    def run(command: list[str], label: str) -> None:
        log(label)
        output: dict[str, Any] = {}
        code = run_process(command, work, env, b"", tick, output, hide_window=True)
        if code:
            detail = "\n".join(str(output.get("stderr") or output.get("stdout") or "").splitlines()[-18:])
            log(detail)
            raise FishAudioInstallError(f"{label} failed ({code}). Check the Windows build prerequisites and the install log.")

    run([git, "init", str(source)], "Preparing native source checkout")
    run([git, "-C", str(source), "fetch", "--depth", "1", rt.SOURCE_URL, rt.SOURCE_REV],
        "Fetching pinned s2.cpp")
    run([git, "-C", str(source), "checkout", "--detach", "FETCH_HEAD"], "Checking out s2.cpp")
    run([git, "-C", str(source), "submodule", "update", "--init", "--recursive", "--depth", "1"],
        "Fetching pinned GGML submodule")
    run([
        cmake, "-S", str(source), "-B", str(build),
        "-G", "Visual Studio 17 2022", "-A", "x64",
        "-DBUILD_SHARED_LIBS=OFF", "-DGGML_NATIVE=OFF",
        "-DCMAKE_POLICY_DEFAULT_CMP0091=NEW", "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded",
        *backend_args,
    ], f"Configuring Visual Studio 2022 build for {config.backend.upper()}")
    run([cmake, "--build", str(build), "--config", "Release", "--target", "s2", "--parallel", "4"],
        "Compiling s2.exe")
    exe = build / "Release" / "s2.exe"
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
                       "This is the Fish Audio installation test.", 96, smoke_tick)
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
        if force or not rt.built(config):
            exe = _build(config, work, log, tick)
        paths = []
        for asset in config.assets:
            path = rt.asset_path(asset)
            if _verified(asset, path, tick):
                log(f"Verified {asset.name}")
            else:
                path = work / asset.name
                _download(asset, path, log, tick)
            paths.append(path)
        log("Running a short synthesis on the configured device")
        _smoke(config, exe, paths, work, tick)
        tick()

        config.executable.parent.mkdir(parents=True, exist_ok=True)
        for asset, prepared in zip(config.assets, paths):
            target = rt.asset_path(asset)
            if prepared != target:
                target.parent.mkdir(parents=True, exist_ok=True)
                prepared.replace(target)
        if exe != config.executable:
            # Replace on the same filesystem only after a successful synthesis.
            exe.replace(config.executable)
        # Publish the qualification after the binary and assets are in place.
        build_stamp = work / "build.json"
        build_stamp.write_text(json.dumps(rt.build_metadata(config)), encoding="utf-8")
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
    elif not rt.built(config):
        try:
            _prerequisites(config)
            check("Build tools", True, "Git, CMake and backend SDK found. CMake checks Visual Studio 2022 during build.")
        except FishAudioInstallError as exc:
            check("Build tools", False, str(exc))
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
        for name in ("bin", "models"):
            directory = rt.runtime_root() / name
            if directory.exists():
                shutil.rmtree(directory)
                log(f"Removed {directory}")
