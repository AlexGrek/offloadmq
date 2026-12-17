"""Lightweight settings read for executors (no core dependency)."""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

SETTINGS_FILE = Path.home() / ".offloadmq-agent.json"


def load_agent_settings() -> dict[str, Any]:
    if not SETTINGS_FILE.exists():
        return {}
    try:
        data: dict[str, Any] = json.loads(SETTINGS_FILE.read_text(encoding="utf-8"))
        return data
    except (json.JSONDecodeError, UnicodeDecodeError, OSError):
        return {}
