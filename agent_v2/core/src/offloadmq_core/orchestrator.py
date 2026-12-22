"""Orchestrator — the single object both CLI and GUI drive.

Design contract
---------------

The orchestrator's job is to keep the agent *always connected*. Once
``start()`` is called, the only thing that should stop the agent talking to the
server is ``stop()``. Anything else — DNS hiccups, expired tokens, the server
restarting, the API key being rotated server-side — is a transient condition
that the supervisor recovers from with exponential backoff.

Every failure along the way (connection, auth, registration, poll, resolve,
executor crash, …) is recorded in an in-memory :class:`ErrorPool` with a
severity. The moment the supervisor secures a fresh authenticated session, the
pool is flushed to the server's ``/private/agent/logs`` endpoint, so an
operator looking at the management UI can see *why* the agent was offline
without having to SSH into the machine.
"""
from __future__ import annotations

import asyncio
import logging
import os
import random
import sys
import threading
import traceback
from pathlib import Path
from collections.abc import Callable
from typing import Any

from offloadmq_agent.cap_policy import classify_capabilities, compute_registration_caps
from offloadmq_agent.capabilities import detect_capabilities
from offloadmq_agent.client import OffloadMQClient, OffloadMQError
from offloadmq_agent.executor import find as find_executor
from offloadmq_agent.models import (
    AgentAuth,
    AgentRegistration,
    LogEntry,
    LogLevel,
    Task,
    TaskResult,
    TaskStatus,
)
from offloadmq_agent import comfy_control, self_update
from offloadmq_agent.slavemode_policy import ALL_SLAVEMODE_CAPS
from offloadmq_agent.systeminfo import calculate_tier, collect_system_info
from offloadmq_agent.transport_sync import SyncAgentTransport

from offloadmq_core.agent_log import AgentLogBuffer
from offloadmq_core.auto_update import AutoUpdater
from offloadmq_core.comfy_process import ComfyProcessManager, detect_desktop_install
from offloadmq_core.error_pool import ErrorPool, PendingLog, Severity
from offloadmq_core.executor_pool import ExecutorPool
from offloadmq_core.scan_state import ScanState
from offloadmq_core.sharp_install import SharpInstallJob, SharpInstallError
from offloadmq_core.install_job import InstallJob
from offloadmq_core import bgremove_install, fishaudios2_install, mirror_install, pano360_install, sharp_install
from offloadmq_core.settings import SETTINGS_FILE, Settings, load_settings, save_settings
from offloadmq_core.task_store import TaskRecord, TaskStore
from offloadmq_core.version import get_app_version

# UI-backed ops: custom caps / comfy / system-integration / updates. Imported
# here (not in ui_server.api) so ui-server never has to import core directly —
# see SKILL.md's dependency graph. Orchestrator just proxies into these.
from offloadmq_core import custom_caps_service, comfy_service, keep_awake, power, startup_mac, startup_win
from offloadmq_core.systemd_service import (
    install_systemd_unit,
    is_installed as systemd_is_installed,
    uninstall_systemd_unit,
)
from offloadmq_core.updater import check_for_update, download_update

logger = logging.getLogger(__name__)

_RESCAN_BURST_INTERVAL = 30   # seconds between rescans during startup burst
_RESCAN_BURST_DURATION = 300  # 5-minute burst window after start

# Reconnect backoff: 2 → 4 → 8 → … capped at 60s. Reset on a successful auth.
_RECONNECT_BACKOFF_BASE = 2.0
_RECONNECT_BACKOFF_CAP = 60.0

# Agent→server heartbeat cadence: a fresh random delay in [min, max] seconds is
# rolled before every beat, mirroring the server's own 60–90s heartbeat. The beat
# runs on the session event loop independently of job execution (jobs run on pool
# worker threads), so the agent keeps heartbeating even while busy with a task.
_WS_HEARTBEAT_MIN_SECS = 60.0
_WS_HEARTBEAT_MAX_SECS = 90.0

_POWER_POLL_SECS = 5.0
_PAUSED_MESSAGE = "paused (on battery)"


class _SessionEnded(Exception):
    """Raised internally to signal the current session must restart.

    The exception carries a hint on whether saved credentials should be
    discarded (forcing a fresh ``register`` call) before reconnecting.
    """

    def __init__(self, message: str, *, reregister: bool = False) -> None:
        super().__init__(message)
        self.reregister = reregister


class Orchestrator:
    # Fields that, when changed while online, require pushing fresh info to the server.
    _SERVER_FACING = {
        "capabilities",
        "custom_caps",
        "display_name",
        "max_concurrent",
        "regular_disabled_caps",
        "sensitive_allowed_caps",
        "llm_runtime_enabled",
        "slavemode_allowed_caps",
    }
    # Fields that require a full re-registration when changed while running.
    _CONNECTION_FIELDS = {"server", "api_key"}
    # Settings that change what capability detection finds: a change needs a
    # fresh scan before the push, not a push of the previous scan's result.
    _DETECTION_FIELDS = {
        "capabilities",
        "custom_caps",
        "comfyui_url",
        "ollama_base_url",
        "kokoro_api_url",
        "kokoro_api_key",
        "onnx_models_dir",
        "fishaudios2_license_accepted",
        "fishaudios2_backend",
        "fishaudios2_quantization",
        "fishaudios2_device",
        "fishaudios2_gpu_layers",
        "fishaudios2_codec_cpu",
    }

    def __init__(self, settings_path: Path = SETTINGS_FILE) -> None:
        self._settings_path = settings_path
        self._settings = load_settings(settings_path)
        self._store = TaskStore()
        self._lock = threading.Lock()
        self._logs = AgentLogBuffer()
        self._scan = ScanState()
        self._sharp_job = SharpInstallJob()
        self._bgremove_job = bgremove_install.BgRemoveInstallJob()
        self._pano360_job = pano360_install.Pano360InstallJob()
        self._mirror_job = mirror_install.MirrorInstallJob()
        self._fishaudios2_job = InstallJob("Fish Audio S2", fishaudios2_install.FishAudioInstallError)
        self._fishaudios2_lock = threading.Lock()
        self._errors = ErrorPool()

        self._pool: ExecutorPool | None = None
        self._client: OffloadMQClient | None = None
        self._sync_transport: SyncAgentTransport | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._poller: threading.Thread | None = None
        self._rescan_thread: threading.Thread | None = None
        self._stop = threading.Event()
        self._busy = threading.Event()
        self._running = False
        self._online = False
        self._status_message = "stopped"
        self._last_detected: list[str] = []
        self._skipped_rescans: int = 0
        self._rescan_guard = threading.Lock()
        # request_capability_refresh(): a request made while a refresh runs is
        # remembered and served by one more pass, never dropped.
        self._refresh_lock = threading.Lock()
        self._refresh_pending = False
        self._refresh_running = False
        # Results the server has not acknowledged yet, task id -> (capability,
        # result). A resolve that never lands leaves the server holding the
        # agent's capacity slot, so results are kept here and retried on every
        # heartbeat and reconnect until acknowledged, instead of being dropped.
        self._pending_resolves: dict[str, tuple[str, TaskResult]] = {}
        # Task ids whose resolve is on the wire right now, so a retry sweep and
        # the original send don't report the same result twice.
        self._resolving: set[str] = set()
        # Set once the auto-updater has claimed an idle moment to restart in:
        # pushed tasks are left alone from then on (see try_begin_drain).
        self._draining = False
        # On battery with pause_on_battery set: new pushed tasks are refused, and
        # once idle the session is closed and the supervisor holds off reconnecting.
        self._power_paused = False
        # Last keep-awake decision handed to ``keep_awake``; lets the power
        # monitor re-evaluate every tick without re-logging an unchanged state.
        self._keep_awake_applied: bool | None = None
        self._power_thread: threading.Thread | None = None
        self.auto_update = AutoUpdater(self)
        # Registered only where self-update can work, which is also what makes
        # slavemode.agent-update advertisable (see slavemode_policy).
        self_update.set_handler(
            None if self.auto_update.unsupported_reason()
            else self.auto_update.handle_remote_request
        )
        # Agent-managed local ComfyUI. Readiness / crash flips which imggen.*
        # etc. caps exist, so every transition triggers a rescan + push.
        self.comfy = ComfyProcessManager(
            get_settings=self.get_settings,
            log=self._log,
            report_error=self._record_error,
            on_change=self._trigger_rescan_async,
        )
        comfy_control.set_handler(self._comfy_remote_request)

    # ==================================================================
    # Local logging + error pool
    # ==================================================================

    def _log(self, msg: str) -> None:
        self._logs.append(msg)
        logger.info(msg)

    def _record_error(
        self,
        severity: Severity,
        text: str,
        *,
        exc: BaseException | None = None,
    ) -> None:
        """Stash an error for the server and surface it in the local log.

        If a client session is already authenticated, fire off the log
        immediately; otherwise it stays in the pool until reconnect.
        """
        full = text
        if exc is not None:
            # `exc` formatting is best-effort — we never want recording an
            # error to itself raise.
            try:
                tb = "".join(traceback.format_exception_only(type(exc), exc)).strip()
                full = f"{text}: {tb}" if text else tb
            except Exception:  # noqa: BLE001
                full = f"{text}: {exc!r}"
        self._logs.append(f"[{severity}] {full}")
        logger.log(
            logging.CRITICAL if severity == "CRITICAL"
            else logging.ERROR if severity == "ERROR"
            else logging.INFO,
            "%s",
            full,
        )
        self._errors.push(severity, full)
        # Opportunistic immediate flush when we're already online.
        loop = self._loop
        client = self._client
        if self._online and loop is not None and loop.is_running() and client is not None:
            asyncio.run_coroutine_threadsafe(self._flush_error_pool(client), loop)

    def _flush_error_pool_dropped_summary(self, dropped: int) -> PendingLog | None:
        if dropped <= 0:
            return None
        return PendingLog(
            severity="ERROR",
            text=f"error pool overflowed: {dropped} earlier entries dropped",
        )

    async def _flush_error_pool(self, client: OffloadMQClient) -> None:
        """Send everything in the pool. Items that fail to send go back."""
        items, dropped = self._errors.drain()
        if not items and dropped == 0:
            return
        summary = self._flush_error_pool_dropped_summary(dropped)
        to_send: list[PendingLog] = ([summary] if summary else []) + items

        settings = self.get_settings()
        agent_id = settings.agent_id or None
        agent_name = settings.display_name or None
        machine_fp: str | None = None
        try:
            sysinfo = collect_system_info()
            machine_fp = sysinfo.get("machineId") or None
        except Exception:  # noqa: BLE001
            machine_fp = None

        unsent: list[PendingLog] = []
        # Index by position (enumerate), not to_send.index(entry): PendingLog is
        # a plain @dataclass with structural equality, so two entries with the
        # same severity/text/timestamp would make .index() resolve to the first
        # match rather than the one that actually failed — resending an
        # already-delivered duplicate or dropping an unsent one.
        for idx, entry in enumerate(to_send):
            try:
                await client.submit_log(
                    entry.severity,
                    entry.render(),
                    agent_id=agent_id,
                    agent_name=agent_name,
                    machine_fingerprint=machine_fp,
                )
            except OffloadMQError as exc:
                logger.warning("log flush failed (will retry): %s", exc)
                # Whatever was not yet sent stays in the pool. Don't keep
                # retrying inside this call — the next successful op will
                # trigger another flush.
                unsent = to_send[idx:]
                break
            except Exception as exc:  # noqa: BLE001
                logger.warning("log flush hit unexpected error: %s", exc)
                unsent = to_send[idx:]
                break
        if unsent:
            self._errors.restore(unsent)

    # ==================================================================
    # Capability policy helpers
    # ==================================================================

    def _settings_as_policy_dict(self, settings: Settings) -> dict[str, Any]:
        return settings.model_dump()

    def _registration_caps(self, settings: Settings, detected: list[str]) -> list[str]:
        cfg = self._settings_as_policy_dict(settings)
        caps = compute_registration_caps(cfg, detected, self._log)
        policy_updates = {
            k: cfg[k]
            for k in (
                "regular_disabled_caps",
                "sensitive_allowed_caps",
                "slavemode_allowed_caps",
                "onnx_slavemode_initialized",
                "ollama_slavemode_initialized",
            )
            if k in cfg
        }
        if policy_updates:
            self.update_settings(**policy_updates)
        return caps

    # ==================================================================
    # Settings
    # ==================================================================

    def get_settings(self) -> Settings:
        with self._lock:
            return self._settings.model_copy(deep=True)

    def update_settings(self, **fields: Any) -> Settings:
        with self._lock:
            data = self._settings.model_dump()
            for key, value in fields.items():
                if key in data and value is not None:
                    data[key] = value
            self._settings = Settings.model_validate(data)
            save_settings(self._settings, self._settings_path)
            return self._settings.model_copy(deep=True)

    def get_raw_settings_json(self) -> str:
        return self.get_settings().model_dump_json(indent=2)

    def save_raw_settings_json(self, text: str) -> Settings:
        cfg = Settings.model_validate_json(text)
        before = self.get_settings()
        with self._lock:
            self._settings = cfg
            save_settings(cfg, self._settings_path)
            after = cfg.model_copy(deep=True)
        self._apply_live(before, after)
        return after

    def apply_settings(self, **fields: Any) -> Settings:
        """User-facing settings update: persist, then apply live to the running agent."""
        before = self.get_settings()
        after = self.update_settings(**fields)
        self._apply_live(before, after)
        return after

    def _apply_live(self, before: Settings, after: Settings) -> None:
        changed = {
            name
            for name in type(after).model_fields
            if getattr(before, name) != getattr(after, name)
        }
        if not changed:
            return
        if "max_concurrent" in changed:
            self._resize_pool(after.max_concurrent)
        if changed & self._CONNECTION_FIELDS and self.is_running():
            # Connection settings changed → drop the current session; the
            # supervisor reconnects with the new values automatically.
            self._record_error(
                "INFO",
                "[settings] server or api_key changed — cycling connection",
            )
            self._cycle_session()
            return
        if changed & self._DETECTION_FIELDS:
            self.request_capability_refresh()
        elif changed & self._SERVER_FACING and self._online:
            self.push_capabilities_to_server()
        if "pause_on_battery" in changed and self.is_running():
            self._check_power()
        if changed & {"keep_awake_enabled", "pause_on_battery"}:
            self._apply_keep_awake(force=True)

    def _resize_pool(self, max_workers: int) -> None:
        with self._lock:
            old = self._pool
            if old is None:
                return
            self._pool = ExecutorPool(max_workers=max_workers)
        old.shutdown(wait=False)

    def _cycle_session(self) -> None:
        """Force the current session to end so the supervisor reconnects.

        Unlike ``stop()`` this leaves ``_running`` True — the supervisor loop
        keeps looping and picks up the new settings on the next iteration.
        """
        with self._lock:
            self._online = False
            self._status_message = "reconnecting"
        # Closing the underlying aiohttp session causes any in-flight or
        # subsequent calls to fail, which the supervisor catches.
        loop = self._loop
        client = self._client
        if loop is not None and loop.is_running() and client is not None:
            asyncio.run_coroutine_threadsafe(client.close(), loop)

    # ==================================================================
    # Capabilities / scan
    # ==================================================================

    def scan_capabilities(self) -> list[str]:
        return asyncio.run(detect_capabilities(self._log))

    def get_scan_state(self) -> dict[str, Any]:
        snap = self._scan.snapshot()
        settings = self.get_settings()
        classified = classify_capabilities(snap["caps"])
        return {
            **snap,
            "tierCaps": {
                "regular": classified["regular"],
                "sensitive": classified["sensitive"],
                "unknown": classified["unknown"],
                "regularDisabled": settings.regular_disabled_caps,
                "sensitiveAllowed": settings.sensitive_allowed_caps,
                "slavemodeAllowed": settings.slavemode_allowed_caps,
                "slavemodeAll": ALL_SLAVEMODE_CAPS,
            },
        }

    def start_background_scan(self) -> None:
        """Rescan in the background and push the result if online (see request_capability_refresh)."""
        self.request_capability_refresh()

    def request_capability_refresh(self) -> None:
        """Rescan capabilities and report them to the server, soon and in the background.

        Every GUI / API change that can alter the advertised capabilities calls
        this. Requests are coalesced, never dropped: one arriving while a
        refresh runs triggers exactly one more pass afterwards, so the server
        always ends up with the state after the *last* change.
        """
        with self._refresh_lock:
            self._refresh_pending = True
            if self._refresh_running:
                return
            self._refresh_running = True
        threading.Thread(target=self._refresh_loop, name="omq-scan", daemon=True).start()

    def _refresh_loop(self) -> None:
        while True:
            with self._refresh_lock:
                if not self._refresh_pending:
                    self._refresh_running = False
                    return
                self._refresh_pending = False
            # Wait out a periodic rescan instead of skipping: it may have
            # scanned before this request's change was made.
            with self._rescan_guard:
                self._scan.set_scanning(True)
                try:
                    self.rescan(restart_if_changed=False)
                except Exception as exc:  # noqa: BLE001
                    self._record_error("ERROR", "[scan] capability refresh failed", exc=exc)
                    self._scan.set_scanning(False)

    def rescan(self, *, restart_if_changed: bool = False) -> dict[str, Any]:
        was_running = self.is_running()
        caps = self.scan_capabilities()
        with self._lock:
            prev = list(self._last_detected)
            self._last_detected = caps
        info = collect_system_info()
        self._scan.set_result(caps, info)
        changed = set(caps) != set(prev)
        result: dict[str, Any] = {
            "capabilities": caps,
            "changed": changed,
            "restarted": False,
        }
        if restart_if_changed and changed and was_running:
            # No longer a full stop/start — just cycle the live session.
            self._cycle_session()
            result["restarted"] = True
        else:
            # Synchronously update settings.capabilities so the dashboard reflects
            # the latest detection immediately — before the async server push lands.
            # This is the single source of truth: detected caps → policy filter → stored.
            settings = self.get_settings()
            reg_caps = self._registration_caps(settings, caps)
            local_caps = [c for c in reg_caps if not c.startswith("slavemode.")]
            self.update_settings(capabilities=local_caps)
            if self._online and self._client is not None:
                self.push_capabilities_to_server()
        return result

    def update_capability_policy(
        self,
        *,
        regular_disabled: list[str] | None = None,
        sensitive_allowed: list[str] | None = None,
        slavemode_allowed: list[str] | None = None,
    ) -> Settings:
        fields: dict[str, Any] = {}
        if regular_disabled is not None:
            fields["regular_disabled_caps"] = regular_disabled
        if sensitive_allowed is not None:
            fields["sensitive_allowed_caps"] = sensitive_allowed
        if slavemode_allowed is not None:
            fields["slavemode_allowed_caps"] = slavemode_allowed
        return self.apply_settings(**fields)

    def push_capabilities_to_server(self) -> None:
        loop = self._loop
        if loop is None or not loop.is_running():
            return
        asyncio.run_coroutine_threadsafe(self._push_capabilities_async(), loop)

    async def _push_capabilities_async(self) -> None:
        client = self._client
        if client is None:
            return
        try:
            settings = self.get_settings()
            detected = self._last_detected or await detect_capabilities(self._log)
            caps = self._registration_caps(settings, detected)
            sysinfo = collect_system_info()
            tier = calculate_tier(sysinfo)
            await client.update_agent_info(
                caps,
                tier,
                settings.max_concurrent,
                display_name=settings.display_name,
                system_info=sysinfo,
                app_version=get_app_version(),
            )
            self.update_settings(capabilities=[c for c in caps if not c.startswith("slavemode.")])
            self._log(f"[caps] Pushed {len(caps)} capabilities to server")
        except OffloadMQError as exc:
            self._record_error("ERROR", "[caps] push failed", exc=exc)
        except Exception as exc:  # noqa: BLE001
            self._record_error("ERROR", "[caps] push hit unexpected error", exc=exc)

    # ==================================================================
    # Registration (one-shot, used by `omq register`)
    # ==================================================================

    def register(self) -> str:
        settings = self.get_settings()
        if not settings.is_configured:
            raise RuntimeError("Agent is not configured (server/api_key missing)")

        async def _do() -> tuple[AgentRegistration, AgentAuth, list[str], list[str]]:
            detected = await detect_capabilities(self._log)
            caps = self._registration_caps(settings, detected)
            sysinfo = collect_system_info()
            tier = calculate_tier(sysinfo)
            reg = await OffloadMQClient.register(
                settings.server,
                settings.api_key,
                caps,
                tier,
                settings.max_concurrent,
                display_name=settings.display_name,
                system_info=sysinfo,
                app_version=get_app_version(),
            )
            auth = await OffloadMQClient.authenticate(
                settings.server, reg.agent_id, reg.key
            )
            return reg, auth, caps, detected

        reg, auth, caps, detected = asyncio.run(_do())
        with self._lock:
            self._last_detected = detected
        self.update_settings(
            agent_id=reg.agent_id,
            key=reg.key,
            jwt_token=auth.token,
            token_expires_in=auth.expires_in,
            capabilities=[c for c in caps if not c.startswith("slavemode.")],
        )
        return str(reg.agent_id)

    # ==================================================================
    # Agent lifecycle
    # ==================================================================

    def start(self) -> None:
        # Decided before the supervisor exists, so starting on battery never
        # opens a session only to close it again.
        paused = self.get_settings().pause_on_battery and power.on_battery() is True
        with self._lock:
            if self._running:
                return
            settings = self._settings
            if not settings.is_configured:
                raise RuntimeError("Agent is not configured (server/api_key missing)")

            self._stop.clear()
            self._draining = False
            self._power_paused = paused
            self._pool = ExecutorPool(max_workers=settings.max_concurrent)
            self._running = True
            self._status_message = "starting"
            self.start_background_scan()
            self._poller = threading.Thread(
                target=self._supervisor_main, name="omq-supervisor", daemon=True
            )
            self._poller.start()
            self._rescan_thread = threading.Thread(
                target=self._rescan_scheduler_main, name="omq-rescan", daemon=True
            )
            self._rescan_thread.start()
            self._power_thread = threading.Thread(
                target=self._power_monitor_main, name="omq-power", daemon=True
            )
            self._power_thread.start()
        if paused:
            self._record_error("INFO", "[power] on battery — agent starts paused")
        self._apply_keep_awake()
        self.auto_update.start()
        # Once per process; the UI server also calls it so a GUI with agent
        # autostart off still brings ComfyUI up.
        self.startup_comfy()

    def stop(self) -> None:
        self.auto_update.stop()
        with self._lock:
            if not self._running:
                return
            self._stop.set()
            pool = self._pool
            self._running = False
            self._online = False
            self._status_message = "stopped"
        # Wake the supervisor out of any sleep / aiohttp call.
        loop = self._loop
        client = self._client
        if loop is not None and loop.is_running() and client is not None:
            asyncio.run_coroutine_threadsafe(client.close(), loop)
        if pool is not None:
            pool.shutdown(wait=False)

    def is_running(self) -> bool:
        with self._lock:
            return self._running

    def try_begin_drain(self) -> bool:
        """Enter drain mode iff nothing is running and every result is delivered.

        Checked and set under the same lock ``_dispatch`` takes, so no task can
        slip in between the idle check and the flag. While draining, pushed
        tasks are not started or acknowledged: they stay ``Assigned`` on the
        server, drop out of our heartbeat claim, and the server re-queues them
        for another agent (or for us after the restart).
        """
        with self._lock:
            if self._draining:
                return True
            if self._store.active_count() or self._pending_resolves or self._resolving:
                return False
            self._draining = True
        self._log("[update] agent idle — draining for restart")
        return True

    def end_drain(self) -> None:
        with self._lock:
            self._draining = False

    def get_auto_update_status(self) -> dict[str, Any]:
        return self.auto_update.snapshot()

    def trigger_auto_update(self) -> bool:
        return self.auto_update.check_now()

    def status(self) -> dict[str, Any]:
        with self._lock:
            settings = self._settings
            snap = self._scan.snapshot()
            return {
                "running": self._running,
                "online": self._online,
                "paused": self._power_paused,
                "message": self._status_message,
                "agentId": settings.agent_id,
                "server": settings.server,
                "capabilities": settings.all_capabilities,
                "maxConcurrent": settings.max_concurrent,
                "activeTasks": self._store.active_count(),
                "version": get_app_version(),
                "displayName": settings.display_name,
                "sysinfo": snap.get("sysinfo", {}),
                "scanning": snap.get("scanning", False),
                "errorPool": len(self._errors),
            }

    def get_agent_logs(self, n: int = 100) -> list[str]:
        return self._logs.tail(n)

    def get_error_pool_snapshot(self) -> list[dict[str, Any]]:
        return [
            {
                "severity": item.severity,
                "text": item.text,
                "capturedAt": item.captured_at.isoformat(),
            }
            for item in self._errors.snapshot()
        ]

    # ==================================================================
    # UI-backed ops: custom capabilities, ComfyUI workflows, system
    # integration, updates.
    #
    # These proxy into core's own service modules (custom_caps_service,
    # comfy_service, keep_awake, startup_mac/win, systemd_service, updater) so
    # that ui_server.api only ever talks to the Orchestrator, never to core
    # directly (see SKILL.md's dependency graph: "ui-server ... never imports
    # core").
    # ==================================================================

    def list_custom_caps(self) -> list[dict[str, Any]]:
        return custom_caps_service.list_custom_caps()

    def get_custom_cap(self, name: str) -> str:
        return custom_caps_service.get_custom_cap(name)

    def save_custom_cap(self, name: str, yaml_text: str) -> None:
        custom_caps_service.save_custom_cap(name, yaml_text)
        self.request_capability_refresh()

    def delete_custom_cap(self, name: str) -> None:
        custom_caps_service.delete_custom_cap(name)
        self.request_capability_refresh()

    def list_comfy_workflows(self) -> dict[str, Any]:
        return {
            "workflows": comfy_service.list_workflows(),
            "standardTaskTypes": comfy_service.STANDARD_TASK_TYPES,
        }

    def add_comfy_workflow(
        self, workflow_name: str, task_type: str, namespace: str, graph_json: str
    ) -> None:
        comfy_service.add_workflow(workflow_name, task_type, namespace, graph_json)
        self.request_capability_refresh()

    def delete_comfy_workflow(self, workflow_name: str, namespace: str = "") -> None:
        comfy_service.delete_workflow(workflow_name, namespace)
        self.request_capability_refresh()

    def rename_comfy_workflow(
        self, workflow_name: str, namespace: str, new_workflow_name: str, new_namespace: str
    ) -> None:
        comfy_service.rename_workflow(workflow_name, namespace, new_workflow_name, new_namespace)
        self.request_capability_refresh()

    def duplicate_comfy_workflow(
        self, workflow_name: str, namespace: str, new_workflow_name: str, new_namespace: str
    ) -> None:
        comfy_service.duplicate_workflow(workflow_name, namespace, new_workflow_name, new_namespace)
        self.request_capability_refresh()
    def export_comfy_workflow(self, workflow_name: str, namespace: str = "") -> dict[str, Any]:
        return comfy_service.export_workflow(workflow_name, namespace)

    def import_comfy_workflow(
        self,
        bundle: Any,
        name: str = "",
        namespace: str | None = None,
        overwrite: bool = False,
    ) -> dict[str, Any]:
        result = comfy_service.import_workflow(bundle, name, namespace, overwrite)
        self.request_capability_refresh()
        return result

    def get_comfy_workflow_graph(
        self, workflow_name: str, task_type: str, namespace: str = ""
    ) -> str:
        return comfy_service.get_workflow_graph(workflow_name, task_type, namespace)

    def get_comfy_param_map(
        self, workflow_name: str, task_type: str, namespace: str = ""
    ) -> dict[str, Any]:
        return comfy_service.get_param_map(workflow_name, task_type, namespace)

    def save_comfy_param_map(
        self, workflow_name: str, task_type: str, namespace: str, params: Any
    ) -> None:
        comfy_service.save_param_map(workflow_name, task_type, namespace, params)
        self.request_capability_refresh()

    def autodetect_comfy_param_map(
        self, workflow_name: str, task_type: str, namespace: str
    ) -> dict[str, Any]:
        params, notes = comfy_service.autodetect_param_map(workflow_name, task_type, namespace)
        self.request_capability_refresh()  # the param map was written
        return {"paramMap": params, "notes": notes}

    # ---- Agent-managed ComfyUI server ----

    def startup_comfy(self) -> None:
        """Honour ``comfyui_launch_on_startup`` (and adopt a leftover process).

        Runs off-thread: a spawn is quick, but it must never delay the agent
        or UI server coming up.
        """
        threading.Thread(target=self.comfy.autostart, name="omq-comfy-autostart", daemon=True).start()

    def comfy_process_status(self) -> dict[str, Any]:
        return self.comfy.status()

    def comfy_process_action(self, action: str) -> dict[str, Any]:
        """start / stop / restart / status. Returns immediately; poll status for readiness.

        Shared by the UI routes and ``slavemode.comfy-ctrl`` (via comfy_control).
        """
        if action == "status":
            return self.comfy.status()
        if action == "start":
            return self.comfy.start()
        if action == "stop":
            return self.comfy.stop()
        if action == "restart":
            return self.comfy.restart()
        raise ValueError(f"Unknown action {action!r}")

    def _comfy_remote_request(self, action: str) -> dict[str, Any]:
        """``slavemode.comfy-ctrl`` handler (runs on a pool worker thread)."""
        if action != "status":
            self._log(f"[comfy] remote {action} requested")
        return self.comfy_process_action(action)

    def detect_comfy_install(self) -> dict[str, Any] | None:
        return detect_desktop_install()

    # ==================================================================
    # SHARP runtime (world.sharp) — installed on demand, never by default
    # ==================================================================

    def _sharp_paths(self) -> sharp_install.SharpPaths:
        return sharp_install.SharpPaths.from_settings(self.get_settings().model_dump())

    def get_sharp_status(self) -> dict[str, Any]:
        import shutil

        settings = self.get_settings()
        return {
            **sharp_install.rt.status(self._sharp_paths()).to_dict(),
            "settings": {
                "sharp_venv_dir": settings.sharp_venv_dir,
                "sharp_models_dir": settings.sharp_models_dir,
                "sharp_torch_index": settings.sharp_torch_index,
            },
            "default_venv_dir": str(sharp_install.rt.DEFAULT_ROOT / "venv"),
            "default_models_dir": str(sharp_install.rt.DEFAULT_ROOT / "models"),
            "source_available": sharp_install.rt.find_source() is not None,
            "uv_available": shutil.which("uv") is not None,
            "job": self._sharp_job.snapshot(),
        }

    def update_sharp_settings(
        self,
        venv_dir: str | None = None,
        models_dir: str | None = None,
        torch_index: str | None = None,
    ) -> dict[str, Any]:
        if self._sharp_job.running():
            raise SharpInstallError("wait for the running SHARP job to finish before changing its settings")
        if torch_index is not None:
            sharp_install.resolve_torch_index(torch_index)  # reject typos up front
        self.apply_settings(
            sharp_venv_dir=venv_dir, sharp_models_dir=models_dir, sharp_torch_index=torch_index,
        )
        self.start_background_scan()  # a new location may (un)advertise world.sharp
        return self.get_sharp_status()

    def start_sharp_install(self, force: bool = False) -> dict[str, Any]:
        paths = self._sharp_paths()
        index = self.get_settings().sharp_torch_index
        sharp_install.resolve_torch_index(index)
        self._sharp_job.start(
            "install",
            lambda log, cancelled: sharp_install.install(paths, log, index, force, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_sharp_status()

    def run_sharp_doctor(self) -> dict[str, Any]:
        """Validate the runtime (imports torch in the venv: a few seconds)."""
        return sharp_install.doctor(self._sharp_paths(), self.get_settings().sharp_torch_index)

    def start_sharp_repair(self) -> dict[str, Any]:
        paths = self._sharp_paths()
        index = self.get_settings().sharp_torch_index
        sharp_install.resolve_torch_index(index)
        self._sharp_job.start(
            "repair",
            lambda log, cancelled: sharp_install.repair(paths, log, index, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_sharp_status()

    def start_sharp_uninstall(self, remove_models: bool = True) -> dict[str, Any]:
        paths = self._sharp_paths()
        self._sharp_job.start(
            "uninstall",
            lambda log, _cancelled: sharp_install.uninstall(paths, remove_models, log),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_sharp_status()

    def cancel_sharp_job(self) -> dict[str, Any]:
        self._sharp_job.cancel()
        return self.get_sharp_status()

    # ==================================================================
    # Fish Audio S2 Pro (Windows)
    def get_fishaudios2_status(self) -> dict[str, Any]:
        from offloadmq_agent.exec import fishaudios2_runtime as runtime

        fields = self.get_settings().model_dump()
        return {
            **runtime.status(fields),
            "settings": {key: value for key, value in fields.items() if key.startswith("fishaudios2_")},
            "license_url": runtime.LICENSE_URL,
            "job": self._fishaudios2_job.snapshot(),
        }

    def update_fishaudios2_settings(self, fields: dict[str, Any]) -> dict[str, Any]:
        with self._fishaudios2_lock:
            if self._fishaudios2_job.running():
                raise fishaudios2_install.FishAudioInstallError("Wait for the Fish Audio job to finish")
            allowed = self.get_fishaudios2_status()["settings"]
            if not set(fields).issubset(allowed):
                raise ValueError("Unknown Fish Audio setting")
            self.apply_settings(**fields)
        return self.get_fishaudios2_status()

    def start_fishaudios2_install(self, force: bool = False) -> dict[str, Any]:
        with self._fishaudios2_lock:
            settings = self.get_settings().model_dump()
            fishaudios2_install.require_install(settings)
            self._fishaudios2_job.start(
                "install",
                lambda log, cancelled: fishaudios2_install.install(settings, log, force, cancelled),
                on_done=lambda _ok: self.request_capability_refresh(),
            )
        return self.get_fishaudios2_status()

    def run_fishaudios2_doctor(self) -> dict[str, Any]:
        if self._fishaudios2_job.running():
            raise fishaudios2_install.FishAudioInstallError("Wait for the Fish Audio job to finish")
        return fishaudios2_install.doctor(self.get_settings().model_dump())

    def start_fishaudios2_repair(self) -> dict[str, Any]:
        with self._fishaudios2_lock:
            settings = self.get_settings().model_dump()
            fishaudios2_install.require_install(settings)
            self._fishaudios2_job.start(
                "repair", lambda log, cancelled: fishaudios2_install.repair(settings, log, cancelled),
                on_done=lambda _ok: self.request_capability_refresh(),
            )
        return self.get_fishaudios2_status()

    def start_fishaudios2_uninstall(self) -> dict[str, Any]:
        from offloadmq_agent.exec import fishaudios2_runtime as runtime

        with self._fishaudios2_lock:
            if not runtime.supported():
                raise fishaudios2_install.FishAudioInstallError("Fish Audio S2 requires Windows x64")
            self._fishaudios2_job.start(
                "uninstall", fishaudios2_install.uninstall,
                on_done=lambda _ok: self.request_capability_refresh(),
            )
        return self.get_fishaudios2_status()

    def cancel_fishaudios2_job(self) -> dict[str, Any]:
        self._fishaudios2_job.cancel()
        return self.get_fishaudios2_status()

    # Background removal (onnx.bgremove.*) — models downloaded on demand
    # ==================================================================

    def get_bgremove_status(self) -> dict[str, Any]:
        from offloadmq_agent.exec import bgremove_runtime
        from offloadmq_agent.onnx_models import DEFAULT_MODELS_DIR

        settings = self.get_settings()
        return {
            **bgremove_runtime.status(settings.model_dump()),
            "settings": {
                "onnx_models_dir": settings.onnx_models_dir,
                "bgremove_device": settings.bgremove_device,
                "bgremove_threads": settings.bgremove_threads,
                "bgremove_keep_loaded": settings.bgremove_keep_loaded,
            },
            "default_models_dir": str(DEFAULT_MODELS_DIR),
            "device_choices": list(bgremove_runtime.DEVICE_CHOICES),
            "job": self._bgremove_job.snapshot(),
        }

    def update_bgremove_settings(
        self,
        models_dir: str | None = None,
        device: str | None = None,
        threads: int | None = None,
        keep_loaded: bool | None = None,
    ) -> dict[str, Any]:
        from offloadmq_agent.exec import bgremove, bgremove_runtime

        if self._bgremove_job.running():
            raise bgremove_install.BgRemoveInstallError(
                "wait for the running background-removal job to finish before changing its settings"
            )
        if device is not None:
            device = bgremove_runtime.validate_device(device)  # reject typos up front
        if threads is not None and threads < 0:
            raise ValueError("bgremove_threads must be >= 0 (0 = onnxruntime default)")
        self.apply_settings(
            onnx_models_dir=models_dir, bgremove_device=device,
            bgremove_threads=threads, bgremove_keep_loaded=keep_loaded,
        )
        bgremove.release_sessions()  # next task loads with the new device/threads
        self.start_background_scan()  # a new dir or device may (un)advertise onnx.bgremove.*
        return self.get_bgremove_status()

    def start_bgremove_install(self, models: list[str] | None = None, force: bool = False) -> dict[str, Any]:
        names = bgremove_install.resolve_models(models)
        settings = self.get_settings().model_dump()
        self._bgremove_job.start(
            "install",
            lambda log, cancelled: bgremove_install.install(names, settings, log, force, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_bgremove_status()

    def run_bgremove_doctor(self) -> dict[str, Any]:
        """Validate onnxruntime/device/dir and md5 every installed model (seconds per GB)."""
        return bgremove_install.doctor(self.get_settings().model_dump())

    def start_bgremove_repair(self) -> dict[str, Any]:
        settings = self.get_settings().model_dump()
        self._bgremove_job.start(
            "repair",
            lambda log, cancelled: bgremove_install.repair(settings, log, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_bgremove_status()

    def start_bgremove_uninstall(self, models: list[str] | None = None) -> dict[str, Any]:
        from offloadmq_agent.exec import bgremove

        names = bgremove_install.resolve_models(models, default_all=True)
        settings = self.get_settings().model_dump()

        def run(log: Callable[[str], None], _cancelled: Callable[[], bool]) -> None:
            bgremove.release_sessions()
            bgremove_install.uninstall(names, settings, log)

        self._bgremove_job.start("uninstall", run, on_done=lambda _ok: self.start_background_scan())
        return self.get_bgremove_status()

    def cancel_bgremove_job(self) -> dict[str, Any]:
        self._bgremove_job.cancel()
        return self.get_bgremove_status()

    # ==================================================================
    # world.pano360 — FLUX models in ComfyUI + WorldGen LoRA on demand
    # ==================================================================

    def get_pano360_status(self) -> dict[str, Any]:
        from offloadmq_agent.exec.world import pano360_runtime

        settings = self.get_settings()
        dump = settings.model_dump()
        try:
            lora_dir: str | None = str(pano360_runtime.lora_target_dir(dump, timeout=3))
            found = pano360_install.installed_lora(dump)
        except (RuntimeError, pano360_install.Pano360InstallError):
            lora_dir, found = None, None
        return {
            **pano360_runtime.status(dump).to_dict(),
            "settings": {
                "pano360_unet": settings.pano360_unet,
                "pano360_clip_l": settings.pano360_clip_l,
                "pano360_t5": settings.pano360_t5,
                "pano360_vae": settings.pano360_vae,
                "pano360_lora_dir": settings.pano360_lora_dir,
            },
            "lora": {
                "name": pano360_runtime.LORA_NAME, "url": pano360_runtime.LORA_URL,
                "bytes": pano360_runtime.LORA_BYTES, "license": pano360_runtime.LORA_LICENSE,
                "target_dir": lora_dir,
                "installed_path": str(found) if found else None,
            },
            "job": self._pano360_job.snapshot(),
        }

    def update_pano360_settings(
        self,
        unet: str | None = None,
        clip_l: str | None = None,
        t5: str | None = None,
        vae: str | None = None,
        lora_dir: str | None = None,
    ) -> dict[str, Any]:
        """Blank string = auto-pick (or ComfyUI's loras folder); None = leave unchanged."""
        if self._pano360_job.running():
            raise pano360_install.Pano360InstallError(
                "wait for the running pano360 job to finish before changing its settings"
            )
        self.apply_settings(
            pano360_unet=unet, pano360_clip_l=clip_l, pano360_t5=t5,
            pano360_vae=vae, pano360_lora_dir=lora_dir,
        )
        self.start_background_scan()  # a different model may (un)advertise world.pano360
        return self.get_pano360_status()

    def start_pano360_install(self, force: bool = False) -> dict[str, Any]:
        settings = self.get_settings().model_dump()
        self._pano360_job.start(
            "install",
            lambda log, cancelled: pano360_install.install(settings, log, force, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_pano360_status()

    def run_pano360_doctor(self) -> dict[str, Any]:
        """ComfyUI nodes/models, LoRA sha256 and the depth workflow (never modifies)."""
        return pano360_install.doctor(self.get_settings().model_dump())

    def start_pano360_repair(self) -> dict[str, Any]:
        settings = self.get_settings().model_dump()
        self._pano360_job.start(
            "repair",
            lambda log, cancelled: pano360_install.repair(settings, log, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_pano360_status()

    def start_pano360_uninstall(self) -> dict[str, Any]:
        settings = self.get_settings().model_dump()
        self._pano360_job.start(
            "uninstall",
            lambda log, _cancelled: pano360_install.uninstall(settings, log),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_pano360_status()

    def cancel_pano360_job(self) -> dict[str, Any]:
        self._pano360_job.cancel()
        return self.get_pano360_status()

    # ==================================================================
    # world.mirror — WorldMirror 2.0 runtime, off until its licence is accepted
    # ==================================================================

    def _mirror_paths(self) -> mirror_install.MirrorPaths:
        return mirror_install.MirrorPaths.from_settings(self.get_settings().model_dump())

    def get_mirror_status(self) -> dict[str, Any]:
        import shutil

        settings = self.get_settings()
        runtime = mirror_install.rt
        return {
            **runtime.status(settings.model_dump()).to_dict(),
            "settings": {
                "mirror_dir": settings.mirror_dir,
                "mirror_license_accepted": settings.mirror_license_accepted,
                "mirror_free_ollama": settings.mirror_free_ollama,
            },
            "default_dir": str(runtime.DEFAULT_ROOT),
            "license": {"notice": runtime.LICENSE_NOTICE, "url": runtime.LICENSE_URL},
            "download_bytes": sum(f.bytes for f in runtime.MODEL_FILES),
            "uv_available": shutil.which("uv") is not None,
            "git_available": shutil.which("git") is not None,
            "job": self._mirror_job.snapshot(),
        }

    def update_mirror_settings(
        self, directory: str | None = None, license_accepted: bool | None = None,
        free_ollama: bool | None = None,
    ) -> dict[str, Any]:
        """Blank directory = default; None = leave unchanged."""
        if self._mirror_job.running():
            raise mirror_install.MirrorInstallError(
                "wait for the running WorldMirror job to finish before changing its settings"
            )
        self.apply_settings(mirror_dir=directory, mirror_license_accepted=license_accepted,
                            mirror_free_ollama=free_ollama)
        self.start_background_scan()  # (un)advertises world.mirror
        return self.get_mirror_status()

    def _accepted_mirror_licence(self) -> None:
        if not self.get_settings().mirror_license_accepted:
            raise mirror_install.MirrorInstallError("accept the HY-World 2.0 licence first")

    def start_mirror_install(self, force: bool = False) -> dict[str, Any]:
        self._accepted_mirror_licence()
        paths = self._mirror_paths()
        self._mirror_job.start(
            "install",
            lambda log, cancelled: mirror_install.install(paths, True, log, force, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_mirror_status()

    def run_mirror_doctor(self) -> dict[str, Any]:
        """Checksums every model file and imports the pipeline: tens of seconds."""
        if self._mirror_job.running():
            raise mirror_install.MirrorInstallError("wait for the running WorldMirror job to finish")
        return mirror_install.doctor(self._mirror_paths(), self.get_settings().mirror_license_accepted)

    def start_mirror_repair(self) -> dict[str, Any]:
        self._accepted_mirror_licence()
        paths = self._mirror_paths()
        self._mirror_job.start(
            "repair",
            lambda log, cancelled: mirror_install.repair(paths, True, log, cancelled),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_mirror_status()

    def start_mirror_uninstall(self, remove_models: bool = True) -> dict[str, Any]:
        paths = self._mirror_paths()
        self._mirror_job.start(
            "uninstall",
            lambda log, _cancelled: mirror_install.uninstall(paths, remove_models, log),
            on_done=lambda _ok: self.start_background_scan(),
        )
        return self.get_mirror_status()

    def cancel_mirror_job(self) -> dict[str, Any]:
        self._mirror_job.cancel()
        return self.get_mirror_status()

    def check_update(self) -> dict[str, Any]:
        return check_for_update(get_app_version())

    def download_update(self) -> dict[str, Any]:
        lines: list[str] = []
        result = download_update(get_app_version(), lines.append)
        result["log"] = lines
        return result

    def get_startup_status(self) -> dict[str, Any]:
        settings = self.get_settings()
        result: dict[str, Any] = {
            "platform": sys.platform,
            "mac_enabled": startup_mac.enabled(),
            "win_enabled": startup_win.enabled(),
            "systemd_installed": systemd_is_installed(),
            "gui_mode": os.environ.get("OMQ_GUI") == "1",
            "keep_awake_available": keep_awake.available(),
            "keep_awake_active": keep_awake.active(),
            "keep_awake_enabled": getattr(settings, "keep_awake_enabled", False),
            "keep_awake_method": keep_awake.method(),
            "battery_pause_available": power.available(),
            "pause_on_battery": settings.pause_on_battery and power.available(),
            "on_battery": power.on_battery(),
            "power_paused": self._power_paused,
        }
        # Windows debug info
        if sys.platform == "win32":
            result["win_exe"] = startup_win._get_exe_path()
            result["win_frozen"] = getattr(sys, "frozen", False)
            result["win_registry_value"] = startup_win.read_value()
        # macOS debug info
        if sys.platform == "darwin":
            result["mac_exe"] = startup_mac._get_exe_path()
            result["mac_frozen"] = getattr(sys, "frozen", False)
            result["mac_plist"] = startup_mac.read_plist()
            result["mac_log_dir"] = startup_mac._LOG_DIR
        return result

    def set_keep_awake(self, enable: bool) -> Settings:
        if enable and not keep_awake.available():
            raise ValueError("Keep awake is not available on this platform")
        return self.apply_settings(keep_awake_enabled=enable)

    def set_pause_on_battery(self, enable: bool) -> Settings:
        if enable and not power.available():
            raise ValueError("Battery detection is unavailable on this system")
        return self.apply_settings(pause_on_battery=enable)

    def set_win_startup(self, enable: bool) -> Settings:
        if not startup_win.available():
            raise ValueError("Windows startup not available")
        startup_win.set_enabled(enable, self._log)
        return self.update_settings(win_startup_enabled=enable, autostart=enable)

    def set_mac_startup(self, enable: bool) -> Settings:
        if not startup_mac.available():
            raise ValueError("macOS LaunchAgent not available")
        startup_mac.set_enabled(enable, self._log)
        return self.update_settings(mac_startup_enabled=enable, autostart=enable)

    def install_systemd(self, host: str | None = None, port: int | None = None) -> dict[str, Any]:
        kwargs: dict[str, Any] = {}
        if host is not None:
            kwargs["host"] = host
        if port is not None:
            kwargs["port"] = port
        return install_systemd_unit(**kwargs)

    def uninstall_systemd(self) -> dict[str, Any]:
        return uninstall_systemd_unit()

    def sync_keep_awake_from_settings(self) -> None:
        """Apply the persisted ``keep_awake_enabled`` flag at startup, without
        re-persisting it (unlike :meth:`set_keep_awake`, which is the user-facing
        toggle)."""
        if self.get_settings().keep_awake_enabled:
            self._apply_keep_awake(force=True)

    def shutdown_keep_awake(self) -> None:
        keep_awake.shutdown()

    # ==================================================================
    # Task queries
    # ==================================================================

    def list_tasks(self) -> list[TaskRecord]:
        return self._store.list()

    def get_task(self, task_id: str) -> TaskRecord | None:
        return self._store.get(task_id)

    def cancel_task(self, task_id: str) -> bool:
        return self._store.request_cancel(task_id)

    # ==================================================================
    # Supervisor: stays alive across reconnects forever
    # ==================================================================

    def _supervisor_main(self) -> None:
        """Owning thread for the agent's network loop.

        Loops until ``stop()`` is called. Each iteration tries to bring up a
        single connected session via :meth:`_run_session`; if that returns or
        raises for any reason other than ``stop``, the supervisor sleeps with
        exponential backoff and tries again. The loop body itself is wrapped
        so even a programming error in our own code cannot terminate the
        supervisor.
        """
        loop = asyncio.new_event_loop()
        self._loop = loop
        asyncio.set_event_loop(loop)

        attempt = 0
        try:
            while not self._stop.is_set():
                if self._wait_while_power_paused():
                    break
                try:
                    loop.run_until_complete(self._run_session())
                    # Clean session exit (e.g. _cycle_session) → reconnect immediately.
                    attempt = 0
                except _SessionEnded as ended:
                    if ended.reregister:
                        self._record_error(
                            "ERROR",
                            "[supervisor] discarding saved credentials, will re-register",
                        )
                        self.update_settings(
                            agent_id="", key="", jwt_token="", token_expires_in=0
                        )
                    # Don't count "cycle" as a backoff trigger.
                    attempt = 0
                except OffloadMQError as exc:
                    status = exc.status or 0
                    sev: Severity = "ERROR" if status == 0 or status >= 500 else "CRITICAL"
                    self._record_error(sev, "[supervisor] server error", exc=exc)
                    attempt += 1
                except Exception as exc:  # noqa: BLE001
                    self._record_error(
                        "CRITICAL", "[supervisor] unexpected error", exc=exc
                    )
                    attempt += 1

                with self._lock:
                    self._online = False
                    self._client = None
                    self._sync_transport = None

                if self._stop.is_set():
                    break

                delay = self._backoff_seconds(attempt)
                self._set_message(f"reconnecting in {delay:.0f}s")
                # Interruptible wait — stop() and _cycle_session() both wake us.
                if self._stop.wait(delay):
                    break
        finally:
            client = self._client
            if client is not None:
                try:
                    loop.run_until_complete(client.close())
                except Exception:  # noqa: BLE001
                    logger.debug("failed to close client session cleanly")
            loop.close()
            self._loop = None
            with self._lock:
                self._running = False
                self._online = False
                self._client = None
                self._sync_transport = None
                self._status_message = "stopped"

    def _wait_while_power_paused(self) -> bool:
        """Hold the supervisor offline while paused; True if ``stop()`` came meanwhile."""
        announced = False
        while True:
            with self._lock:
                if not self._power_paused:
                    return self._stop.is_set()
                if not announced:
                    self._status_message = _PAUSED_MESSAGE
                    announced = True
            if self._stop.wait(1.0):
                return True

    # ==================================================================
    # Power (pause on battery)
    # ==================================================================

    def _power_monitor_main(self) -> None:
        # Disconnect is checked before power so a pause is logged (and flushed
        # to the server) one tick before the session it reports on closes.
        while not self._stop.wait(_POWER_POLL_SECS):
            self._disconnect_if_idle_for_pause()
            self._check_power()
            self._apply_keep_awake()

    def _check_power(self) -> None:
        settings = self.get_settings()
        paused = settings.pause_on_battery and power.on_battery() is True
        with self._lock:
            if paused == self._power_paused:
                return
            self._power_paused = paused
        if paused:
            self._record_error(
                "INFO", "[power] on battery — pausing once running tasks finish"
            )
        else:
            self._record_error("INFO", "[power] resuming (external power or pause disabled)")

    def _keep_awake_wanted(self) -> bool:
        """Keep-awake setting, withheld while the agent is paused on battery.

        A pause still lets running tasks (and their undelivered results)
        finish, so the machine stays awake until the agent is idle.
        """
        if not self.get_settings().keep_awake_enabled:
            return False
        with self._lock:
            if not self._power_paused:
                return True
            return bool(
                self._store.active_count() or self._pending_resolves or self._resolving
            )

    def _apply_keep_awake(self, *, force: bool = False) -> None:
        wanted = self._keep_awake_wanted()
        if not force and wanted == self._keep_awake_applied:
            return
        self._keep_awake_applied = wanted
        keep_awake.sync_from_settings(wanted, self._log)

    def _disconnect_if_idle_for_pause(self) -> None:
        with self._lock:
            if not (self._power_paused and self._online):
                return
            if self._store.active_count() or self._pending_resolves or self._resolving:
                return
        self._log("[power] agent idle — disconnecting until external power returns")
        self._cycle_session()

    @staticmethod
    def _backoff_seconds(attempt: int) -> float:
        if attempt <= 0:
            return 0.0
        delay = _RECONNECT_BACKOFF_BASE * (2 ** (attempt - 1))
        return min(delay, _RECONNECT_BACKOFF_CAP)

    async def _run_session(self) -> None:
        """Bring up a connected session and run the poll loop inside it.

        Returns normally if the session ends cleanly (e.g. settings cycle).
        Raises :class:`_SessionEnded` when we need the supervisor to take an
        explicit action (like clearing credentials) before reconnecting.
        """
        settings = self.get_settings()
        if not settings.is_configured:
            # Misconfigured — wait and let the user fix settings live.
            self._record_error(
                "ERROR", "[supervisor] agent is not configured (server/api_key missing)"
            )
            await asyncio.sleep(5)
            return

        try:
            client, auth_token, auth_expires_in = await self._connect(settings)
        except OffloadMQError as exc:
            # Authentication-class errors: forget creds so the next attempt
            # registers fresh. Anything else: just retry with the same creds.
            if exc.status in (401, 403):
                raise _SessionEnded(str(exc), reregister=True) from exc
            self._record_error(
                "ERROR" if (exc.status is None or exc.status >= 500) else "CRITICAL",
                "[connect] failed",
                exc=exc,
            )
            raise

        with self._lock:
            self._client = client
            self._sync_transport = SyncAgentTransport(settings.server, auth_token)
            self._online = True
        self._set_message("connecting")
        self._record_error("INFO", "[supervisor] agent online")

        # Flush anything that piled up while we were disconnected.
        await self._flush_error_pool(client)

        try:
            await self._ws_loop(client)
        finally:
            # _ws_loop owns the connection's lifetime; close on the way out.
            try:
                await client.close()
            except Exception:  # noqa: BLE001
                pass

    async def _connect(
        self, settings: Settings
    ) -> tuple[OffloadMQClient, str, int]:
        """Register/auth and push current capabilities. Raises on hard failure."""
        self._set_message("registering")
        detected = await detect_capabilities(self._log)
        caps = self._registration_caps(settings, detected)
        sysinfo = collect_system_info()
        tier = calculate_tier(sysinfo)

        auth: AgentAuth | None = None
        if settings.agent_id and settings.key:
            try:
                self._set_message("authenticating")
                auth = await OffloadMQClient.authenticate(
                    settings.server, settings.agent_id, settings.key
                )
            except OffloadMQError as exc:
                if exc.status in (401, 403):
                    self._record_error(
                        "ERROR",
                        "[auth] saved credentials rejected — will register fresh",
                        exc=exc,
                    )
                    auth = None
                else:
                    # Transient — let the supervisor back off.
                    raise

        if auth is None:
            registration = await OffloadMQClient.register(
                settings.server,
                settings.api_key,
                caps,
                tier,
                settings.max_concurrent,
                display_name=settings.display_name,
                system_info=sysinfo,
                app_version=get_app_version(),
            )
            auth = await OffloadMQClient.authenticate(
                settings.server, registration.agent_id, registration.key
            )
            self.update_settings(
                agent_id=registration.agent_id,
                key=registration.key,
                jwt_token=auth.token,
                token_expires_in=auth.expires_in,
                capabilities=[c for c in caps if not c.startswith("slavemode.")],
            )
        else:
            self.update_settings(
                jwt_token=auth.token,
                token_expires_in=auth.expires_in,
                capabilities=[c for c in caps if not c.startswith("slavemode.")],
            )

        with self._lock:
            self._last_detected = detected

        client = OffloadMQClient(settings.server, auth.token)
        await client.update_agent_info(
            caps,
            tier,
            settings.max_concurrent,
            display_name=settings.display_name or "",
            system_info=sysinfo,
            app_version=get_app_version(),
        )
        return client, auth.token, auth.expires_in

    async def _ws_loop(self, client: OffloadMQClient) -> None:
        """Receive pushed work over the WebSocket until the socket closes.

        The server *pushes* assigned tasks and proactive cancellations; the agent
        no longer polls. A clean socket close (server restart, network blip)
        returns normally so the supervisor reconnects with backoff. Capacity is
        enforced server-side — the server never pushes beyond the agent's
        registered ``capacity`` — so there is no client-side gate here.
        """
        await client.open_ws()
        self._set_message("online")

        # Heartbeat runs concurrently with the receive loop, on this same event
        # loop. Job execution happens on pool worker threads, so heartbeats keep
        # firing even while the agent is busy running a task.
        hb_task = asyncio.create_task(self._ws_heartbeat_loop(client))
        try:
            await self._ws_recv_loop(client)
        finally:
            hb_task.cancel()
            try:
                await hb_task
            except asyncio.CancelledError:
                pass

        # Socket closed: return so the supervisor reconnects.
        self._set_message("disconnected")

    async def _ws_heartbeat_loop(self, client: OffloadMQClient) -> None:
        """Beat to the server every random 60–90s for the life of one session.

        Each beat first retries any result the server has not acknowledged, then
        reports the agent's current claim (see :meth:`_active_claim`) so the two
        sides agree on what this agent is running.

        A send failure means the socket is gone — stop quietly and let the
        receive loop's clean exit drive the supervisor's reconnect. Never touches
        ``_busy``/active-task state: the agent must heartbeat while jobs run.

        Runs as a task alongside the receive loop, which is what makes the very
        first pass safe: a resolve waits for an ack that only the receive loop
        can route back.
        """
        # Open with an immediate pass rather than waiting out a heartbeat
        # interval: it hands over results the previous session could not
        # deliver, and on a restarted agent its empty claim is what tells the
        # server to release the slots of tasks this process no longer holds.
        await self._flush_pending_resolves(client)
        try:
            await self._send_heartbeat(client)
        except Exception:  # noqa: BLE001
            return

        while not self._stop.is_set():
            try:
                await asyncio.sleep(
                    random.uniform(_WS_HEARTBEAT_MIN_SECS, _WS_HEARTBEAT_MAX_SECS)
                )
            except asyncio.CancelledError:
                break
            if self._stop.is_set():
                break
            # Retry undelivered results before beating, so the claim we send is
            # as small (and as truthful) as possible.
            await self._flush_pending_resolves(client)
            try:
                await self._send_heartbeat(client)
            except Exception:  # noqa: BLE001
                # Socket closed or transient — the receive loop ends and the
                # supervisor reconnects. Don't spam the error pool from here.
                break

    async def _ws_recv_loop(self, client: OffloadMQClient) -> None:
        async for msg in client.ws_messages():
            if self._stop.is_set():
                break
            mtype = msg.get("type")

            if mtype == "task":
                raw = msg.get("task")
                if not isinstance(raw, dict):
                    continue
                try:
                    task = Task.from_wire(raw)
                except Exception as exc:  # noqa: BLE001
                    self._record_error("ERROR", "[ws] malformed task push", exc=exc)
                    continue
                self._dispatch(task)

            elif mtype == "cancel":
                tid = msg.get("taskId")
                task_id = tid.get("id") if isinstance(tid, dict) else None
                if task_id:
                    self._store.request_cancel(str(task_id))
                    self._log(f"[ws] cancel requested for task {task_id}")

            elif mtype == "error":
                # An ack for one of our own RPC sends failed. Hand it to whoever
                # is waiting on that req_id first (a resolve needs to know its
                # frame was processed); only unclaimed errors are logged here.
                # 499 just means the task was cancelled client-side —
                # informational, not an error.
                if client.handle_ack(msg):
                    continue
                err = msg.get("error") or {}
                if msg.get("status") == 499:
                    self._log(f"[ws] {err.get('message', 'task cancelled')}")
                else:
                    self._record_error(
                        "ERROR", f"[ws] server error: {err.get('message', err)}"
                    )

            elif mtype in ("connected", "heartbeat", "response"):
                # Liveness / RPC acks. Heartbeats are a good moment to drain any
                # error logs that piled up from background failures.
                if mtype == "response":
                    client.handle_ack(msg)
                elif mtype == "heartbeat" and len(self._errors) > 0:
                    await self._flush_error_pool(client)
            # Unknown frame types are ignored.

    def _execute_rescan(self) -> None:
        """Run one rescan + server push. At most one runs at a time (guarded by _rescan_guard)."""
        if not self._rescan_guard.acquire(blocking=False):
            return
        try:
            self.rescan(restart_if_changed=False)
        except Exception as exc:  # noqa: BLE001
            self._record_error("ERROR", "[rescan] failed", exc=exc)
        finally:
            self._rescan_guard.release()

    def _trigger_rescan_async(self) -> None:
        """ComfyUI state change → rescan + push (coalesced, never dropped)."""
        self.request_capability_refresh()

    def _scheduler_maybe_rescan(self) -> None:
        """Called by the scheduler on each tick; tracks skipped cycles while busy."""
        if self._busy.is_set() or self._store.active_count() > 0:
            with self._lock:
                self._skipped_rescans += 1
            return
        with self._lock:
            self._skipped_rescans = 0
        self._execute_rescan()

    def _rescan_scheduler_main(self) -> None:
        burst_count = _RESCAN_BURST_DURATION // _RESCAN_BURST_INTERVAL
        for _ in range(burst_count):
            if self._stop.wait(_RESCAN_BURST_INTERVAL):
                return
            self._scheduler_maybe_rescan()
        while True:
            interval = float(self.get_settings().rescan_interval_secs)
            if self._stop.wait(interval):
                return
            self._scheduler_maybe_rescan()

    # ==================================================================
    # Dispatch
    # ==================================================================

    def _dispatch(self, task: Task) -> None:
        executor = find_executor(task.capability)
        with self._lock:
            draining = self._draining
            power_paused = self._power_paused
            if not (draining or power_paused):
                record, cancel_event = self._store.create(task)
        if draining or power_paused:
            reason = "[update] restarting for update" if draining else "[power] paused on battery"
            self._log(f"{reason} — leaving task {task.id} for the server to re-queue")
            return

        if executor is None:
            msg = f"No executor registered for '{task.capability}'"
            result = TaskResult(task_id=task.id, status=TaskStatus.FAILED, error=msg)
            self._store.append_log(
                task.id, LogEntry(level=LogLevel.ERROR, message=msg)
            )
            self._schedule_resolve(task, result)
            self._store.finish(task.id, result)
            self._record_error(
                "ERROR", f"[dispatch] {msg} (task {task.id})"
            )
            return

        pool = self._pool
        assert pool is not None
        self._busy.set()
        self._set_message(f"running {task.id}")

        def progress_reporter(stage: str, message: str, _extra: str) -> None:
            self._store.append_log(
                task.id,
                LogEntry(level=LogLevel.PROGRESS, stage=stage, message=message),
            )
            self._send_progress(task, stage, message)

        # Announce the pickup before the executor runs. The server assigns a
        # pushed task and only leaves `assigned` when a progress update carries a
        # Starting/Running status, so without this a native async executor that
        # is slow to emit its first progress (llm.* waits for the model to load
        # and the first tokens to stream) leaves the task stuck at `assigned` for
        # its whole run. The routed pipeline has its own report_starting; this is
        # the equivalent for every executor, sent with an empty log so it never
        # pollutes log-streaming consumers (OAI chat renders `log` as the reply).
        self._send_progress(task, "starting", "")

        pool.submit(
            task,
            executor,
            cancel_event,
            self._on_log,
            self._on_done,
            progress_reporter=progress_reporter,
            agent_transport=self._sync_transport,
        )

    def _send_progress(self, task: Task, stage: str, message: str) -> None:
        """Forward a progress update to the server (no local store write)."""
        loop = self._loop
        client = self._client
        if loop and client:
            asyncio.run_coroutine_threadsafe(
                client.report_progress(task.capability, task.id, stage, message),
                loop,
            )

    def _on_log(self, task_id: str, entry: LogEntry) -> None:
        self._store.append_log(task_id, entry)

    def _on_done(self, task: Task, result: TaskResult) -> None:
        # Queue the result for delivery *before* the local record goes terminal.
        # The heartbeat claim is "tasks still running + results still owed", and
        # a heartbeat landing between those two steps would omit this task
        # entirely — letting the server reclaim (and fail) work that just
        # finished successfully.
        self._schedule_resolve(task, result)
        self._store.finish(task.id, result)
        if result.status == TaskStatus.FAILED:
            self._record_error(
                "ERROR",
                f"[task] {task.capability}/{task.id} failed: {result.error or 'unknown error'}",
            )
        self._busy.clear()
        self._set_message("online")
        with self._lock:
            skipped = self._skipped_rescans
            self._skipped_rescans = 0
        # Always rescan after slavemode tasks — they call rescan_and_push() internally
        # (now reaching the server via CaptureTransport.update_agent_info), but that
        # push does NOT refresh the orchestrator's _last_detected. Without this rescan,
        # the next orchestrator push (e.g. from a settings change) would overwrite the
        # server with stale pre-slavemode data. Also rescan if ticks were skipped while busy.
        if skipped > 0 or task.capability.startswith("slavemode."):
            self._trigger_rescan_async()

    # ==================================================================
    # Resolve delivery (server/agent busy-state sync)
    # ==================================================================

    def _active_claim(self) -> list[dict[str, str]]:
        """The tasks this agent is accountable for, for the heartbeat claim.

        Running tasks *plus* finished ones whose result has not been accepted
        yet: both still belong to this agent, and dropping either from the claim
        would have the server reclaim (and fail) work that is still in hand.
        Everything else it lists is, by definition, a desync the server should
        clean up.
        """
        claim = self._store.active_ids()
        with self._lock:
            claim |= {
                (capability, task_id)
                for task_id, (capability, _result) in self._pending_resolves.items()
            }
        return [{"cap": cap, "id": task_id} for cap, task_id in sorted(claim)]

    async def _send_heartbeat(self, client: OffloadMQClient) -> None:
        await client.send_heartbeat(self._active_claim())

    def _schedule_resolve(self, task: Task, result: TaskResult) -> None:
        """Queue a finished task's result for delivery, then try to send it now.

        The result is parked in ``_pending_resolves`` first and only removed once
        the server acknowledges it, so a send that fails (or never happens
        because we are between sessions) is retried rather than lost. A lost
        result is what leaves the server holding this agent's capacity slot
        forever while the agent sits idle.
        """
        with self._lock:
            self._pending_resolves[result.task_id] = (task.capability, result)
        loop = self._loop
        client = self._client
        if loop is None or client is None:
            self._log(
                f"[resolve] offline — queued result for {task.capability}/{task.id}, "
                "will retry on reconnect"
            )
            return
        asyncio.run_coroutine_threadsafe(
            self._safe_resolve(client, task.capability, result), loop
        )

    async def _flush_pending_resolves(self, client: OffloadMQClient) -> None:
        """Retry every result the server has not acknowledged yet."""
        with self._lock:
            pending = list(self._pending_resolves.items())
        for task_id, (capability, result) in pending:
            if self._stop.is_set():
                return
            self._log(f"[resolve] retrying undelivered result for {capability}/{task_id}")
            await self._safe_resolve(client, capability, result)

    def _drop_pending_resolve(self, task_id: str) -> None:
        with self._lock:
            self._pending_resolves.pop(task_id, None)

    async def _safe_resolve(
        self, client: OffloadMQClient, capability: str, result: TaskResult
    ) -> None:
        with self._lock:
            if result.task_id in self._resolving:
                # Already on the wire (the retry sweep raced the original send).
                # If that attempt fails the result stays queued for the next one.
                return
            self._resolving.add(result.task_id)
        try:
            await self._deliver_resolve(client, capability, result)
        finally:
            with self._lock:
                self._resolving.discard(result.task_id)

    async def _deliver_resolve(
        self, client: OffloadMQClient, capability: str, result: TaskResult
    ) -> None:
        try:
            await client.resolve(capability, result)
        except OffloadMQError as exc:
            if exc.status:
                # The server processed the frame and rejected it (cancelled,
                # already terminal, …). It has freed the slot on its side, so
                # retrying would only re-send a result nobody wants.
                self._drop_pending_resolve(result.task_id)
                if exc.status == 499:
                    self._log(f"[resolve] {capability}/{result.task_id} was cancelled server-side")
                else:
                    self._record_error(
                        "ERROR",
                        f"[resolve] rejected for {capability}/{result.task_id}",
                        exc=exc,
                    )
                return
            # Never reached the server (socket dead, no ack). Keep it queued —
            # the next heartbeat or reconnect retries, and until then the claim
            # keeps the server from reclaiming the task under us.
            self._log(
                f"[resolve] undelivered for {capability}/{result.task_id} "
                f"({exc}); will retry"
            )
            return
        except Exception as exc:  # noqa: BLE001
            self._record_error(
                "ERROR",
                f"[resolve] unexpected error for {capability}/{result.task_id}",
                exc=exc,
            )
            return
        self._drop_pending_resolve(result.task_id)

    def _set_message(self, msg: str) -> None:
        with self._lock:
            self._status_message = msg
