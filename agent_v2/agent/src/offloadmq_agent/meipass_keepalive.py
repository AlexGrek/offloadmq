"""Keep a onefile build's extraction dir alive on macOS.

PyInstaller onefile extracts into ``$TMPDIR/_MEIxxxx`` (``/var/folders/…/T``),
and macOS deletes files there that haven't been accessed for ~3 days. A
long-running agent then loses certifi's ``cacert.pem``, the UI's frontend
assets and any not-yet-loaded extension module. ``--runtime-tmpdir`` can't
move it: the bootloader doesn't expand ``~``/``$HOME``, so there is no per-user
path to give it. Refreshing every file's timestamps well inside the window
keeps the cleanup away.
"""
from __future__ import annotations

import logging
import os
import sys
import threading
import time

logger = logging.getLogger(__name__)

INTERVAL_SECONDS = 6 * 3600


def touch_tree(root: str) -> None:
    for dirpath, _dirnames, filenames in os.walk(root):
        for name in (".", *filenames):
            try:
                os.utime(os.path.join(dirpath, name), follow_symlinks=False)
            except OSError as exc:
                logger.debug("keepalive: %s: %s", name, exc)


def _loop(root: str) -> None:
    while True:
        time.sleep(INTERVAL_SECONDS)
        touch_tree(root)


def start() -> None:
    root = getattr(sys, "_MEIPASS", None)
    if sys.platform != "darwin" or not getattr(sys, "frozen", False) or not root:
        return
    threading.Thread(target=_loop, args=(root,), name="meipass-keepalive", daemon=True).start()
