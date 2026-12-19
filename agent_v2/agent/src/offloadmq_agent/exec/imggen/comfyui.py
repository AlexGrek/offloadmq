"""Low-level ComfyUI HTTP client.

Covers all direct calls to the ComfyUI REST API:
  POST /upload/image  — stage input files
  POST /prompt        — queue a workflow graph
  GET  /history/{id}  — poll for completion
  POST /api/jobs/{id}/cancel — cancel a queued or running prompt
  GET  /view          — download output files
"""

import json
import logging
import re
import time
from pathlib import Path
from typing import Any
from urllib.parse import quote

import requests

from offloadmq_agent.settings_util import load_agent_settings as load_config
from offloadmq_agent.wire import TaskId
from offloadmq_agent.transport_exec import AgentTransport
from offloadmq_agent.exec.reporting import TaskCancelled, report_progress

logger = logging.getLogger("agent")

_COMFYUI_DEFAULT_URL = "http://127.0.0.1:8188"
_POLL_INTERVAL_SEC = 2
_PROGRESS_REPORT_EVERY = 5
_CANCEL_REQUEST_TIMEOUT_SEC = 5


def comfyui_url() -> str:
    """Return the ComfyUI base URL from config, falling back to the default."""
    return load_config().get("comfyui_url") or _COMFYUI_DEFAULT_URL


def upload_image(local_path: Path) -> str:
    """Upload a local image to ComfyUI's input directory. Returns the filename ComfyUI assigned."""
    with open(local_path, "rb") as f:
        r = requests.post(
            f"{comfyui_url()}/upload/image",
            files={"image": (local_path.name, f, "image/png")},
            timeout=60,
        )
    r.raise_for_status()
    return str(r.json()["name"])


def run_prompt(
    workflow_graph: dict[str, Any],
    transport: AgentTransport,
    task_id: TaskId,
    job_timeout: int,
    *,
    queued_message: str = "Queued",
    queued_stage: str = "queued",
) -> tuple[dict[str, Any], str]:
    """Submit and poll one prompt, cleaning it up if the task stops waiting."""
    base_url = comfyui_url().rstrip("/")
    prompt_id = _queue_prompt(base_url, workflow_graph, transport, task_id)
    try:
        # Cancellation can arrive while POST /prompt is in flight, before polling starts.
        report_progress(transport, f"{queued_message} as prompt_id={prompt_id}", queued_stage, task_id)
        entry = _wait_for_completion(base_url, prompt_id, transport, task_id, job_timeout)
    except (TaskCancelled, TimeoutError):
        _cancel_prompt(base_url, prompt_id)
        raise
    return entry, prompt_id


def _queue_prompt(
    base_url: str,
    workflow_graph: dict[str, Any],
    transport: AgentTransport,
    task_id: TaskId,
) -> str:
    body = {"prompt": workflow_graph}
    url = f"{base_url}/prompt"
    request_log = json.dumps(body, indent=2, default=str)
    logger.info("POST %s — request body:\n%s", url, request_log)
    report_progress(
        transport,
        log=f"ComfyUI request (POST {url}):\n{request_log}",
        stage="queued",
        task_id=task_id,
    )
    r = requests.post(url, json=body, timeout=30)
    r.raise_for_status()
    prompt_id: str = str(r.json().get("prompt_id") or "")
    if not prompt_id:
        raise ValueError(f"ComfyUI did not return a prompt_id: {r.json()}")
    return prompt_id


def _wait_for_completion(
    base_url: str,
    prompt_id: str,
    transport: AgentTransport,
    task_id: TaskId,
    job_timeout: int,
) -> dict[str, Any]:
    url = f"{base_url}/history/{quote(prompt_id, safe='')}"
    is_cancelled = getattr(transport, "is_cancelled", lambda: False)
    max_attempts = max(1, job_timeout // _POLL_INTERVAL_SEC)
    for attempt in range(max_attempts):
        if is_cancelled():
            raise TaskCancelled()
        try:
            r = requests.get(url, timeout=10)
        finally:
            if is_cancelled():
                raise TaskCancelled()
        r.raise_for_status()
        history = r.json()
        if prompt_id in history:
            entry = history[prompt_id]
            status = entry.get("status", {})
            if status.get("status_str") == "error":
                # Extract the execution_error message if present
                messages = status.get("messages", [])
                error_detail = next(
                    (m[1] for m in messages if isinstance(m, (list, tuple)) and m[0] == "execution_error"),
                    None,
                )
                if error_detail:
                    node_type = error_detail.get("node_type", "unknown node")
                    exception_message = error_detail.get("exception_message", "unknown error")
                    raise RuntimeError(
                        f"ComfyUI execution failed in {node_type}: {exception_message}"
                    )
                raise RuntimeError("ComfyUI execution failed (no error details returned)")
            n_outputs = len(entry.get("outputs", {}))
            completion_log = (
                f"ComfyUI job {prompt_id} finished after {attempt + 1} poll(s): "
                f"status_str={status.get('status_str')!r}, completed={status.get('completed')}, "
                f"{n_outputs} output node(s)"
            )
            logger.info(completion_log)
            report_progress(transport, log=completion_log, stage="collecting", task_id=task_id)
            result: dict[str, Any] = entry
            return result

        # Keep progress updates for transports that detect cancellation through HTTP 499.
        if attempt % _PROGRESS_REPORT_EVERY == 0:
            report_progress(transport, log=None, stage="running", task_id=task_id)

        time.sleep(_POLL_INTERVAL_SEC)
    if is_cancelled():
        raise TaskCancelled()
    raise TimeoutError(
        f"ComfyUI job {prompt_id} did not complete within {job_timeout}s "
        f"({max_attempts} polls at {_POLL_INTERVAL_SEC}s)"
    )


def _cancel_prompt(base_url: str, prompt_id: str) -> None:
    """Best-effort cancellation of this prompt alone."""
    timeout = _CANCEL_REQUEST_TIMEOUT_SEC
    try:
        response = requests.post(f"{base_url}/api/jobs/{quote(prompt_id, safe='')}/cancel", timeout=timeout)
        if response.status_code not in (404, 405):
            response.raise_for_status()
            return

        # Delete first, then look for a prompt that raced from pending to running.
        response = requests.post(f"{base_url}/queue", json={"delete": [prompt_id]}, timeout=timeout)
        response.raise_for_status()
        response = requests.get(f"{base_url}/queue", timeout=timeout)
        response.raise_for_status()
        if not any(item[1] == prompt_id for item in response.json()["queue_running"]):
            return

        # Before 0.3.57 /interrupt ignored the prompt ID and interrupted globally.
        response = requests.get(f"{base_url}/system_stats", timeout=timeout)
        response.raise_for_status()
        version = response.json()["system"]["comfyui_version"]
        match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:\+.+)?", str(version))
        if match is None or tuple(map(int, match.groups())) < (0, 3, 57):
            logger.warning("Cannot interrupt ComfyUI prompt %s by ID on version %s", prompt_id, version)
            return
        response = requests.post(f"{base_url}/interrupt", json={"prompt_id": prompt_id}, timeout=timeout)
        response.raise_for_status()
    except (requests.RequestException, KeyError, IndexError, TypeError) as exc:
        logger.warning("Could not cancel ComfyUI prompt %s: %s", prompt_id, exc)


def download_file(filename: str, subfolder: str, file_type: str) -> tuple[bytes, str]:
    """Download a file from ComfyUI /view. Returns (content_bytes, content_type)."""
    params = {"filename": filename, "type": file_type}
    if subfolder:
        params["subfolder"] = subfolder
    r = requests.get(f"{comfyui_url()}/view", params=params, timeout=120)
    r.raise_for_status()
    return r.content, r.headers.get("Content-Type", "application/octet-stream")
