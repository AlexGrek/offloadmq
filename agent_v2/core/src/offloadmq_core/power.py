"""Power-source detection on Windows and macOS."""
from __future__ import annotations

import ctypes
import re
import shutil
import subprocess
import sys

_SOURCE_RE = re.compile(r"Now drawing from '([^']+)'")


class _SystemPowerStatus(ctypes.Structure):
    _fields_ = [
        ("ac_line_status", ctypes.c_uint8),
        ("battery_flag", ctypes.c_uint8),
        ("battery_life_percent", ctypes.c_uint8),
        ("system_status_flag", ctypes.c_uint8),
        ("battery_life_time", ctypes.c_uint32),
        ("battery_full_life_time", ctypes.c_uint32),
    ]


def available() -> bool:
    return sys.platform == "win32" or (
        sys.platform == "darwin" and shutil.which("pmset") is not None
    )


def _windows_on_battery() -> bool | None:
    if sys.platform != "win32":
        return None
    status = _SystemPowerStatus()
    try:
        get_status = ctypes.WinDLL("kernel32").GetSystemPowerStatus
        get_status.argtypes = [ctypes.POINTER(_SystemPowerStatus)]
        get_status.restype = ctypes.c_int
        if not get_status(ctypes.byref(status)):
            return None
    except (AttributeError, OSError):
        return None
    if status.ac_line_status == 1 or status.battery_flag == 128:
        return False
    if status.ac_line_status == 0:
        return True
    return None


def parse_pmset(output: str) -> bool | None:
    """``pmset -g ps`` output → True on battery, False on AC/UPS, None if unrecognised."""
    match = _SOURCE_RE.search(output)
    if match is None:
        return None
    return match.group(1) == "Battery Power"


def on_battery() -> bool | None:
    """True on battery, False on external power, None when unknown or unsupported."""
    if sys.platform == "win32":
        return _windows_on_battery()
    if not available():
        return None
    try:
        proc = subprocess.run(
            ["pmset", "-g", "ps"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return parse_pmset(proc.stdout)
