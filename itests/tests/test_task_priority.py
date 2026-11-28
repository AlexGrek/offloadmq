"""Integration tests for updating priority of unassigned non-urgent tasks.

Exercises:
- Client endpoint ``POST /api/task/priority/{cap}/{id}`` (JSON ``apiKey``,
  ``X-API-Key`` header, and ``X-MGMT-API-KEY`` override)
- Management endpoint ``POST /management/tasks/priority/{cap}/{id}``
- Percent-encoded capabilities containing ``/`` and ``:``
- Queue reordering across priorities while preserving original ``createdAt``
  FIFO ordering within a priority tier
- Reordering queued tasks while an agent is busy at capacity=1
- Ownership enforcement (404 for non-owner), auth errors (403), urgent task
  rejection (400), invalid payload rejection (400), and assigned/completed
  task conflict (409)
- ``priority`` field in ``POST /api/task/poll/{cap}/{id}`` and ``priority_changed``
  event on ``/management/tasks/stream/ws``
"""
import json
import threading
import time
import uuid
from urllib.parse import quote

import requests
import websocket

SERVER_URL = "http://localhost:3069"
WS_AGENT_BASE = "ws://localhost:3069/private/agent/ws"
WS_MGMT_LIFECYCLE = "ws://localhost:3069/management/tasks/stream/ws"
AGENT_API_KEY = "ak_live_7f8e9d2c1b4a6f3e8d9c2b1a4f6e8d9c2b1a4f6e"
CLIENT_API_KEY = "client_secret_key_123"
MGMT_TOKEN = "this-is-for-testing-management-tokens"


def unique_cap(with_special_chars: bool = False) -> str:
    suffix = uuid.uuid4().hex[:10]
    if with_special_chars:
        return f"llm.hf.co/itest/prio-{suffix}:8b"
    return f"debug.prio.{suffix}"


def enc_cap(cap: str) -> str:
    return quote(cap, safe="")


def mgmt_headers(token: str = MGMT_TOKEN) -> dict[str, str]:
    return {"Authorization": f"Bearer {token}"}


def register_and_auth(capabilities: list[str], *, capacity: int = 1, tier: int = 5):
    reg = requests.post(
        f"{SERVER_URL}/agent/register",
        json={
            "apiKey": AGENT_API_KEY,
            "capabilities": capabilities,
            "tier": tier,
            "capacity": capacity,
            "systemInfo": {
                "os": "linux",
                "client": "pytest-task-priority",
                "runtime": "python3",
                "cpuArch": "x86_64",
                "totalMemoryGb": 8,
            },
            "appVersion": "itest",
        },
        timeout=30,
    )
    reg.raise_for_status()
    reg_data = reg.json()
    auth = requests.post(
        f"{SERVER_URL}/agent/auth",
        json={"agentId": reg_data["agentId"], "key": reg_data["key"]},
        timeout=30,
    )
    auth.raise_for_status()
    return reg_data["agentId"], auth.json()["token"]


def connect_agent_ws(jwt_token: str, timeout: float = 10.0) -> websocket.WebSocket:
    return websocket.create_connection(f"{WS_AGENT_BASE}?token={jwt_token}", timeout=timeout)


def recv_agent_task(ws: websocket.WebSocket, timeout: float = 10.0) -> dict | None:
    deadline = time.time() + timeout
    ws.settimeout(1.0)
    while time.time() < deadline:
        try:
            raw = ws.recv()
        except websocket.WebSocketTimeoutException:
            continue
        if not raw:
            continue
        msg = json.loads(raw)
        if msg.get("type") == "task":
            return msg["task"]
    return None


def ws_resolve(ws: websocket.WebSocket, task_id: dict, capability: str) -> None:
    ws.send(json.dumps({
        "req_id": uuid.uuid4().hex,
        "action": "resolve_task",
        "params": {
            "id": task_id,
            "capability": capability,
            "status": {"success": 1.0},
            "output": {"ok": True},
        },
    }))


def submit_task(
    capability: str,
    *,
    api_key: str = CLIENT_API_KEY,
    urgent: bool = False,
    priority: int | None = None,
    payload: dict | None = None,
) -> dict:
    body: dict = {
        "apiKey": api_key,
        "capability": capability,
        "urgent": urgent,
        "payload": payload or {},
    }
    if priority is not None:
        body["priority"] = priority
    resp = requests.post(f"{SERVER_URL}/api/task/submit", json=body, timeout=30)
    resp.raise_for_status()
    return resp.json()["id"]


def client_poll(task_id: dict, *, api_key: str = CLIENT_API_KEY) -> dict:
    resp = requests.post(
        f"{SERVER_URL}/api/task/poll/{enc_cap(task_id['cap'])}/{task_id['id']}",
        json={"apiKey": api_key},
        timeout=10,
    )
    resp.raise_for_status()
    return resp.json()


def client_cancel(task_id: dict, *, api_key: str = CLIENT_API_KEY) -> requests.Response:
    return requests.post(
        f"{SERVER_URL}/api/task/cancel/{enc_cap(task_id['cap'])}/{task_id['id']}",
        json={"apiKey": api_key},
        timeout=10,
    )


def client_set_priority(
    task_id: dict,
    body: dict,
    *,
    headers: dict[str, str] | None = None,
) -> requests.Response:
    return requests.post(
        f"{SERVER_URL}/api/task/priority/{enc_cap(task_id['cap'])}/{task_id['id']}",
        json=body,
        headers=headers,
        timeout=10,
    )


def mgmt_set_priority(
    task_id: dict,
    body: dict,
    *,
    token: str = MGMT_TOKEN,
) -> requests.Response:
    return requests.post(
        f"{SERVER_URL}/management/tasks/priority/{enc_cap(task_id['cap'])}/{task_id['id']}",
        json=body,
        headers=mgmt_headers(token),
        timeout=10,
    )


def wait_for_unassigned_urgent(cap: str, timeout: float = 5.0) -> dict:
    deadline = time.time() + timeout
    while time.time() < deadline:
        resp = requests.get(
            f"{SERVER_URL}/management/tasks/list?status=active",
            headers=mgmt_headers(),
            timeout=10,
        )
        resp.raise_for_status()
        for item in resp.json()["urgent"]["unassigned"]:
            if item["id"]["cap"] == cap:
                return item["id"]
        time.sleep(0.05)
    raise AssertionError(f"urgent task for {cap} did not appear in urgent.unassigned")


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------

def test_reprioritize_queued_tasks_reorders_ws_dispatch_and_preserves_fifo():
    cap = unique_cap(with_special_chars=True)

    # Submit 4 queued tasks with distinct creation timestamps.
    t_low_early = submit_task(cap, priority=0, payload={"label": "low_early"})
    time.sleep(0.03)
    t_reg_early = submit_task(cap, priority=1, payload={"label": "reg_early"})
    time.sleep(0.03)
    t_high_mid = submit_task(cap, priority=2, payload={"label": "high_mid"})
    time.sleep(0.03)
    t_reg_late = submit_task(cap, priority=1, payload={"label": "reg_late"})

    poll_low_before = client_poll(t_low_early)
    poll_reg_before = client_poll(t_reg_early)
    assert poll_low_before["priority"] == 0
    assert poll_reg_before["priority"] == 1

    # Watch management lifecycle stream to confirm `priority_changed` is emitted.
    lifecycle_ws = websocket.create_connection(
        WS_MGMT_LIFECYCLE,
        header=[f"Authorization: Bearer {MGMT_TOKEN}"],
        timeout=10,
    )
    try:
        # Client promotes `t_low_early` from 0 -> 3 (critical).
        r1 = client_set_priority(t_low_early, {"apiKey": CLIENT_API_KEY, "priority": 3})
        assert r1.status_code == 200, r1.text
        d1 = r1.json()
        assert d1["id"] == t_low_early
        assert d1["previousPriority"] == 0
        assert d1["priority"] == 3
        assert d1["status"] == "queued"

        # Management promotes `t_reg_early` from 1 -> 2 (high).
        # Because `t_reg_early` has an older createdAt than `t_high_mid`,
        # it must be dispatched BEFORE `t_high_mid` within priority 2.
        r2 = mgmt_set_priority(t_reg_early, {"priority": 2})
        assert r2.status_code == 200, r2.text
        d2 = r2.json()
        assert d2["id"] == t_reg_early
        assert d2["previousPriority"] == 1
        assert d2["priority"] == 2
        assert d2["status"] == "queued"

        # Verify lifecycle events arrived with action == "priority_changed".
        seen_actions = []
        lifecycle_ws.settimeout(1.5)
        deadline = time.time() + 3.0
        while time.time() < deadline and len(seen_actions) < 2:
            try:
                ev = json.loads(lifecycle_ws.recv())
            except websocket.WebSocketTimeoutException:
                break
            if ev.get("taskId", {}).get("cap") == cap and ev.get("action") == "priority_changed":
                seen_actions.append(ev["taskId"]["id"])
        assert set(seen_actions) == {t_low_early["id"], t_reg_early["id"]}
    finally:
        lifecycle_ws.close()

    # Poll confirms updated priorities and unchanged createdAt timestamps.
    poll_low_after = client_poll(t_low_early)
    poll_reg_after = client_poll(t_reg_early)
    assert poll_low_after["priority"] == 3
    assert poll_low_after["createdAt"] == poll_low_before["createdAt"]
    assert poll_reg_after["priority"] == 2
    assert poll_reg_after["createdAt"] == poll_reg_before["createdAt"]

    # Connect a capacity=1 WS agent and verify exact dispatch order.
    _, token = register_and_auth([cap], capacity=1)
    ws = connect_agent_ws(token)
    delivered_ids: list[str] = []
    try:
        for _ in range(4):
            pushed = recv_agent_task(ws, timeout=10)
            assert pushed is not None, f"expected 4 tasks, got {len(delivered_ids)}"
            delivered_ids.append(pushed["id"]["id"])
            ws_resolve(ws, pushed["id"], cap)
    finally:
        ws.close()

    assert delivered_ids == [
        t_low_early["id"],  # promoted to 3 (critical)
        t_reg_early["id"],  # promoted to 2 (high), older createdAt
        t_high_mid["id"],   # originally 2 (high), newer createdAt
        t_reg_late["id"],   # 1 (regular)
    ]


def test_reprioritize_while_agent_busy_reorders_next_push():
    cap = unique_cap()
    _, token = register_and_auth([cap], capacity=1)
    ws = connect_agent_ws(token)
    try:
        # First task occupies the agent's single capacity slot.
        t_active = submit_task(cap, priority=1, payload={"slot": "active"})
        pushed_first = recv_agent_task(ws, timeout=10)
        assert pushed_first is not None and pushed_first["id"]["id"] == t_active["id"]

        # Queue two waiting tasks while agent is busy: high (2) and low (0).
        t_high = submit_task(cap, priority=2, payload={"slot": "high"})
        time.sleep(0.02)
        t_low = submit_task(cap, priority=0, payload={"slot": "low"})

        # Promote t_low -> 3 while t_active is still in flight.
        resp = client_set_priority(t_low, {"apiKey": CLIENT_API_KEY, "priority": 3})
        assert resp.status_code == 200
        assert resp.json()["priority"] == 3

        # Resolve t_active; t_low (now 3) must be pushed next, then t_high (2).
        ws_resolve(ws, t_active, cap)
        pushed_second = recv_agent_task(ws, timeout=10)
        assert pushed_second is not None
        assert pushed_second["id"]["id"] == t_low["id"]
        assert pushed_second["data"]["priority"] == 3

        ws_resolve(ws, t_low, cap)
        pushed_third = recv_agent_task(ws, timeout=10)
        assert pushed_third is not None
        assert pushed_third["id"]["id"] == t_high["id"]
        ws_resolve(ws, t_high, cap)
    finally:
        ws.close()


def test_priority_ownership_header_auth_and_mgmt_override():
    cap = unique_cap()
    other_key = f"itest-other-key-{uuid.uuid4().hex[:10]}"
    tid = None

    create_resp = requests.post(
        f"{SERVER_URL}/management/client_api_keys/update",
        headers=mgmt_headers(),
        json={"key": other_key, "capabilities": [cap]},
        timeout=10,
    )
    create_resp.raise_for_status()

    try:
        tid = submit_task(cap, api_key=CLIENT_API_KEY, priority=1)

        # Non-owner client key gets 404 (both via body apiKey and X-API-Key header).
        r_other_body = client_set_priority(tid, {"apiKey": other_key, "priority": 3})
        assert r_other_body.status_code == 404

        r_other_hdr = client_set_priority(
            tid, {"priority": 3}, headers={"X-API-Key": other_key}
        )
        assert r_other_hdr.status_code == 404

        # Invalid API key / invalid management token gets 403.
        r_bad_key = client_set_priority(
            tid, {"apiKey": "nonexistent-client-key", "priority": 2}
        )
        assert r_bad_key.status_code == 403

        r_bad_mgmt = mgmt_set_priority(tid, {"priority": 2}, token="wrong-mgmt-token")
        assert r_bad_mgmt.status_code == 403

        # Owner via X-API-Key header (without body apiKey) succeeds: 1 -> 2.
        r_owner_hdr = client_set_priority(
            tid, {"priority": 2}, headers={"X-API-Key": CLIENT_API_KEY}
        )
        assert r_owner_hdr.status_code == 200
        assert r_owner_hdr.json()["previousPriority"] == 1
        assert r_owner_hdr.json()["priority"] == 2

        # Management override via X-MGMT-API-KEY header on Client API succeeds: 2 -> 3.
        r_mgmt_override = client_set_priority(
            tid, {"priority": 3}, headers={"X-MGMT-API-KEY": MGMT_TOKEN}
        )
        assert r_mgmt_override.status_code == 200
        assert r_mgmt_override.json()["previousPriority"] == 2
        assert r_mgmt_override.json()["priority"] == 3

        # Management API endpoint succeeds: 3 -> 0, and idempotent 0 -> 0 succeeds.
        r_mgmt = mgmt_set_priority(tid, {"priority": 0})
        assert r_mgmt.status_code == 200
        assert r_mgmt.json()["previousPriority"] == 3
        assert r_mgmt.json()["priority"] == 0

        r_idem = mgmt_set_priority(tid, {"priority": 0})
        assert r_idem.status_code == 200
        assert r_idem.json()["previousPriority"] == 0
        assert r_idem.json()["priority"] == 0
    finally:
        if tid is not None:
            client_cancel(tid)
        requests.post(
            f"{SERVER_URL}/management/client_api_keys/revoke/{other_key}",
            headers=mgmt_headers(),
            timeout=10,
        )


def test_priority_rejects_assigned_terminal_urgent_and_invalid_values():
    cap = unique_cap()
    other_key = f"itest-other-key-{uuid.uuid4().hex[:10]}"
    requests.post(
        f"{SERVER_URL}/management/client_api_keys/update",
        headers=mgmt_headers(),
        json={"key": other_key, "capabilities": [cap]},
        timeout=10,
    ).raise_for_status()

    try:
        # Register an online HTTP agent (without opening WS yet) so urgent tasks
        # are accepted into `urgent.unassigned` without immediately pushing.
        _, token = register_and_auth([cap], capacity=1)

        # 1. Unassigned urgent task -> 400 Bad Request (strict FIFO queue).
        urg_thread_resp: dict = {}

        def _submit_urgent():
            urg_thread_resp["resp"] = requests.post(
                f"{SERVER_URL}/api/task/submit",
                json={
                    "apiKey": CLIENT_API_KEY,
                    "capability": cap,
                    "urgent": True,
                    "payload": {"urgent": True},
                },
                timeout=30,
            )

        t = threading.Thread(target=_submit_urgent, daemon=True)
        t.start()
        urg_tid = wait_for_unassigned_urgent(cap)
        try:
            assert client_set_priority(
                urg_tid, {"apiKey": CLIENT_API_KEY, "priority": 3}
            ).status_code == 400
            assert mgmt_set_priority(urg_tid, {"priority": 3}).status_code == 400
            # Non-owner still gets 404 rather than leaking urgent status.
            assert client_set_priority(
                urg_tid, {"apiKey": other_key, "priority": 3}
            ).status_code == 404
        finally:
            client_cancel(urg_tid)
            t.join(timeout=5)

        # 2. Invalid priority payloads on a queued regular task -> 400 Bad Request.
        queued_tid = submit_task(cap, priority=2)
        try:
            invalid_bodies = [
                {"apiKey": CLIENT_API_KEY},
                {"apiKey": CLIENT_API_KEY, "priority": None},
                {"apiKey": CLIENT_API_KEY, "priority": 4},
                {"apiKey": CLIENT_API_KEY, "priority": -1},
                {"apiKey": CLIENT_API_KEY, "priority": "high"},
                {"apiKey": CLIENT_API_KEY, "priority": True},
            ]
            for bad in invalid_bodies:
                r_cli = client_set_priority(queued_tid, bad)
                assert r_cli.status_code == 400, f"expected 400 for {bad}, got {r_cli.status_code}"

            for bad_mgmt in [{}, {"priority": None}, {"priority": 4}, {"priority": -1}, {"priority": "2"}]:
                r_m = mgmt_set_priority(queued_tid, bad_mgmt)
                assert r_m.status_code == 400, f"expected 400 for {bad_mgmt}, got {r_m.status_code}"

            # Task priority remained untouched (2).
            assert client_poll(queued_tid)["priority"] == 2
        finally:
            client_cancel(queued_tid)

        # 3. Assigned and completed regular task -> 409 Conflict (404 for non-owner).
        ws = connect_agent_ws(token)
        try:
            assigned_tid = submit_task(cap, priority=2)
            pushed = recv_agent_task(ws, timeout=10)
            assert pushed is not None and pushed["id"]["id"] == assigned_tid["id"]

            # While assigned: owner & mgmt get 409; non-owner gets 404.
            assert client_set_priority(
                assigned_tid, {"apiKey": CLIENT_API_KEY, "priority": 3}
            ).status_code == 409
            assert mgmt_set_priority(assigned_tid, {"priority": 3}).status_code == 409
            assert client_set_priority(
                assigned_tid, {"apiKey": other_key, "priority": 3}
            ).status_code == 404

            # After completion: owner & mgmt still get 409; poll preserves priority=2.
            ws_resolve(ws, assigned_tid, cap)
            time.sleep(0.3)
            poll_done = client_poll(assigned_tid)
            assert poll_done["status"] == "completed"
            assert poll_done["priority"] == 2
            assert client_set_priority(
                assigned_tid, {"apiKey": CLIENT_API_KEY, "priority": 0}
            ).status_code == 409
            assert mgmt_set_priority(assigned_tid, {"priority": 0}).status_code == 409
        finally:
            ws.close()

        # 4. Unknown task -> 404 Not Found.
        missing_tid = {"cap": cap, "id": "nonexistent-task-id"}
        assert client_set_priority(
            missing_tid, {"apiKey": CLIENT_API_KEY, "priority": 2}
        ).status_code == 404
        assert mgmt_set_priority(missing_tid, {"priority": 2}).status_code == 404
    finally:
        requests.post(
            f"{SERVER_URL}/management/client_api_keys/revoke/{other_key}",
            headers=mgmt_headers(),
            timeout=10,
        )
