"""Fish Audio S2 runtime setup and diagnostics."""
from __future__ import annotations

from collections.abc import Callable
from typing import Any

from fastapi import APIRouter, HTTPException

from ui_server.protocol import OrchestratorAPI
from ui_server.schemas import FishAudioS2InstallPayload, FishAudioS2SettingsPayload


def build_router(orch: OrchestratorAPI) -> APIRouter:
    router = APIRouter(prefix="/fishaudios2")

    def guarded(fn: Callable[[], dict[str, Any]]) -> dict[str, Any]:
        try:
            return fn()
        except (RuntimeError, ValueError) as exc:
            raise HTTPException(status_code=409, detail=str(exc)) from exc

    @router.get("/status")
    def status() -> dict[str, Any]:
        return orch.get_fishaudios2_status()

    @router.post("/settings")
    def settings(payload: FishAudioS2SettingsPayload) -> dict[str, Any]:
        return guarded(lambda: orch.update_fishaudios2_settings(payload.model_dump(exclude_none=True)))

    @router.post("/install")
    def install(payload: FishAudioS2InstallPayload) -> dict[str, Any]:
        return guarded(lambda: orch.start_fishaudios2_install(payload.force))

    @router.post("/doctor")
    def doctor() -> dict[str, Any]:
        return guarded(orch.run_fishaudios2_doctor)

    @router.post("/repair")
    def repair() -> dict[str, Any]:
        return guarded(orch.start_fishaudios2_repair)

    @router.post("/uninstall")
    def uninstall() -> dict[str, Any]:
        return guarded(orch.start_fishaudios2_uninstall)

    @router.post("/cancel")
    def cancel() -> dict[str, Any]:
        return orch.cancel_fishaudios2_job()

    return router
