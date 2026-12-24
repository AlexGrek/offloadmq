"""Per-capability details pushed to the server after the capability list.

The server stores the documents opaquely and returns them to clients
(``POST /api/capabilities/details``). Format: docs/capability-details.md.
"""
from __future__ import annotations

import logging
from typing import Any, Callable

logger = logging.getLogger(__name__)


def base_capability(cap: str) -> str:
    """``"tts.kokoro[a;b]"`` -> ``"tts.kokoro"``."""
    return cap.split("[", 1)[0]


def capability_attrs(cap: str) -> list[str]:
    """``"tts.kokoro[a;b]"`` -> ``["a", "b"]``."""
    _, sep, rest = cap.partition("[")
    return [a for a in rest.rstrip("]").split(";") if a] if sep else []

# Sampler knobs with known bounds (mirrors OAI's WORKFLOW_PARAM_LIMITS).
_KNOB_BOUNDS: dict[str, tuple[float, float]] = {
    "steps": (1, 150),
    "cfg": (0, 30),
    "denoise": (0, 1),
    "temperature": (0, 2),
}

# Knobs that are inputs, not tunable defaults (a seed default is meaningless; size is set by the client).
_SKIP_KNOBS = {"seed", "width", "height"}

# Capability prefix -> workflows sub-namespace (None = flat imggen layout).
_COMFY_NAMESPACES: dict[str, str | None] = {
    "imggen": None,
    "txt2music": "txt2music",
    "img-utils": "img-utils",
}


def _input(kind: dict[str, Any], default: Any = None, description: str = "") -> dict[str, Any]:
    field: dict[str, Any] = {"type": "input", "input": kind}
    if default is not None:
        field["default"] = default
    if description:
        field["description"] = description
    return field


def _comfy_details(prefix: str, name: str) -> dict[str, Any] | None:
    from offloadmq_agent.comfy_workflows import is_wire
    from offloadmq_agent.exec.imggen.workflow import list_task_types, load_workflow_template

    namespace = _COMFY_NAMESPACES[prefix]
    fields: dict[str, Any] = {}
    for task_type in list_task_types(name, namespace):
        try:
            graph, param_map = load_workflow_template(name, task_type, namespace)
        except (OSError, ValueError):
            continue
        for knob, targets in param_map.items():
            if not targets or knob in _SKIP_KNOBS:
                continue
            node_id, input_name = targets[0]
            value = graph.get(str(node_id), {}).get("inputs", {}).get(input_name)
            # Only literal numbers make useful defaults; prompts/images/wires don't.
            if is_wire(value) or isinstance(value, bool) or not isinstance(value, (int, float)):
                continue
            bounds = _KNOB_BOUNDS.get(knob)
            kind: dict[str, Any] = (
                {"kind": "numericBounded", "min": bounds[0], "max": bounds[1]}
                if bounds
                else {"kind": "numeric"}
            )
            fields[f"{task_type}.{knob}"] = _input(kind, value, "Workflow default")
    return {"fields": fields} if fields else None


def _fishaudios2_details() -> dict[str, Any]:
    from offloadmq_agent.exec import fishaudios2_runtime as rt
    from offloadmq_agent.exec.fishaudios2 import GENERATION_OPTIONS

    fields: dict[str, Any] = {
        "voice": _input({"kind": "choices", "variants": rt.voices()}, rt.DEFAULT_VOICE, "Saved voice"),
    }
    for name, kind, low, high, default, desc in GENERATION_OPTIONS:
        if kind == "bool":
            spec: dict[str, Any] = {"kind": "choices", "variants": [True, False]}
        else:
            spec = {"kind": "numericBounded", "min": low, "max": 1024 if high is None else high}
        fields[name] = _input(spec, default, desc)
    return {"fields": fields}


def _kokoro_details(cap: str) -> dict[str, Any]:
    voices = capability_attrs(cap)
    spec: dict[str, Any] = (
        {"kind": "choices", "variants": voices} if voices else {"kind": "string"}
    )
    return {"fields": {"voice": _input(spec, "af_heart", "Kokoro voice")}}


def _details_for(cap: str) -> dict[str, Any] | None:
    base = base_capability(cap)
    prefix, _, name = base.partition(".")
    if prefix in _COMFY_NAMESPACES and name:
        return _comfy_details(prefix, name)
    if base == "tts.fishaudios2":
        return _fishaudios2_details()
    if base == "tts.kokoro":
        return _kokoro_details(cap)
    return None


def collect_capability_details(
    caps: list[str], log_fn: Callable[[str], None] | None = None
) -> dict[str, Any]:
    """Build ``{base_cap: details}`` for the caps that have a producer.

    A failing producer is logged and skipped — details never block the cap push.
    """
    out: dict[str, Any] = {}
    for cap in caps:
        try:
            details = _details_for(cap)
        except Exception as exc:  # noqa: BLE001
            (log_fn or logger.warning)(f"[caps] details for {cap} failed: {exc}")
            continue
        if details is not None:
            out[base_capability(cap)] = details
    return out
