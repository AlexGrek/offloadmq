"""Provision the Windows build tools for the native Fish Audio runtime."""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import re
import shutil
from tempfile import TemporaryDirectory
from typing import Any
from zipfile import ZipFile

import requests

from offloadmq_agent.exec import fishaudios2_runtime as rt
from offloadmq_agent.exec.llm_runtime import run_process

from .install_job import LogFn


class FishAudioInstallError(RuntimeError):
    pass


@dataclass(frozen=True)
class Download:
    url: str
    sha256: str
    size: int | None = None

    def fetch(self, destination: Path, log: LogFn, tick: Callable[[], None]) -> None:
        log(f"Downloading {destination.name}" + (f" ({self.size / 2**30:.2f} GiB)" if self.size else ""))
        size = 0
        last_percent = 0
        digest = hashlib.sha256()
        with requests.get(self.url, stream=True, timeout=(15, 30)) as response:
            response.raise_for_status()
            with destination.open("wb") as file:
                for chunk in response.iter_content(chunk_size=1024 * 1024):
                    tick()
                    size += len(chunk)
                    if self.size is not None and size > self.size:
                        raise FishAudioInstallError(f"{destination.name} exceeds its expected size")
                    file.write(chunk)
                    digest.update(chunk)
                    if self.size:
                        percent = size * 100 // self.size
                        if percent >= last_percent + 10:
                            log(f"{destination.name} · {percent}%")
                            last_percent = percent
        if (self.size is not None and size != self.size) or digest.hexdigest() != self.sha256:
            raise FishAudioInstallError(f"SHA-256 or size mismatch for {destination.name}")


_GITHUB = "https://github.com"
_CUDA = "https://developer.download.nvidia.com/compute/cuda/redist"
GIT = Download(f"{_GITHUB}/git-for-windows/git/releases/download/v2.53.0.windows.1/MinGit-2.53.0-64-bit.zip",
               "82b562c918ec87b2ef5316ed79bb199e3a25719bb871a0f10294acf21ebd08cd")
CMAKE = Download(f"{_GITHUB}/Kitware/CMake/releases/download/v3.31.12/cmake-3.31.12-windows-x86_64.zip",
                 "0c4baa40f28b3f8225eb3fdf6946c987b4fe901403b4eaf2fbbd9378100aaa0c")
NINJA = Download(f"{_GITHUB}/ninja-build/ninja/releases/download/v1.13.2/ninja-win.zip",
                 "07fc8261b42b20e71d1720b39068c2e14ffcee6396b76fb7a795fb460b78dc65")
VULKAN = Download("https://sdk.lunarg.com/sdk/download/1.4.350.0/windows/vulkansdk-windows-X64-1.4.350.0.exe",
                  "855b27ba05d2d8119c5114c5d4ff870ca38f2c632b11e1bb9923b9b7e6ecfe7b")
CUDA_PACKAGES = tuple(
    Download(f"{_CUDA}/{name}/windows-x86_64/{name}-windows-x86_64-{version}-archive.zip", sha, size)
    for name, version, sha, size in (
        ("cuda_cccl", "12.8.90", "bd8548fa1ae82f92910bebc3079e14bd58c5a92aa64596d46bd610a478cb39d7", 2911311),
        ("cuda_cudart", "12.8.90", "4a39058fd8519444a81cfc7ae055d136f48d1a31ffa41ae255b35b2edd61e13b", 3037735),
        ("cuda_nvcc", "12.8.93", "9fdc70b4271ed9aad4d64cd7076a7d96ec36512d074b9995fe638de669197391", 120912792),
        ("libcublas", "12.8.4.1", "57a470112cec7e112c95253dde8b3c7184d795dbd92b0bde77a4cb7f8c94c8aa", 563660944),
    )
)


def find_tool(name: str, *relative_paths: str) -> str | None:
    if found := shutil.which(name):
        return found
    for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"):
        if base := os.environ.get(key):
            for path in relative_paths:
                candidate = Path(base) / path
                if candidate.is_file():
                    return str(candidate)
    return None


def _unpack(source: Path, target: Path, strip_root: bool, tick: Callable[[], None]) -> None:
    with ZipFile(source) as archive:
        for member in archive.infolist():
            tick()
            parts = member.filename.split("/")
            if any(part in (".", "..") or ":" in part or "\\" in part for part in parts) or not parts[0]:
                raise FishAudioInstallError(f"Unsafe path in {source.name}")
            if member.is_dir():
                continue
            path = target.joinpath(*parts[int(strip_root):])
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(member) as src, path.open("wb") as dst:
                while chunk := src.read(1024 * 1024):
                    tick()
                    dst.write(chunk)


def _portable(
    target: Path, marker: str, downloads: tuple[Download, ...], strip_root: bool,
    log: LogFn, tick: Callable[[], None],
) -> str:
    exe = target / marker
    if exe.is_file():
        return str(exe)
    target.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="tools-", dir=target.parent, ignore_cleanup_errors=True) as temp:
        work = Path(temp)
        files = work / "files"
        for download in downloads:
            source = work / download.url.rsplit("/", 1)[-1]
            download.fetch(source, log, tick)
            _unpack(source, files, strip_root, tick)
            source.unlink()
        if not (files / marker).is_file():
            raise FishAudioInstallError(f"Missing {marker} in the downloaded tool")
        if target.exists():
            shutil.rmtree(target)
        files.replace(target)
    return str(exe)


def run(
    argv: list[str], work: Path, env: dict[str, str], log: LogFn, tick: Callable[[], None],
    label: str, *, reboot_code: bool = False,
) -> str:
    log(label)
    output: dict[str, Any] = {}
    code = run_process(argv, work, env, b"", tick, output, hide_window=True, output_limit=128 * 2**20)
    if code == 3010 and reboot_code:
        raise FishAudioInstallError("Restart Windows to finish installing the C++ build tools, then retry")
    if code:
        for stream in ("stdout", "stderr"):
            if detail := "\n".join(str(output.get(stream, "")).splitlines()[-24:]):
                log(detail)
        raise FishAudioInstallError(f"{label} failed ({code}). See the install log.")
    return str(output.get("stdout", ""))


def _msvc(work: Path, env: dict[str, str], log: LogFn, tick: Callable[[], None]) -> dict[str, str]:
    programs = Path(env.get("ProgramFiles(x86)", r"C:\Program Files (x86)"))
    vswhere = programs / "Microsoft Visual Studio" / "Installer" / "vswhere.exe"

    def vcvars() -> Path | None:
        if not vswhere.is_file():
            return None
        result = run([
            str(vswhere), "-utf8", "-latest", "-products", "*", "-version", "[17.0,18.0)",
            "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath",
        ], work, env, log, tick, "Looking for Visual Studio 2022 C++ tools").strip()
        script = Path(result) / "VC" / "Auxiliary" / "Build" / "vcvars64.bat"
        return script if result and script.is_file() else None

    script = vcvars()
    if script is None:
        installer = work / "vs_buildtools.exe"
        log("Downloading Microsoft's Visual Studio 2022 Build Tools installer")
        with requests.get("https://aka.ms/vs/17/release/vs_buildtools.exe", stream=True, timeout=(15, 30)) as response:
            response.raise_for_status()
            with installer.open("wb") as handle:
                for chunk in response.iter_content(chunk_size=1024 * 1024):
                    tick()
                    handle.write(chunk)
        env["OFFLOADMQ_VS_INSTALLER"] = str(installer)
        powershell = Path(env.get("SystemRoot", r"C:\Windows")) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        run([str(powershell), "-NoProfile", "-NonInteractive", "-Command",
             "$ErrorActionPreference='Stop'; $exe=$env:OFFLOADMQ_VS_INSTALLER; "
             "$sig=Get-AuthenticodeSignature -LiteralPath $exe; "
             "if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'CN=Microsoft Corporation(?:,|$)') "
             "{ throw 'Invalid Microsoft installer signature' }; "
             "$p=Start-Process -FilePath $exe -Verb RunAs -Wait -PassThru -ArgumentList "
             "'--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'; "
             "exit $p.ExitCode"], work, env, log, tick,
            "Installing system C++ build tools (Windows may request administrator approval)", reboot_code=True)
        script = vcvars()
        if script is None:
            raise FishAudioInstallError("The Visual Studio installer did not provide the C++ tools")
    batch = work / "msvc-env.cmd"
    batch.write_text(f'@echo off\nchcp 65001 >nul\ncall "{script}" >nul\nif errorlevel 1 exit /b 1\nset\n', encoding="utf-8")
    result = run([env.get("COMSPEC", "cmd.exe"), "/d", "/c", str(batch)],
                 work, env, log, tick, "Loading the 64-bit MSVC build environment")
    loaded = {}
    for line in result.splitlines():
        key, sep, value = line.partition("=")
        if sep and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_()]*", key):
            loaded[key.upper()] = value
    if not loaded.get("INCLUDE") or not loaded.get("LIB"):
        raise FishAudioInstallError("MSVC did not provide the C++ and Windows SDK search paths")
    loaded.update({
        "GIT_TERMINAL_PROMPT": "0", "GIT_CONFIG_COUNT": "1",
        "GIT_CONFIG_KEY_0": "core.autocrlf", "GIT_CONFIG_VALUE_0": "false",
    })
    return loaded


def prepare(config: rt.Config, work: Path, log: LogFn, tick: Callable[[], None]) -> tuple[str, str, list[str], dict[str, str]]:
    tools = rt.runtime_root() / "tools"
    env = _msvc(work, {key.upper(): value for key, value in os.environ.items()}, log, tick)
    git = find_tool("git", "Git/cmd/git.exe", "Programs/Git/cmd/git.exe")
    if not git:
        git = _portable(tools / "git-2.53.0", "cmd/git.exe", (GIT,), False, log, tick)
    cmake = _portable(tools / "cmake-3.31.12", "bin/cmake.exe", (CMAKE,), True, log, tick)
    ninja = _portable(tools / "ninja-1.13.2", "ninja.exe", (NINJA,), False, log, tick)
    env["PATH"] = os.pathsep.join((str(Path(git).parent), env.get("PATH", "")))
    flags = ["-G", "Ninja", f"-DCMAKE_MAKE_PROGRAM={Path(ninja).as_posix()}", "-DCMAKE_BUILD_TYPE=Release"]
    if config.backend == "cuda":
        cuda = rt.cuda_toolkit()
        if cuda is None:
            cuda = Path(_portable(rt.managed_cuda(), "bin/nvcc.exe", CUDA_PACKAGES, True, log, tick)).parent.parent
        env["CUDA_PATH"] = str(cuda)
        env["PATH"] = os.pathsep.join((str(cuda / "bin"), env["PATH"]))
        flags.extend(("-DS2_CUDA=ON", "-DCMAKE_CUDA_ARCHITECTURES=native",
                      f"-DCMAKE_CUDA_COMPILER={(cuda / 'bin/nvcc.exe').as_posix()}",
                      f"-DCUDAToolkit_ROOT={cuda.as_posix()}"))
    elif config.backend == "vulkan":
        sdk = Path(env.get("VULKAN_SDK") or tools / "vulkan-1.4.350.0")
        if not (sdk / "Bin" / "glslc.exe").is_file():
            sdk = tools / "vulkan-1.4.350.0"
            installer = work / VULKAN.url.rsplit("/", 1)[-1]
            VULKAN.fetch(installer, log, tick)
            run([str(installer), "--root", str(sdk), "--accept-licenses", "--default-answer",
                 "--confirm-command", "install", "copy_only=1"], work, env, log, tick, "Installing the Vulkan SDK")
        if not (sdk / "Bin" / "glslc.exe").is_file():
            raise FishAudioInstallError("The Vulkan SDK did not provide glslc")
        env["VULKAN_SDK"] = str(sdk)
        flags.append("-DS2_VULKAN=ON")
    return git, cmake, flags, env
