"""Request/response payload models shared across the route modules."""
from __future__ import annotations

from typing import Any

from pydantic import BaseModel, Field


class SettingsPayload(BaseModel):
    server: str | None = None
    api_key: str | None = None
    display_name: str | None = None
    capabilities: list[str] | None = None
    custom_caps: list[str] | None = None
    max_concurrent: int | None = None
    autostart: bool | None = None
    webui_port: int | None = None
    comfyui_url: str | None = None
    comfyui_launch_on_startup: bool | None = None
    comfyui_restart_on_crash: bool | None = None
    comfyui_python: str | None = None
    comfyui_main_py: str | None = None
    comfyui_args: list[str] | None = None
    llm_runtime_enabled: bool | None = None
    llm_runtime_cache_limit: int | None = Field(default=None, ge=1)
    ollama_base_url: str | None = None
    kokoro_api_url: str | None = None
    kokoro_api_key: str | None = None
    rescan_interval_secs: int | None = None
    win_startup_enabled: bool | None = None
    mac_startup_enabled: bool | None = None
    keep_awake_enabled: bool | None = None
    pause_on_battery: bool | None = None
    auto_update_enabled: bool | None = None
    auto_update_interval_hours: int | None = None
    shell_workspace_root: str | None = None
    shell_restrict_workspace: bool | None = None


class CapabilityPolicyPayload(BaseModel):
    regular_disabled: list[str] = Field(default_factory=list)
    sensitive_allowed: list[str] = Field(default_factory=list)
    slavemode_allowed: list[str] = Field(default_factory=list)


class RescanPayload(BaseModel):
    restart_if_changed: bool = False


class RawConfigPayload(BaseModel):
    json_text: str = Field(alias="json")

    model_config = {"populate_by_name": True}


class CustomSavePayload(BaseModel):
    name: str
    yaml: str


class CustomDeletePayload(BaseModel):
    name: str


class ComfyUrlPayload(BaseModel):
    comfyui_url: str = ""


class ComfyLaunchPayload(BaseModel):
    """Agent-managed ComfyUI launch config; omitted fields are left unchanged."""

    comfyui_launch_on_startup: bool | None = None
    comfyui_restart_on_crash: bool | None = None
    comfyui_python: str | None = None
    comfyui_main_py: str | None = None
    comfyui_args: list[str] | None = None


class KokoroSettingsPayload(BaseModel):
    kokoro_api_url: str = ""
    kokoro_api_key: str = ""


class SharpSettingsPayload(BaseModel):
    # None = leave unchanged; "" = back to the default location.
    sharp_venv_dir: str | None = None
    sharp_models_dir: str | None = None
    sharp_torch_index: str | None = None


class SharpInstallPayload(BaseModel):
    force: bool = False


class SharpUninstallPayload(BaseModel):
    remove_models: bool = True


class BgRemoveSettingsPayload(BaseModel):
    # None = leave unchanged; onnx_models_dir "" = back to the default location.
    onnx_models_dir: str | None = None
    bgremove_device: str | None = None
    bgremove_threads: int | None = None
    bgremove_keep_loaded: bool | None = None


class BgRemoveInstallPayload(BaseModel):
    models: list[str] = []  # registry or short names; empty = birefnet-general
    force: bool = False


class BgRemoveUninstallPayload(BaseModel):
    models: list[str] = []  # empty = every background-removal model


class Pano360SettingsPayload(BaseModel):
    # None = leave unchanged; "" = auto-pick the model (or ComfyUI's own loras folder).
    pano360_unet: str | None = None
    pano360_clip_l: str | None = None
    pano360_t5: str | None = None
    pano360_vae: str | None = None
    pano360_lora_dir: str | None = None


class Pano360InstallPayload(BaseModel):
    force: bool = False


class MirrorSettingsPayload(BaseModel):
    # None = leave unchanged; "" = default directory.
    mirror_dir: str | None = None
    mirror_license_accepted: bool | None = None
    mirror_free_ollama: bool | None = None


class MirrorInstallPayload(BaseModel):
    force: bool = False


class MirrorUninstallPayload(BaseModel):
    remove_models: bool = True


class WorkflowAddPayload(BaseModel):
    workflow_name: str
    task_type: str
    namespace: str = ""
    graph_json: str


class WorkflowDeletePayload(BaseModel):
    workflow_name: str
    namespace: str = ""


class WorkflowMovePayload(BaseModel):
    """Shared by rename and duplicate — both relocate a workflow directory."""

    workflow_name: str
    namespace: str = ""
    new_workflow_name: str
    new_namespace: str = ""
class WorkflowImportPayload(BaseModel):
    bundle: dict[str, Any]
    # Blank/None keep the name / namespace recorded in the bundle.
    name: str = ""
    namespace: str | None = None
    overwrite: bool = False


class ParamMapPayload(BaseModel):
    workflow_name: str
    task_type: str
    namespace: str = ""
    param_map_json: str


class ParamMapSavePayload(BaseModel):
    workflow_name: str
    task_type: str
    namespace: str = ""
    params: dict[str, Any]


def dump(model: BaseModel) -> dict[str, Any]:
    return model.model_dump(mode="json")


class FishAudioS2SettingsPayload(BaseModel):
    fishaudios2_license_accepted: bool | None = None
    fishaudios2_backend: str | None = None
    fishaudios2_quantization: str | None = None
    fishaudios2_device: int | None = None
    fishaudios2_gpu_layers: int | None = None
    fishaudios2_codec_cpu: bool | None = None


class FishAudioS2InstallPayload(BaseModel):
    force: bool = False
