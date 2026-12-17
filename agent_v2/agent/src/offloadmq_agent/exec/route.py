"""Route capability strings to executor callables."""
from __future__ import annotations

from collections.abc import Callable
from pathlib import Path
from typing import Any

from offloadmq_agent.transport_exec import AgentTransport
from offloadmq_agent.wire import TaskId

ExecutorFn = Callable[..., bool]


def route_executor(cap: str) -> ExecutorFn | None:
    if cap.startswith("llm."):
        return None  # handled by native async llm executor

    if cap.startswith("llm-runtime."):
        from offloadmq_agent.exec.llm_runtime import execute_llm_runtime

        return execute_llm_runtime

    if cap.startswith("docker."):
        from offloadmq_agent.exec.docker import execute_docker_run

        return execute_docker_run

    if cap.startswith("imggen."):
        from offloadmq_agent.exec.imggen import execute_imggen_comfyui

        return execute_imggen_comfyui

    # image_resize takes no sub-name: there is one implementation (Pillow) and the
    # variation lives in the extended attributes instead.
    if cap == "image_resize":
        from offloadmq_agent.exec.image_resize import execute_image_resize

        return execute_image_resize

    if cap.startswith("img-utils."):
        from offloadmq_agent.exec.imgutils import execute_imgutils_comfyui

        return execute_imgutils_comfyui

    if cap == "world.sharp":
        from offloadmq_agent.exec.world.sharp import execute_world_sharp

        return execute_world_sharp

    if cap == "world.pano360":
        from offloadmq_agent.exec.world.pano360 import execute_world_pano360

        return execute_world_pano360

    if cap == "world.mirror":
        from offloadmq_agent.exec.world.mirror import execute_world_mirror

        return execute_world_mirror

    if cap.startswith("world."):
        from offloadmq_agent.exec.world import execute_world_splat

        return execute_world_splat

    if cap.startswith("txt2music."):
        from offloadmq_agent.exec.musicgen import execute_musicgen_comfyui

        return execute_musicgen_comfyui

    # Before the generic onnx. branch: bgremove uploads images to an output bucket.
    if cap.startswith("onnx.bgremove."):
        from offloadmq_agent.exec.bgremove import execute_bgremove

        return execute_bgremove

    if cap.startswith("onnx."):
        from offloadmq_agent.exec.onnx import execute_onnx

        return execute_onnx

    if cap.startswith("custom."):
        from offloadmq_agent.exec.custom import execute_custom_cap

        return execute_custom_cap

    if cap.startswith("shell."):
        from offloadmq_agent.exec.shell.executor import execute_shell_job

        return execute_shell_job

    if cap.startswith("slavemode."):
        from offloadmq_agent.exec.slavemode import execute_slavemode

        return execute_slavemode

    if cap == "tts.fishaudios2":
        from offloadmq_agent.exec.fishaudios2 import execute_fishaudios2

        return execute_fishaudios2

    return {
        "debug.echo": None,
        "shellcmd.bash": _shellcmd,
        "tts.kokoro": _tts,
    }.get(cap)


def _shellcmd(
    transport: AgentTransport,
    task_id: TaskId,
    capability: str,
    payload: dict[str, Any],
    data: Path,
    job_timeout: int = 600,
) -> bool:
    from offloadmq_agent.exec.shellcmd import execute_shellcmd_bash

    return execute_shellcmd_bash(
        transport, task_id, capability, payload, data, job_timeout=job_timeout
    )


def _tts(
    transport: AgentTransport,
    task_id: TaskId,
    capability: str,
    payload: dict[str, Any],
    data: Path,
    job_timeout: int = 600,
) -> bool:
    from offloadmq_agent.exec.tts import execute_kokoro_tts

    return execute_kokoro_tts(
        transport, task_id, capability, payload, data, job_timeout=job_timeout
    )
