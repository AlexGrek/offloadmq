"""Windows runtime and verified assets shared by the Fish Audio executor and installer."""
from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sys
import time
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass
from typing import Any

CAPABILITY = "tts.fishaudios2"
SOURCE_URL = "https://github.com/rodrigomatta/s2.cpp.git"
BUILD_VERSION = 2
SOURCE_REV = "2c33261938da1a41d713768b1b391b4d368d7d2c"
ASSET_URL = "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d"
LICENSE_URL = "https://huggingface.co/fishaudio/s2-pro/blob/main/LICENSE.md"
BACKENDS = ("cuda", "vulkan", "cpu")
DEFAULT_VOICE = "default"
VOICE_ID = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}", re.ASCII)


@dataclass(frozen=True)
class Asset:
    name: str
    size: int
    sha256: str

    def present(self, path: Path) -> bool:
        try:
            return path.is_file() and path.stat().st_size == self.size
        except OSError:
            return False


MODELS = {
    "q8_0": Asset("s2-pro-q8_0.gguf", 5630037088, "e2043182234786e7b975547d3bbcb23ff02e4ff684b82f7fa851287e4cb4f267"),
    "q6_k": Asset("s2-pro-q6_k.gguf", 4525266528, "84ac904172a2cadb84e8f7f14ea3f1acef0584987635e85f7207fd254eafa235"),
    "q4_k_m": Asset("s2-pro-q4_k_m.gguf", 3566165088, "83963e1b7cec980b41eb2163d617e2b6241bfd1564dd880e5b43fc4834807bd9"),
}
TOKENIZER = Asset("tokenizer.json", 12217872, "f24e08099d45a8adf3f52f5f0b03276e433bb9d689bb15fcbcc48ce58744588b")


def supported() -> bool:
    return sys.platform == "win32" and platform.machine().lower() in {"amd64", "x86_64"}


def runtime_root() -> Path:
    local = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")
    return local / "OffloadMQ" / "fishaudios2"


def managed_cuda() -> Path:
    return runtime_root() / "tools" / "cuda-12.8.1"


def cuda_toolkit() -> Path | None:
    if (managed_cuda() / "bin" / "nvcc.exe").is_file():
        return managed_cuda()
    if nvcc := shutil.which("nvcc"):
        return Path(nvcc).parent.parent
    if cuda := os.environ.get("CUDA_PATH"):
        path = Path(cuda)
        if (path / "bin" / "nvcc.exe").is_file():
            return path
    return None


def process_env(config: Config) -> dict[str, str]:
    env = dict(os.environ)
    if config.backend == "cuda" and (cuda := cuda_toolkit()):
        bin_dir = cuda / "bin"
        env["PATH"] = os.pathsep.join((str(bin_dir), str(bin_dir / "x64"), env.get("PATH", "")))
    return env


@dataclass(frozen=True)
class Config:
    backend: str
    quantization: str
    device: int
    gpu_layers: int
    codec_cpu: bool

    @classmethod
    def from_settings(cls, settings: Mapping[str, Any]) -> Config:
        backend = settings.get("fishaudios2_backend", "cuda")
        quant = settings.get("fishaudios2_quantization", "q8_0")
        device = settings.get("fishaudios2_device", 0)
        layers = settings.get("fishaudios2_gpu_layers", 0)
        codec_cpu = settings.get("fishaudios2_codec_cpu", False)
        if backend not in BACKENDS:
            raise ValueError("Fish Audio backend must be cuda, vulkan, or cpu")
        if not isinstance(quant, str) or quant not in MODELS:
            raise ValueError("Fish Audio quantization must be q8_0, q6_k, or q4_k_m")
        if type(device) is not int or not 0 <= device <= 255:
            raise ValueError("Fish Audio device index must be between 0 and 255")
        if type(layers) is not int or not 0 <= layers <= 36:
            raise ValueError("Fish Audio GPU layers must be between 0 and 36")
        if type(codec_cpu) is not bool:
            raise ValueError("Fish Audio codec CPU setting must be a boolean")
        return cls(backend, quant, device, layers, codec_cpu)

    @property
    def executable(self) -> Path:
        return runtime_root() / "bin" / f"s2-{self.backend}.exe"

    @property
    def build_stamp(self) -> Path:
        return self.executable.with_suffix(".json")

    @property
    def stamp(self) -> Path:
        return runtime_root() / "bin" / f"{self.backend}-{self.quantization}.json"

    @property
    def assets(self) -> tuple[Asset, Asset]:
        return MODELS[self.quantization], TOKENIZER

    def args(self) -> list[str]:
        if self.backend == "cpu":
            return ["--codec-cpu"]
        return [
            "--" + self.backend, str(self.device),
            "--gpu-layers", str(self.gpu_layers or -1),
            "--codec-cpu" if self.codec_cpu else "--codec-follow-backend",
        ]

    def qualification(self) -> dict[str, Any]:
        return {"revision": SOURCE_REV, "build": BUILD_VERSION, "args": self.args()}


def asset_path(asset: Asset) -> Path:
    return runtime_root() / "models" / asset.name


def executable_identity(executable: Path) -> list[int]:
    stat = executable.stat()
    return [stat.st_size, stat.st_mtime_ns]


def build_metadata(config: Config, executable: Path | None = None) -> dict[str, Any]:
    return {"revision": SOURCE_REV, "build": BUILD_VERSION,
            "executable": executable_identity(executable or config.executable)}


def built(config: Config) -> bool:
    try:
        expected = build_metadata(config)
        return (
            expected["executable"][0] > 0
            and json.loads(config.build_stamp.read_text(encoding="utf-8")) == expected
        )
    except (OSError, ValueError):
        return False


def qualified(config: Config) -> bool:
    try:
        return built(config) and json.loads(config.stamp.read_text(encoding="utf-8")) == {
            "config": config.qualification(), "executable": executable_identity(config.executable),
        }
    except (OSError, ValueError):
        return False


def voices() -> list[str]:
    directory = runtime_root() / "voices"
    return [DEFAULT_VOICE, *sorted(
        path.stem for path in directory.glob("*.s2voice")
        if path.suffix == ".s2voice" and VOICE_ID.fullmatch(path.stem)
        and path.stem != DEFAULT_VOICE and path.is_file() and not path.is_symlink()
    )]


def status(settings: Mapping[str, Any]) -> dict[str, Any]:
    result: dict[str, Any] = {
        "supported": supported(), "ready": False, "installed": False, "dir": str(runtime_root()),
        "license_accepted": settings.get("fishaudios2_license_accepted") is True,
        "download_bytes": 0, "voices": [],
    }
    if not result["supported"]:
        return {**result, "summary": "Fish Audio S2 requires Windows x64"}
    try:
        config = Config.from_settings(settings)
    except ValueError as exc:
        return {**result, "summary": str(exc)}
    missing = [asset for asset in config.assets if not asset.present(asset_path(asset))]
    result["download_bytes"] = sum(asset.size for asset in missing)
    result["installed"] = any((runtime_root() / "bin").glob("s2-*.exe")) or any(
        (runtime_root() / "models").glob("*.gguf")
    )
    if not result["license_accepted"]:
        return {**result, "summary": "Accept the Fish Audio Research License to install"}
    if missing or not qualified(config):
        return {**result, "summary": "Install or verify the selected Fish Audio runtime"}
    return {**result, "ready": True, "voices": voices(),
            "summary": f"s2.cpp on {config.backend.upper()} · {config.quantization.upper()}"}


@contextmanager
def runtime_lock(tick: Callable[[], None]) -> Iterator[None]:
    """Serialize native use and installation across CLI and GUI processes."""
    if sys.platform != "win32":
        raise RuntimeError("Fish Audio S2 requires Windows x64")
    import msvcrt

    root = runtime_root()
    root.mkdir(parents=True, exist_ok=True)
    with (root / "runtime.lock").open("a+b") as file:
        while True:
            tick()
            file.seek(0)
            try:
                msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError as exc:
                if exc.errno not in (errno.EACCES, errno.EAGAIN, errno.EDEADLK):
                    raise
                time.sleep(0.2)
            else:
                break
        try:
            yield
        finally:
            file.seek(0)
            msvcrt.locking(file.fileno(), msvcrt.LK_UNLCK, 1)
