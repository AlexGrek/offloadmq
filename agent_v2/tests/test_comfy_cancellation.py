import json
from pathlib import Path
from threading import Event
from unittest.mock import Mock, call

import pytest
import requests

from offloadmq_agent.context import ExecContext
from offloadmq_agent.exec.imggen import comfyui, executor
from offloadmq_agent.exec.reporting import TaskCancelled
from offloadmq_agent.transport_exec import CaptureTransport
from offloadmq_agent.wire import TaskId


BASE = "http://comfy.test"
PROMPT = "5a3caa59-1246-4314-a187-100678ab1b39"
CANCEL_URL = f"{BASE}/api/jobs/{PROMPT}/cancel"
TASK = TaskId(id="task-1", cap="imggen.test")


def response(status: int = 200, body: object = None) -> requests.Response:
    result = requests.Response()
    result.status_code = status
    result._content = json.dumps(body).encode()
    return result


@pytest.fixture
def cancel() -> Event:
    return Event()


@pytest.fixture
def transport(cancel: Event) -> CaptureTransport:
    return CaptureTransport(Mock(), ExecContext(log_sink=lambda _: None, cancel_event=cancel))


@pytest.mark.parametrize("cancel_on", ["before_submit", "submit", "second_poll"])
def test_executor_cancels_prompt_when_cancelled(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, transport: CaptureTransport,
    cancel: Event, cancel_on: str,
) -> None:
    monkeypatch.setattr(comfyui, "comfyui_url", lambda: BASE)
    monkeypatch.setattr(comfyui.time, "sleep", lambda _: None)
    monkeypatch.setattr(executor, "load_workflow_template", lambda *args, **kwargs: ({}, {}))

    if cancel_on == "before_submit":
        cancel.set()

    def post(url: str, **kwargs: object) -> requests.Response:
        if url == f"{BASE}/prompt":
            if cancel_on == "submit":
                cancel.set()
            return response(body={"prompt_id": PROMPT})
        assert url == CANCEL_URL
        return response(body={"cancelled": True})

    poll = Mock(side_effect=[response(body={}), requests.ConnectionError("poll lost connection")])

    def get(*args: object, **kwargs: object) -> requests.Response:
        if poll.call_count == 1:
            cancel.set()
        return poll(*args, **kwargs)

    submit = Mock(side_effect=post)
    monkeypatch.setattr(comfyui.requests, "post", submit)
    monkeypatch.setattr(comfyui.requests, "get", get)

    assert executor.run_comfy_image_task(
        transport, TASK, TASK.cap, {"workflow": "test"}, tmp_path, "test-bucket", 30,
        prefix="imggen.", build_injection_values=lambda *_: {},
    )
    assert transport.captured_report is not None
    assert transport.captured_report.status.status == "cancelled"
    if cancel_on == "before_submit":
        submit.assert_not_called()
    else:
        assert submit.call_args_list == [
            call(f"{BASE}/prompt", json={"prompt": {}}, timeout=30),
            call(CANCEL_URL, timeout=5),
        ]
    assert poll.call_count == (2 if cancel_on == "second_poll" else 0)


@pytest.mark.parametrize(
    ("running_after_delete", "version", "interrupt_expected"),
    [
        (False, "0.3.57", False),
        (True, "0.3.57", True),
        (True, "0.3.56", False),
        (True, None, False),
    ],
)
def test_legacy_cancel_handles_prompt_starting_during_queue_delete(
    monkeypatch: pytest.MonkeyPatch,
    running_after_delete: bool,
    version: str | None,
    interrupt_expected: bool,
) -> None:
    post = Mock(side_effect=[response(404), response(), response()])
    running = [[0, PROMPT if running_after_delete else "unrelated-prompt"]]
    get = Mock(side_effect=[
        response(body={"queue_running": running}),
        response(body={"system": {"comfyui_version": version}}),
    ])
    monkeypatch.setattr(comfyui.requests, "post", post)
    monkeypatch.setattr(comfyui.requests, "get", get)

    comfyui._cancel_prompt(BASE, PROMPT)

    expected = [call(CANCEL_URL, timeout=5), call(f"{BASE}/queue", json={"delete": [PROMPT]}, timeout=5)]
    if interrupt_expected:
        expected.append(call(f"{BASE}/interrupt", json={"prompt_id": PROMPT}, timeout=5))
    assert post.call_args_list == expected
    assert get.call_count == (2 if running_after_delete else 1)


def test_cancel_http_failure_preserves_cancellation(
    monkeypatch: pytest.MonkeyPatch, transport: CaptureTransport,
    cancel: Event, caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(comfyui, "comfyui_url", lambda: BASE)

    def post(url: str, **kwargs: object) -> requests.Response:
        if url == f"{BASE}/prompt":
            cancel.set()
            return response(body={"prompt_id": PROMPT})
        raise requests.ConnectionError("ComfyUI disconnected")

    monkeypatch.setattr(comfyui.requests, "post", post)

    with pytest.raises(TaskCancelled):
        comfyui.run_prompt({}, transport, TASK, 30)
    assert f"Could not cancel ComfyUI prompt {PROMPT}" in caplog.text


@pytest.mark.parametrize("completed", [True, False])
def test_wait_only_cancels_after_timeout(
    monkeypatch: pytest.MonkeyPatch, transport: CaptureTransport, completed: bool,
) -> None:
    monkeypatch.setattr(comfyui, "comfyui_url", lambda: BASE)
    monkeypatch.setattr(comfyui.time, "sleep", lambda _: None)
    entry = {"status": {"status_str": "success", "completed": True}, "outputs": {}}
    get = Mock(return_value=response(body={PROMPT: entry} if completed else {}))
    post = Mock(side_effect=[response(body={"prompt_id": PROMPT}), response()])
    monkeypatch.setattr(comfyui.requests, "get", get)
    monkeypatch.setattr(comfyui.requests, "post", post)

    if completed:
        assert comfyui.run_prompt({}, transport, TASK, 2) == (entry, PROMPT)
        post.assert_called_once_with(f"{BASE}/prompt", json={"prompt": {}}, timeout=30)
    else:
        with pytest.raises(TimeoutError, match="did not complete within 2s"):
            comfyui.run_prompt({}, transport, TASK, 2)
        assert post.call_args_list[-1] == call(CANCEL_URL, timeout=5)
