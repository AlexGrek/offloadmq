"""Workflow template loading and parameter injection.

Handles discovering the workflows directory, loading JSON templates,
and building the injected graph ready for ComfyUI submission.
"""

import copy
import json
import os
import random
import re
from pathlib import Path
from typing import Any

from PIL import Image, ImageOps

from offloadmq_agent.comfy_workflows import validate_graph

from .comfyui import upload_image

_SAFE_NAME_RE = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._-]*$')


def _safe_path_component(value: str, field: str) -> str:
    """Reject values that could escape the workflows directory."""
    if not _SAFE_NAME_RE.match(value):
        raise ValueError(
            f"Invalid {field} '{value}': only alphanumerics, hyphens, underscores, and dots are allowed"
        )
    return value


def _find_workflows_dir() -> Path:
    """Locate the workflows directory, persisting across PyInstaller rebuilds.

    Priority:
    1. Environment variable OFFLOAD_WORKFLOWS_DIR
    2. ~/.offload-agent/workflows (persistent for packaged agents)
    3. CWD/workflows (explicit local setup)
    4. App structure (development fallback)
    """
    if env_dir := os.getenv("OFFLOAD_WORKFLOWS_DIR"):
        env_path = Path(env_dir)
        if env_path.is_dir():
            return env_path

    home_workflows = Path.home() / ".offload-agent" / "workflows"
    if home_workflows.is_dir():
        return home_workflows

    cwd_workflows = Path.cwd() / "workflows"
    if cwd_workflows.is_dir():
        return cwd_workflows

    # Development fallback: relative to source tree
    dev_workflows = Path(__file__).parent.parent.parent.parent / "workflows"
    if dev_workflows.is_dir():
        return dev_workflows

    # No workflows directory found anywhere — create the persistent home
    # directory so packaged (PyInstaller) builds don't fall back to the
    # ephemeral _MEIPASS temp directory.
    home_workflows.mkdir(parents=True, exist_ok=True)
    return home_workflows


WORKFLOWS_DIR = _find_workflows_dir()


def list_task_types(workflow_name: str, namespace: str | None = None) -> list[str]:
    """Task types installed for one workflow — the ``<task-type>.json`` stems.

    Mirrors what capability discovery advertises in brackets. Returns ``[]`` when
    the directory is missing or unreadable; callers treat that as "cannot resolve"
    and let ``load_workflow_template`` raise the descriptive error.
    """
    try:
        workflow_name = _safe_path_component(workflow_name, "workflow_name")
        if namespace:
            namespace = _safe_path_component(namespace, "namespace")
            base = WORKFLOWS_DIR / namespace / workflow_name
        else:
            base = WORKFLOWS_DIR / workflow_name
        return sorted(
            p.stem
            for p in base.glob("*.json")
            if not p.name.endswith(".params.json") and _SAFE_NAME_RE.match(p.stem)
        )
    except (ValueError, OSError):
        return []


def load_workflow_template(
    workflow_name: str,
    task_type: str,
    namespace: str | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Load the workflow graph and its parameter mapping for the given task type.

    If ``namespace`` is provided, the workflow is expected at
    ``<workflows_dir>/<namespace>/<workflow_name>/``.  Otherwise it falls back to
    the flat ``<workflows_dir>/<workflow_name>/`` layout used by imggen.

    Returns:
        (workflow_graph, param_map)
        param_map maps payload field names to lists of [node_id, input_name] pairs.
    """
    workflow_name = _safe_path_component(workflow_name, "workflow_name")
    task_type = _safe_path_component(task_type, "task_type")

    workflows_root = WORKFLOWS_DIR.resolve()
    if namespace:
        namespace = _safe_path_component(namespace, "namespace")
        base = (WORKFLOWS_DIR / namespace / workflow_name).resolve()
    else:
        base = (WORKFLOWS_DIR / workflow_name).resolve()
    graph_path = (base / f"{task_type}.json").resolve()
    params_path = (base / f"{task_type}.params.json").resolve()

    # Belt-and-suspenders: ensure resolved paths are still inside WORKFLOWS_DIR
    try:
        graph_path.relative_to(workflows_root)
        params_path.relative_to(workflows_root)
    except ValueError:
        raise ValueError(f"Resolved workflow path escapes workflows directory: {graph_path}")

    if not graph_path.exists():
        raise FileNotFoundError(
            f"No workflow template for '{workflow_name}/{task_type}' — expected {graph_path}"
        )
    if not params_path.exists():
        raise FileNotFoundError(
            f"No parameter map for '{workflow_name}/{task_type}' — expected {params_path}"
        )

    with open(graph_path) as f:
        graph = json.load(f)
    with open(params_path) as f:
        param_map = json.load(f)

    if param_map.get("input_mask"):
        validate_graph(graph)
    return graph, param_map


_KEEP_SENTINEL = "$keep"


def inject_params(graph: dict[str, Any], param_map: dict[str, Any], values: dict[str, Any]) -> dict[str, Any]:
    """Apply payload values into the workflow graph according to param_map.

    param_map format:
        { "prompt": [["6", "text"]], "width": [["5", "width"]], ... }

    Each entry is a list of [node_id, input_name] targets to write the value to.
    Fields absent from values are left at the template's default.

    Special cases:
    - targets = null in params.json  → field is always kept at workflow default,
      even if the client provides a value.
    - client sends value = null or "$keep" → skip injection for that field,
      preserving whatever the workflow template has.
    """
    graph = copy.deepcopy(graph)
    for field, targets in param_map.items():
        # null targets in params.json = permanently locked to workflow default
        if targets is None:
            continue
        if field not in values:
            continue
        value = values[field]
        # Client explicitly asked to keep workflow default
        if value is None or value == _KEEP_SENTINEL:
            continue
        for node_id, input_name in targets:
            if node_id in graph:
                graph[node_id]["inputs"][input_name] = value
    return graph


def build_injection_values(payload: dict[str, Any], task_type: str, data_path: Path) -> dict[str, Any]:
    """Flatten the normalised payload into a field → value dict ready for injection.

    File references (input_image, input_mask, face_swap) are uploaded to ComfyUI here and
    replaced with the filename ComfyUI assigned them.
    """
    values: dict[str, Any] = {}

    if prompt := payload.get("prompt"):
        values["prompt"] = prompt

    for key, val in (payload.get("secondary_prompts") or {}).items():
        # null / "$keep" passed through so inject_params can honour them
        values[key] = val

    if resolution := payload.get("resolution"):
        if w := resolution.get("width"):
            values["width"] = int(w)
        if h := resolution.get("height"):
            values["height"] = int(h)

    # Always inject a seed so the workflow graph is never identical to a previous
    # run.  ComfyUI returns empty outputs for fully-cached executions, which
    # causes "no output images".  A random seed breaks the cache when the
    # caller did not supply one.
    values["seed"] = int(payload["seed"]) if payload.get("seed") else random.randint(0, 2**32 - 1)

    if length := payload.get("length"):
        values["length"] = int(length)

    if upscale := payload.get("upscale"):
        values["upscale"] = float(upscale)

    paths: dict[str, Path] = {}
    for field in ("input_image", "input_mask", "face_swap"):
        filename = payload.get(field)
        if not filename:
            continue
        local_path = (data_path / filename).resolve()
        if not local_path.is_relative_to(data_path.resolve()) or not local_path.is_file():
            raise FileNotFoundError(
                f"File '{filename}' not found in task data directory (field: {field})"
            )
        paths[field] = local_path

    if "input_mask" in paths:
        source_path = paths.get("input_image")
        if source_path is None:
            raise ValueError("input_mask requires input_image")
        with Image.open(source_path) as source, Image.open(paths["input_mask"]) as mask:
            source_size = ImageOps.exif_transpose(source).size
            if mask.format != "PNG" or ImageOps.exif_transpose(mask).size != source_size:
                raise ValueError("input_mask must be a PNG with the same dimensions as input_image")
            if mask.convert("RGB").getchannel("R").getextrema()[1] == 0:
                raise ValueError("input_mask has no painted pixels")

    for field, local_path in paths.items():
        values[field] = upload_image(local_path)

    return values
