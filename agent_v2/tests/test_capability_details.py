from __future__ import annotations

import json
from pathlib import Path

import pytest

from offloadmq_agent import capability_details as cd
from offloadmq_agent.exec import fishaudios2, fishaudios2_runtime
from offloadmq_agent.exec.imggen import workflow


def _write_workflow(root: Path) -> None:
    wf = root / "flux"
    wf.mkdir(parents=True)
    graph = {
        "3": {"class_type": "KSampler", "inputs": {"steps": 28, "cfg": 3.5, "seed": 1, "width": 512, "model": ["4", 0]}},
        "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat"}},
    }
    params = {"steps": [["3", "steps"]], "cfg": [["3", "cfg"]], "denoise": None,
              "seed": [["3", "seed"]], "width": [["3", "width"]], "prompt": [["6", "text"]], "model": [["3", "model"]]}
    (wf / "txt2img.json").write_text(json.dumps(graph))
    (wf / "txt2img.params.json").write_text(json.dumps(params))


def test_comfy_details_read_workflow_defaults(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _write_workflow(tmp_path)
    monkeypatch.setattr(workflow, "WORKFLOWS_DIR", tmp_path)

    details = cd.collect_capability_details(["imggen.flux[txt2img]", "debug.echo"])

    fields = details["imggen.flux"]["fields"]
    assert fields["txt2img.steps"]["default"] == 28
    assert fields["txt2img.steps"]["input"] == {"kind": "numericBounded", "min": 1, "max": 150}
    assert fields["txt2img.cfg"]["default"] == 3.5
    # Seed/size, unmapped (null) knob, string prompt and wired model are not advertised.
    assert set(fields) == {"txt2img.steps", "txt2img.cfg"}
    assert "debug.echo" not in details


def test_fishaudios2_details_follow_generation_table(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(fishaudios2_runtime, "voices", lambda: ["default", "alice"])

    fields = cd.collect_capability_details(["tts.fishaudios2"])["tts.fishaudios2"]["fields"]

    assert fields["voice"]["input"]["variants"] == ["default", "alice"]
    assert set(fields) == {"voice", *(o[0] for o in fishaudios2.GENERATION_OPTIONS)}
    assert fields["top_p"]["input"] == {"kind": "numericBounded", "min": 0, "max": 1}
    assert fields["trim_silence"]["input"]["variants"] == [True, False]


def test_kokoro_voices_from_bracket_attrs() -> None:
    fields = cd.collect_capability_details(["tts.kokoro[af_heart;bm_george]"])["tts.kokoro"]["fields"]
    assert fields["voice"]["input"] == {"kind": "choices", "variants": ["af_heart", "bm_george"]}


def test_failing_producer_is_skipped(monkeypatch: pytest.MonkeyPatch) -> None:
    def boom() -> list[str]:
        raise RuntimeError("no runtime")

    monkeypatch.setattr(fishaudios2_runtime, "voices", boom)
    assert cd.collect_capability_details(["tts.fishaudios2", "tts.kokoro"]) == {
        "tts.kokoro": cd._kokoro_details("tts.kokoro"),
    }
